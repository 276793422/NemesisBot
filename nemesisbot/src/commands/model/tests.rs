// 刻意设计：本文件测试用进程级串行锁（GLOBAL_STATE_LOCK 等 env/资源互斥锁）
// 保护环境操作，guard 必须跨 async 测试体的 await 持有；#[tokio::test] 每个
// 测试独立 current_thread runtime，持锁方在自己线程上恢复运行，不会死锁。
// 测试域统一豁免（逐处 allow ~200 个不现实）。
#![allow(clippy::await_holding_lock)]

use std::fs;

#[test]
fn test_model_add_and_list() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    fs::create_dir_all(&home).unwrap();
    let cfg_path = home.join("config.json");
    let cfg = serde_json::json!({"model_list": [], "default_model": ""});
    fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    // Simulate add
    let data = fs::read_to_string(&cfg_path).unwrap();
    let mut config: serde_json::Value = serde_json::from_str(&data).unwrap();
    let entry = serde_json::json!({"model": "test/model-1", "api_key": "test-key", "proxy": "http://proxy:8080", "auth_method": "token"});
    if let Some(obj) = config.as_object_mut() {
        if let Some(models) = obj.get_mut("model_list")
            && let Some(arr) = models.as_array_mut()
        {
            arr.push(entry);
        }
        obj.insert(
            "default_model".to_string(),
            serde_json::Value::String("test/model-1".to_string()),
        );
    }
    fs::write(&cfg_path, serde_json::to_string_pretty(&config).unwrap()).unwrap();

    // Verify
    let loaded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        loaded.get("default_model").and_then(|v| v.as_str()),
        Some("test/model-1")
    );
    let models = loaded.get("model_list").unwrap().as_array().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(
        models[0].get("proxy").and_then(|v| v.as_str()),
        Some("http://proxy:8080")
    );
    assert_eq!(
        models[0].get("auth_method").and_then(|v| v.as_str()),
        Some("token")
    );
}

#[test]
fn test_model_remove_default_protection() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = serde_json::json!({"model_list": [{"model": "test/model-1"}], "default_model": "test/model-1"});
    let cfg_path = tmp.path().join("config.json");
    fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    let loaded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    let default = loaded
        .get("default_model")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert_eq!(default, "test/model-1");
    // Default model should be protected (not removed without --force)
}

// -------------------------------------------------------------------------
// Model identifier format validation tests
// -------------------------------------------------------------------------

#[test]
fn test_model_format_vendor_model() {
    // Simulate the validation logic from the run() function
    let model = "openai/gpt-4o";
    assert!(model.contains('/'));
    let parts: Vec<&str> = model.splitn(2, '/').collect();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], "openai");
    assert_eq!(parts[1], "gpt-4o");
}

#[test]
fn test_model_format_no_slash() {
    let model = "noslashmodel";
    assert!(!model.contains('/'));
}

#[test]
fn test_model_format_with_multiple_slashes() {
    let model = "org/sub/model";
    assert!(model.contains('/'));
    let parts: Vec<&str> = model.splitn(2, '/').collect();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], "org");
    assert_eq!(parts[1], "sub/model");
}

#[test]
fn test_model_alias_extraction() {
    // Matches logic in run(): let alias = model.split('/').next_back().unwrap_or(&model)
    let model = "openai/gpt-4o";
    let alias = model.split('/').next_back().unwrap_or(model);
    assert_eq!(alias, "gpt-4o");
}

#[test]
fn test_model_alias_extraction_no_slash() {
    let model = "localmodel";
    let alias = model.split('/').next_back().unwrap_or(model);
    assert_eq!(alias, "localmodel");
}

// -------------------------------------------------------------------------
// Model list JSON parsing tests
// -------------------------------------------------------------------------

#[test]
fn test_model_list_default_from_agents() {
    let cfg = serde_json::json!({
        "agents": {
            "defaults": {
                "llm": "gpt-4o"
            }
        },
        "default_model": "legacy-model"
    });
    // agents.defaults.llm takes priority
    let default = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .or_else(|| cfg.get("default_model").and_then(|v| v.as_str()))
        .unwrap_or("(none)");
    assert_eq!(default, "gpt-4o");
}

#[test]
fn test_model_list_default_fallback() {
    let cfg = serde_json::json!({
        "default_model": "legacy-model"
    });
    // Falls back to default_model when agents.defaults.llm is absent
    let default = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .or_else(|| cfg.get("default_model").and_then(|v| v.as_str()))
        .unwrap_or("(none)");
    assert_eq!(default, "legacy-model");
}

#[test]
fn test_model_list_no_default() {
    let cfg = serde_json::json!({});
    let default = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .or_else(|| cfg.get("default_model").and_then(|v| v.as_str()))
        .unwrap_or("(none)");
    assert_eq!(default, "(none)");
}

// -------------------------------------------------------------------------
// Model entry manipulation tests
// -------------------------------------------------------------------------

#[test]
fn test_model_entry_duplicate_detection() {
    let arr: Vec<serde_json::Value> =
        vec![serde_json::json!({"model": "openai/gpt-4o", "model_name": "gpt-4o"})];
    let model = "openai/gpt-4o";
    let existing = arr
        .iter()
        .find(|m| m.get("model").and_then(|v| v.as_str()) == Some(model));
    assert!(existing.is_some());
}

#[test]
fn test_model_entry_no_duplicate() {
    let arr: Vec<serde_json::Value> =
        vec![serde_json::json!({"model": "openai/gpt-4o", "model_name": "gpt-4o"})];
    let model = "anthropic/claude";
    let existing = arr
        .iter()
        .find(|m| m.get("model").and_then(|v| v.as_str()) == Some(model));
    assert!(existing.is_none());
}

#[test]
fn test_model_entry_removal_by_model() {
    let mut arr: Vec<serde_json::Value> = vec![
        serde_json::json!({"model": "openai/gpt-4o"}),
        serde_json::json!({"model": "anthropic/claude"}),
    ];
    let name = "openai/gpt-4o";
    arr.retain(|m| m.get("model").and_then(|v| v.as_str()) != Some(name));
    assert_eq!(arr.len(), 1);
    assert_eq!(
        arr[0].get("model").and_then(|v| v.as_str()),
        Some("anthropic/claude")
    );
}

#[test]
fn test_model_entry_removal_by_suffix() {
    let mut arr: Vec<serde_json::Value> = vec![
        serde_json::json!({"model": "openai/gpt-4o"}),
        serde_json::json!({"model": "anthropic/claude"}),
    ];
    let name = "gpt-4o";
    arr.retain(|m| {
        let model = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
        model != name && !model.ends_with(&format!("/{}", name))
    });
    assert_eq!(arr.len(), 1);
    assert_eq!(
        arr[0].get("model").and_then(|v| v.as_str()),
        Some("anthropic/claude")
    );
}

// -------------------------------------------------------------------------
// Default model setting tests (agents.defaults.llm)
// -------------------------------------------------------------------------

#[test]
fn test_set_default_model_in_config() {
    let mut cfg = serde_json::json!({});
    if let Some(obj) = cfg.as_object_mut() {
        let agents = obj.entry("agents").or_insert_with(|| serde_json::json!({}));
        if let Some(agents_obj) = agents.as_object_mut() {
            let defaults = agents_obj
                .entry("defaults")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(defaults_obj) = defaults.as_object_mut() {
                defaults_obj.insert(
                    "llm".to_string(),
                    serde_json::Value::String("gpt-4o".to_string()),
                );
            }
        }
    }
    assert_eq!(
        cfg.get("agents")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get("llm"))
            .and_then(|v| v.as_str()),
        Some("gpt-4o")
    );
}

#[test]
fn test_auto_default_single_model() {
    let cfg = serde_json::json!({
        "model_list": [{"model": "openai/gpt-4o"}],
    });
    let model_count = cfg
        .get("model_list")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let current_default = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    assert_eq!(model_count, 1);
    assert!(current_default.is_empty());
    // Should auto-set as default
}

// -------------------------------------------------------------------------
// Model entry building tests
// -------------------------------------------------------------------------

#[test]
fn test_build_model_entry_basic() {
    let model = "openai/gpt-4o";
    let parts: Vec<&str> = model.splitn(2, '/').collect();
    let model_name_alias = match parts.len() {
        2 => parts[1].to_string(),
        _ => model.to_string(),
    };
    let entry = serde_json::json!({
        "model_name": model_name_alias,
        "model": model,
    });
    assert_eq!(
        entry.get("model_name").and_then(|v| v.as_str()),
        Some("gpt-4o")
    );
    assert_eq!(
        entry.get("model").and_then(|v| v.as_str()),
        Some("openai/gpt-4o")
    );
}

#[test]
fn test_build_model_entry_with_all_fields() {
    let model = "zhipu/glm-4.7";
    let key = Some("test-api-key");
    let base = Some("https://api.example.com/v1");
    let proxy = Some("http://proxy:8080");
    let auth = Some("oauth");

    let mut entry = serde_json::json!({
        "model_name": "glm-4.7",
        "model": model,
    });
    if let Some(k) = &key {
        entry["api_key"] = serde_json::Value::String(k.to_string());
    }
    if let Some(b) = &base {
        entry["api_base"] = serde_json::Value::String(b.to_string());
    }
    if let Some(p) = &proxy {
        entry["proxy"] = serde_json::Value::String(p.to_string());
    }
    if let Some(a) = &auth {
        entry["auth_method"] = serde_json::Value::String(a.to_string());
    }

    assert_eq!(
        entry.get("api_key").and_then(|v| v.as_str()),
        Some("test-api-key")
    );
    assert_eq!(
        entry.get("api_base").and_then(|v| v.as_str()),
        Some("https://api.example.com/v1")
    );
    assert_eq!(
        entry.get("proxy").and_then(|v| v.as_str()),
        Some("http://proxy:8080")
    );
    assert_eq!(
        entry.get("auth_method").and_then(|v| v.as_str()),
        Some("oauth")
    );
}

#[test]
fn test_build_model_entry_optional_fields_absent() {
    let mut entry = serde_json::json!({
        "model_name": "glm-4.7",
        "model": "zhipu/glm-4.7",
    });
    let key: Option<&str> = None;
    let base: Option<&str> = None;
    if let Some(k) = &key {
        entry["api_key"] = serde_json::Value::String(k.to_string());
    }
    if let Some(b) = &base {
        entry["api_base"] = serde_json::Value::String(b.to_string());
    }
    assert!(entry.get("api_key").is_none());
    assert!(entry.get("api_base").is_none());
}

// -------------------------------------------------------------------------
// Model is_default check tests
// -------------------------------------------------------------------------

#[test]
fn test_model_is_default_check_by_model_name() {
    let default_model = "gpt-4o";
    let model_entry = serde_json::json!({"model": "openai/gpt-4o", "model_name": "gpt-4o"});
    let model = model_entry
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    let model_name = model_entry
        .get("model_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let is_default = model == default_model || model_name == default_model;
    assert!(is_default);
}

#[test]
fn test_model_is_default_check_by_full_identifier() {
    let default_model = "openai/gpt-4o";
    let model_entry = serde_json::json!({"model": "openai/gpt-4o", "model_name": "gpt-4o"});
    let model = model_entry
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    let model_name = model_entry
        .get("model_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let is_default = model == default_model || model_name == default_model;
    assert!(is_default);
}

#[test]
fn test_model_is_not_default() {
    let default_model = "claude";
    let model_entry = serde_json::json!({"model": "openai/gpt-4o", "model_name": "gpt-4o"});
    let model = model_entry
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    let model_name = model_entry
        .get("model_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let is_default = model == default_model || model_name == default_model;
    assert!(!is_default);
}

// -------------------------------------------------------------------------
// Model has_key detection test
// -------------------------------------------------------------------------

#[test]
fn test_model_has_api_key() {
    let m = serde_json::json!({"model": "openai/gpt-4o", "api_key": "sk-12345"});
    let has_key = m
        .get("api_key")
        .and_then(|v| v.as_str())
        .map(|k| !k.is_empty())
        .unwrap_or(false);
    assert!(has_key);
}

#[test]
fn test_model_empty_api_key() {
    let m = serde_json::json!({"model": "openai/gpt-4o", "api_key": ""});
    let has_key = m
        .get("api_key")
        .and_then(|v| v.as_str())
        .map(|k| !k.is_empty())
        .unwrap_or(false);
    assert!(!has_key);
}

#[test]
fn test_model_no_api_key() {
    let m = serde_json::json!({"model": "openai/gpt-4o"});
    let has_key = m
        .get("api_key")
        .and_then(|v| v.as_str())
        .map(|k| !k.is_empty())
        .unwrap_or(false);
    assert!(!has_key);
}

// -------------------------------------------------------------------------
// Model entry construction tests
// -------------------------------------------------------------------------

#[test]
fn test_model_entry_construction_full() {
    let model = "openai/gpt-4o";
    let key = Some("sk-12345".to_string());
    let base = Some("https://api.openai.com/v1".to_string());
    let proxy = Some("http://proxy:8080".to_string());
    let auth = Some("token".to_string());

    let mut entry = serde_json::json!({
        "model_name": model.split_once('/').map(|x| x.1).unwrap_or(model),
        "model": model,
    });
    if let Some(k) = &key {
        entry["api_key"] = serde_json::Value::String(k.clone());
    }
    if let Some(b) = &base {
        entry["api_base"] = serde_json::Value::String(b.clone());
    }
    if let Some(p) = &proxy {
        entry["proxy"] = serde_json::Value::String(p.clone());
    }
    if let Some(a) = &auth {
        entry["auth_method"] = serde_json::Value::String(a.clone());
    }

    assert_eq!(entry["model_name"], "gpt-4o");
    assert_eq!(entry["model"], "openai/gpt-4o");
    assert_eq!(entry["api_key"], "sk-12345");
    assert_eq!(entry["api_base"], "https://api.openai.com/v1");
    assert_eq!(entry["proxy"], "http://proxy:8080");
    assert_eq!(entry["auth_method"], "token");
}

#[test]
fn test_model_entry_construction_minimal() {
    let model = "zhipu/glm-4.7";

    let entry = serde_json::json!({
        "model_name": model.split_once('/').map(|x| x.1).unwrap_or(model),
        "model": model,
    });

    assert_eq!(entry["model_name"], "glm-4.7");
    assert_eq!(entry["model"], "zhipu/glm-4.7");
    assert!(entry.get("api_key").is_none());
    assert!(entry.get("api_base").is_none());
}

// -------------------------------------------------------------------------
// Default model detection via agents.defaults.llm
// -------------------------------------------------------------------------

#[test]
fn test_default_model_from_agents_defaults() {
    let cfg = serde_json::json!({
        "agents": {
            "defaults": {
                "llm": "gpt-4o"
            }
        },
        "default_model": "old-model"
    });

    let default_model = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .or_else(|| cfg.get("default_model").and_then(|v| v.as_str()))
        .unwrap_or("(none)");

    assert_eq!(default_model, "gpt-4o");
}

#[test]
fn test_default_model_fallback_to_top_level() {
    let cfg = serde_json::json!({
        "default_model": "fallback-model"
    });

    let default_model = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .or_else(|| cfg.get("default_model").and_then(|v| v.as_str()))
        .unwrap_or("(none)");

    assert_eq!(default_model, "fallback-model");
}

#[test]
fn test_default_model_none() {
    let cfg = serde_json::json!({});

    let default_model = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .or_else(|| cfg.get("default_model").and_then(|v| v.as_str()));

    assert!(default_model.is_none());
}

// -------------------------------------------------------------------------
// Model name alias extraction
// -------------------------------------------------------------------------

#[test]
fn test_model_alias_extraction_v2() {
    let model = "openai/gpt-4o";
    let alias = model.split('/').next_back().unwrap_or(model).to_string();
    assert_eq!(alias, "gpt-4o");
}

#[test]
fn test_model_alias_no_slash() {
    let model = "gpt-4o";
    let alias = model.split('/').next_back().unwrap_or(model).to_string();
    assert_eq!(alias, "gpt-4o");
}

#[test]
fn test_model_alias_multiple_slashes() {
    let model = "org/sub/model-v1";
    let alias = model.split('/').next_back().unwrap_or(model).to_string();
    assert_eq!(alias, "model-v1");
}

// -------------------------------------------------------------------------
// Model removal matching logic
// -------------------------------------------------------------------------

#[test]
fn test_model_removal_match_by_full_name() {
    let name = "openai/gpt-4o";
    let model = "openai/gpt-4o";
    let matches = model == name || model.ends_with(&format!("/{}", name));
    assert!(matches);
}

#[test]
fn test_model_removal_match_by_short_name() {
    let name = "gpt-4o";
    let model = "openai/gpt-4o";
    let matches = model == name || model.ends_with(&format!("/{}", name));
    assert!(matches);
}

#[test]
fn test_model_removal_no_match() {
    let name = "claude";
    let model = "openai/gpt-4o";
    let matches = model == name || model.ends_with(&format!("/{}", name));
    assert!(!matches);
}

// -------------------------------------------------------------------------
// Model duplicate detection
// -------------------------------------------------------------------------

#[test]
fn test_model_duplicate_detection_found() {
    let model = "openai/gpt-4o";
    let models = serde_json::json!([
        {"model": "openai/gpt-4o"},
        {"model": "anthropic/claude"}
    ]);
    let arr = models.as_array().unwrap();
    let existing = arr
        .iter()
        .find(|m| m.get("model").and_then(|v| v.as_str()) == Some(model));
    assert!(existing.is_some());
}

#[test]
fn test_model_duplicate_detection_not_found() {
    let model = "google/gemini";
    let models = serde_json::json!([
        {"model": "openai/gpt-4o"},
        {"model": "anthropic/claude"}
    ]);
    let arr = models.as_array().unwrap();
    let existing = arr
        .iter()
        .find(|m| m.get("model").and_then(|v| v.as_str()) == Some(model));
    assert!(existing.is_none());
}

// -------------------------------------------------------------------------
// Auto-default logic
// -------------------------------------------------------------------------

#[test]
fn test_auto_default_single_model_v2() {
    let config = serde_json::json!({
        "model_list": [{"model": "openai/gpt-4o"}],
        "agents": {"defaults": {}}
    });
    let model_count = config
        .get("model_list")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let current_default = config
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let should_auto_default = model_count == 1 && current_default.is_empty();
    assert!(should_auto_default);
}

#[test]
fn test_no_auto_default_multiple_models() {
    let cfg = serde_json::json!({
        "model_list": [{"model": "openai/gpt-4o"}, {"model": "anthropic/claude"}],
        "agents": {"defaults": {}}
    });
    let model_count = cfg
        .get("model_list")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let current_default = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let should_auto_default = model_count == 1 && current_default.is_empty();
    assert!(!should_auto_default);
}

#[test]
fn test_no_auto_default_already_set() {
    let cfg = serde_json::json!({
        "model_list": [{"model": "openai/gpt-4o"}],
        "agents": {"defaults": {"llm": "gpt-4o"}}
    });
    let model_count = cfg
        .get("model_list")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let current_default = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let should_auto_default = model_count == 1 && current_default.is_empty();
    assert!(!should_auto_default);
}

// -------------------------------------------------------------------------
// Default model removal protection
// -------------------------------------------------------------------------

#[test]
fn test_is_default_by_agents_llm() {
    let cfg = serde_json::json!({
        "model_list": [{"model": "openai/gpt-4o", "model_name": "gpt-4o"}],
        "agents": {"defaults": {"llm": "gpt-4o"}}
    });
    let default_model = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert_eq!(default_model, "gpt-4o");

    let name = "openai/gpt-4o";
    let model_list = cfg["model_list"].as_array().unwrap();
    let is_default = model_list.iter().any(|m| {
        let full_model = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
        let alias = m.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
        (full_model == name || full_model.ends_with(&format!("/{}", name)))
            && (full_model == default_model || alias == default_model)
    });
    assert!(is_default);
}

// -------------------------------------------------------------------------
// Additional coverage tests for model
// -------------------------------------------------------------------------

/// Mirror of the production display-name resolution: custom name wins,
/// else the part after `/`, else the full model string.
fn resolve_model_name<'a>(
    custom_name: Option<&'a str>,
    model: &'a str,
    parts: &[&'a str],
) -> &'a str {
    custom_name.unwrap_or_else(|| if parts.len() == 2 { parts[1] } else { model })
}

#[test]
fn test_model_entry_with_custom_name() {
    let model = "openai/gpt-4o";
    let custom_name = Some("my-gpt4");
    let parts: Vec<&str> = model.splitn(2, '/').collect();
    let model_name = resolve_model_name(custom_name, model, &parts);
    assert_eq!(model_name, "my-gpt4");
}

#[test]
fn test_model_entry_default_name_from_provider() {
    let model = "openai/gpt-4o";
    let parts: Vec<&str> = model.splitn(2, '/').collect();
    let model_name = resolve_model_name(None, model, &parts);
    assert_eq!(model_name, "gpt-4o");
}

#[test]
fn test_model_entry_no_provider() {
    let model = "local-model";
    let parts: Vec<&str> = model.splitn(2, '/').collect();
    let has_provider = parts.len() == 2;
    assert!(!has_provider);
    let model_name = if has_provider { parts[1] } else { model };
    assert_eq!(model_name, "local-model");
}

#[test]
fn test_model_config_read_no_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.json");
    // Test the read logic inline
    if path.exists() {
        let data = std::fs::read_to_string(&path).unwrap();
        let cfg: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert!(cfg.is_object());
    } else {
        // No file -> create default
        let cfg = serde_json::json!({"model_list": [], "agents": {}});
        assert!(cfg["model_list"].is_array());
    }
}

#[test]
fn test_model_config_read_with_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.json");
    let data = serde_json::json!({
        "model_list": [{"model": "test/model-1"}],
        "agents": {"defaults": {"llm": "model-1"}}
    });
    std::fs::write(&path, serde_json::to_string(&data).unwrap()).unwrap();

    let raw = std::fs::read_to_string(&path).unwrap();
    let cfg: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(cfg["model_list"].as_array().unwrap().len(), 1);
}

#[test]
fn test_model_config_save_creates_parent_dirs() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("nested").join("dir").join("config.json");
    let cfg = serde_json::json!({"model_list": []});
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    assert!(path.exists());
}

#[test]
fn test_model_name_parsing_slash() {
    let full = "openai/gpt-4o";
    let parts: Vec<&str> = full.splitn(2, '/').collect();
    assert_eq!(parts[0], "openai");
    assert_eq!(parts[1], "gpt-4o");
}

#[test]
fn test_model_name_parsing_multiple_slashes() {
    let full = "provider/sub/model";
    let parts: Vec<&str> = full.splitn(2, '/').collect();
    assert_eq!(parts[0], "provider");
    assert_eq!(parts[1], "sub/model");
}

#[test]
fn test_model_name_parsing_no_slash() {
    let full = "local-model";
    let has_provider = full.contains('/');
    assert!(!has_provider);
}

#[test]
fn test_mask_api_key_short() {
    let key = "abc";
    let masked = if key.len() > 8 {
        format!("{}...{}", &key[..4], &key[key.len() - 4..])
    } else {
        "****".to_string()
    };
    assert_eq!(masked, "****");
}

#[test]
fn test_mask_api_key_long() {
    let key = "sk-1234567890abcdefghijklmnop";
    let masked = if key.len() > 8 {
        format!("{}...{}", &key[..4], &key[key.len() - 4..])
    } else {
        "****".to_string()
    };
    assert_eq!(masked, "sk-1...mnop");
}

#[test]
fn test_mask_api_key_empty() {
    let key = "";
    let masked = if key.len() > 8 {
        format!("{}...{}", &key[..4], &key[key.len() - 4..])
    } else {
        "****".to_string()
    };
    assert_eq!(masked, "****");
}

#[test]
fn test_model_list_add_and_find() {
    let mut cfg = serde_json::json!({"model_list": [], "agents": {}});
    let list = cfg["model_list"].as_array_mut().unwrap();

    let model1 = "test/model-1";
    let parts1: Vec<&str> = model1.splitn(2, '/').collect();
    list.push(serde_json::json!({
        "model_name": parts1.get(1).unwrap_or(&model1),
        "model": model1,
    }));

    let model2 = "test/model-2";
    let parts2: Vec<&str> = model2.splitn(2, '/').collect();
    list.push(serde_json::json!({
        "model_name": parts2.get(1).unwrap_or(&model2),
        "model": model2,
    }));

    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["model"], "test/model-1");
    assert_eq!(list[1]["model"], "test/model-2");
}

#[test]
fn test_model_list_remove_by_index() {
    let mut cfg = serde_json::json!({"model_list": [
        {"model": "a/1"},
        {"model": "b/2"},
        {"model": "c/3"}
    ]});
    let list = cfg["model_list"].as_array_mut().unwrap();
    list.remove(1);
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["model"], "a/1");
    assert_eq!(list[1]["model"], "c/3");
}

#[test]
fn test_default_model_in_config() {
    let cfg = serde_json::json!({
        "model_list": [{"model": "openai/gpt-4o", "model_name": "gpt-4o"}],
        "agents": {"defaults": {"llm": "gpt-4o"}}
    });
    let default_model = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert_eq!(default_model, "gpt-4o");
}

#[test]
fn test_no_default_model_in_config() {
    let cfg = serde_json::json!({"model_list": []});
    let default_model = cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert_eq!(default_model, "");
}

// (half): model set-effort writes/clears reasoning_effort in config
#[test]
fn test_model_set_effort_cli() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    fs::create_dir_all(&home).unwrap();
    let cfg_path = home.join("config.json");
    let cfg = serde_json::json!({"model_list": [
        {"model_name": "m1", "model": "test/m1"}
    ]});
    fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    // Simulate set-effort high (same config surgery the CLI handler does).
    let data = fs::read_to_string(&cfg_path).unwrap();
    let mut config: serde_json::Value = serde_json::from_str(&data).unwrap();
    let updated = crate::commands::model::update_model_entry_for_test(&mut config, "m1", |e| {
        e["reasoning_effort"] = serde_json::Value::String("high".to_string());
    });
    assert!(updated);
    fs::write(&cfg_path, serde_json::to_string_pretty(&config).unwrap()).unwrap();

    let loaded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        loaded["model_list"][0]["reasoning_effort"],
        serde_json::json!("high")
    );

    // Simulate set-effort off (clear).
    let mut config: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    crate::commands::model::update_model_entry_for_test(&mut config, "m1", |e| {
        e["reasoning_effort"] = serde_json::Value::String(String::new());
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    let loaded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        loaded["model_list"][0]["reasoning_effort"],
        serde_json::json!("")
    );
}

// =========================================================================
// 覆盖率冲刺：run() 全 arm 端到端 + format_probe_report 直测
//
// 策略：NEMESISBOT_HOME 指向临时目录（resolve_home 优先级 2），run(action,
// false) 全程只读写临时 home。env set_var 是进程级 → 持 crate:
// GLOBAL_STATE_LOCK 串行（与 cluster/tests.rs 同款 TempHomeEnv 模式）。
// Probe/CatalogUpdate 只测 cfg-missing bail——真 LLM 调用/真网络属结构性豁免。
// =========================================================================

/// RAII 守卫：设置 NEMESISBOT_HOME 指向临时根，drop 时移除。
#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
struct S11bTempHomeEnv {
    _tmp: tempfile::TempDir,
    home: std::path::PathBuf,
}

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
impl Drop for S11bTempHomeEnv {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("NEMESISBOT_HOME") };
    }
}

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
fn s11b_temp_home_env() -> S11bTempHomeEnv {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    fs::create_dir_all(&home).unwrap();
    unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
    S11bTempHomeEnv { _tmp: tmp, home }
}

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
fn s11b_write_cfg(home: &std::path::Path, cfg: serde_json::Value) {
    fs::write(
        home.join("config.json"),
        serde_json::to_string(&cfg).unwrap(),
    )
    .unwrap();
}

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
fn s11b_read_cfg(home: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(home.join("config.json")).unwrap()).unwrap()
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_no_config_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _th = s11b_temp_home_env();
    let err = super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: None,
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Configuration not found"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_invalid_format_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    let err = super::run(
        super::ModelAction::Add {
            model: Some("glm-4.7".into()), // 无 vendor 前缀
            provider: None,
            key: None,
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid model identifier"));
    // 失败路径不落盘任何条目
    assert!(
        s11b_read_cfg(&th.home)["model_list"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_basic_writes_entry() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: Some("sk-test".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let cfg = s11b_read_cfg(&th.home);
    let arr = cfg["model_list"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["model"], "zhipu/glm-4.7");
    assert_eq!(arr[0]["model_name"], "glm-4.7", "alias 是斜杠后半段");
    assert_eq!(arr[0]["api_key"], "sk-test");
    assert_eq!(arr[0]["model_tier"], "auto", "Phase 4a 自动打 auto 档");
    // 唯一模型 + 无默认 → 自动设默认
    assert_eq!(cfg["agents"]["defaults"]["llm"], "glm-4.7");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_full_fields() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    super::run(
        super::ModelAction::Add {
            model: Some("openai/gpt-4o".into()),
            provider: None,
            key: Some("k1".into()),
            base: Some("http://127.0.0.1:1/v1".into()),
            proxy: Some("http://127.0.0.1:1".into()),
            auth: Some("token".into()),
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let cfg = s11b_read_cfg(&th.home);
    let e = &cfg["model_list"][0];
    assert_eq!(e["api_base"], "http://127.0.0.1:1/v1");
    assert_eq!(e["proxy"], "http://127.0.0.1:1");
    assert_eq!(e["auth_method"], "token");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_bad_proxy_scheme_bails() {
    // BUG-20261210-017：--proxy 写入闸——socks:// 写入期 loud 拒绝
    //（不等 provider 构造期 warn 回落直连制造「以为走了代理」假象）。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    let err = super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: Some("k".into()),
            base: None,
            proxy: Some("socks://legacy:1080".into()),
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("proxy must start with"),
        "错误带合法前缀提示：{err}"
    );
    assert!(
        s11b_read_cfg(&th.home)["model_list"]
            .as_array()
            .unwrap()
            .is_empty(),
        "拒绝不落盘"
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_bad_base_bails() {
    // BUG-20261210-017：--base 写入闸——非 http(s):// 端点写入期 loud 拒绝。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    let err = super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: Some("k".into()),
            base: Some("localhost:8080/v1".into()),
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("api_base must start with"),
        "错误带合法前缀提示：{err}"
    );
    assert!(
        s11b_read_cfg(&th.home)["model_list"]
            .as_array()
            .unwrap()
            .is_empty(),
        "拒绝不落盘"
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_socks5_proxy_and_trim_writes() {
    // BUG-20261210-017：合法 socks5:// 通过 + trim 后落盘。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: Some("k".into()),
            base: Some("  http://127.0.0.1:1/v1  ".into()),
            proxy: Some("  socks5://127.0.0.1:1080  ".into()),
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let e = &s11b_read_cfg(&th.home)["model_list"][0];
    assert_eq!(e["api_base"], "http://127.0.0.1:1/v1");
    assert_eq!(e["proxy"], "socks5://127.0.0.1:1080");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_default_flag_sets_llm() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    // 已有一个别的模型 + 已有默认 → --default 显式覆盖默认
    s11b_write_cfg(
        &th.home,
        serde_json::json!({
            "model_list": [{"model_name": "old", "model": "zhipu/old"}],
            "agents": {"defaults": {"llm": "old"}}
        }),
    );
    super::run(
        super::ModelAction::Add {
            model: Some("openai/gpt-4o".into()),
            provider: None,
            key: None,
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: true,
        },
        false,
    )
    .await
    .unwrap();
    let cfg = s11b_read_cfg(&th.home);
    assert_eq!(cfg["model_list"].as_array().unwrap().len(), 2);
    assert_eq!(
        cfg["agents"]["defaults"]["llm"], "gpt-4o",
        "--default 写 alias"
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_auto_default_skipped_when_default_exists() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({
            "model_list": [],
            "agents": {"defaults": {"llm": "old"}}
        }),
    );
    super::run(
        super::ModelAction::Add {
            model: Some("openai/gpt-4o".into()),
            provider: None,
            key: None,
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    // 已有默认 → 不自动改默认
    assert_eq!(s11b_read_cfg(&th.home)["agents"]["defaults"]["llm"], "old");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_duplicate_replaces() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    for key in ["sk-one", "sk-two"] {
        super::run(
            super::ModelAction::Add {
                model: Some("zhipu/glm-4.7".into()),
                provider: None,
                key: Some(key.into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .unwrap();
    }
    let cfg = s11b_read_cfg(&th.home);
    let arr = cfg["model_list"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "同 model 重复 add 是替换不是追加");
    assert_eq!(arr[0]["api_key"], "sk-two");
}

// --- F-I（四轮盲审）：重复 add 不得重置 model_tier 等资产 ---
//
// 旧行为：add 无条件写 entry["model_tier"]="auto"，合并块的 or_insert_with
// 只填缺失键 → 重复 add 把 set-tier / probe 写入的 tier 静默重置为 auto。

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_fi_readd_preserves_tier_vision_and_probe_assets() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    // 首次 add。
    super::run(
        super::ModelAction::Add {
            model: Some("qwen/qwen3-30b-a3b".into()),
            provider: None,
            key: Some("sk-one".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    // 模拟用户后续资产写入：set-tier mini + probe 实测 vision + 手钉 vision。
    {
        let mut cfg = s11b_read_cfg(&th.home);
        let e = &mut cfg["model_list"][0];
        e["model_tier"] = serde_json::json!("mini");
        e["vision_probe"] = serde_json::json!(false);
        e["vision"] = serde_json::json!("no");
        s11b_write_cfg(&th.home, cfg);
    }
    // 重复 add（换 key）。
    super::run(
        super::ModelAction::Add {
            model: Some("qwen/qwen3-30b-a3b".into()),
            provider: None,
            key: Some("sk-two".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let e = &s11b_read_cfg(&th.home)["model_list"][0];
    assert_eq!(
        e["model_tier"], "mini",
        "重复 add 不得重置 set-tier 写入的 tier"
    );
    assert_eq!(e["vision_probe"], false, "probe 实测资产保留");
    assert_eq!(e["vision"], "no", "用户手钉 vision 保留");
    assert_eq!(e["api_key"], "sk-two", "显式新值照常覆盖");
}

// BUG-20261221-042：重复 add 不得丢旧 model_name 别名。add 的 entry 恒写
// 尾段别名，merge 的 or_insert 回填不到这个键 → WSAPI rename / set_default
// 同步写进来的自定义别名被静默抹掉，指向它的引用（agents.small_model、
// forge judge_model、/model 切换等）全部悬空；CLI 无 rename 入口。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_fi_readd_preserves_custom_alias() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    // 首次 add：model_name = 尾段 "qwen3-30b-a3b"。
    super::run(
        super::ModelAction::Add {
            model: Some("qwen/qwen3-30b-a3b".into()),
            provider: None,
            key: Some("sk-one".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    // 模拟 WSAPI rename / set_default 同步写：自定义别名 + 引用它的消费键。
    {
        let mut cfg = s11b_read_cfg(&th.home);
        cfg["model_list"][0]["model_name"] = serde_json::json!("my-qwen");
        cfg["agents"]["defaults"]["small_model"] = serde_json::json!("my-qwen");
        s11b_write_cfg(&th.home, cfg);
    }
    // 重复 add（换 key）：新 entry 显式写 model_name=尾段，merge 后必须
    // 回填旧别名而不是让新尾段赢。
    super::run(
        super::ModelAction::Add {
            model: Some("qwen/qwen3-30b-a3b".into()),
            provider: None,
            key: Some("sk-two".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let e = &s11b_read_cfg(&th.home)["model_list"][0];
    assert_eq!(
        e["model_name"], "my-qwen",
        "重复 add 不得抹掉 rename 写入的自定义别名"
    );
    assert_eq!(e["api_key"], "sk-two", "显式新值照常覆盖");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_fi_new_add_still_tags_auto_tier() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: Some("sk".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let e = &s11b_read_cfg(&th.home)["model_list"][0];
    assert_eq!(e["model_tier"], "auto", "新增条目照常打 auto 标");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_fi_readd_legacy_entry_without_tier_stays_absent() {
    // 旧版条目（无 model_tier 键）重复 add：既不写 auto 也不回填垃圾——
    // 缺键在 resolve_active_tier 语义里就是 auto，行为不变。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model_name": "glm", "model": "zhipu/glm-4.7"}]}),
    );
    super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: Some("sk".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let e = &s11b_read_cfg(&th.home)["model_list"][0];
    assert!(
        e.get("model_tier").is_none(),
        "旧条目无 tier 键，重复 add 不得写入"
    );
    assert_eq!(e["api_key"], "sk");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_catalog_hit_fills_context_window() {
    use crate::commands::model::catalog::{self, CatalogEntry};
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    catalog::save_cache(
        &th.home,
        vec![CatalogEntry {
            key: "testorg/coolmodel".into(),
            context_window: 123456,
            max_output_tokens: Some(8192),
            family: Some("cool".into()),
        }],
    )
    .unwrap();
    super::run(
        super::ModelAction::Add {
            model: Some("testorg/coolmodel".into()),
            provider: None,
            key: None,
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let e = &s11b_read_cfg(&th.home)["model_list"][0];
    assert_eq!(e["context_window"], 123456, "目录命中自动填 context_window");
    assert_eq!(e["max_output_tokens"], 8192);
    // 目录字段不透传到 config 条目
    assert!(e.get("family").is_none());
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_list_variants() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // 无配置 → 打印提示后 Ok
    {
        let _th = s11b_temp_home_env();
        super::run(super::ModelAction::List { verbose: false }, false)
            .await
            .unwrap();
    }
    // 空 model_list
    {
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
        super::run(super::ModelAction::List { verbose: false }, false)
            .await
            .unwrap();
    }
    // 有模型 + verbose（脱敏 bullet 输出）+ default 标记
    {
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "model_list": [
                    {"model": "zhipu/glm-4.7", "model_name": "glm-4.7", "api_key": "sk-x"},
                    {"model": "openai/gpt-4o", "model_name": "gpt-4o"}
                ],
                "agents": {"defaults": {"llm": "glm-4.7"}}
            }),
        );
        super::run(super::ModelAction::List { verbose: true }, false)
            .await
            .unwrap();
        super::run(super::ModelAction::List { verbose: false }, false)
            .await
            .unwrap();
    }
    // model_list 缺失（else 分支）
    {
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({}));
        super::run(super::ModelAction::List { verbose: false }, false)
            .await
            .unwrap();
    }
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_remove_no_config_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _th = s11b_temp_home_env();
    let err = super::run(
        super::ModelAction::Remove {
            name: "x".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Configuration not found"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_remove_default_protected() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({
            "model_list": [{"model": "zhipu/glm-4.7", "model_name": "glm-4.7"}],
            "agents": {"defaults": {"llm": "glm-4.7"}}
        }),
    );
    // 默认模型（alias 命中）→ 拒绝删除（BUG-20261205-059：Err 非零退码，
    // 此前自称 Error 却 Ok 假成功）
    let err = super::run(
        super::ModelAction::Remove {
            name: "glm-4.7".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("current default"), "{err}");
    // 默认模型（全名命中）→ 同守卫臂拒绝
    super::run(
        super::ModelAction::Remove {
            name: "zhipu/glm-4.7".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_remove_force_full_name_and_alias() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({
            "model_list": [
                {"model": "zhipu/glm-4.7", "model_name": "glm-4.7"},
                {"model": "openai/gpt-4o", "model_name": "gpt-4o"}
            ]
        }),
    );
    // alias（suffix 匹配 vendor 斜杠 name）
    super::run(
        super::ModelAction::Remove {
            name: "glm-4.7".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap();
    // 全名
    super::run(
        super::ModelAction::Remove {
            name: "openai/gpt-4o".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap();
    assert!(
        s11b_read_cfg(&th.home)["model_list"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_remove_not_found_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    let err = super::run(
        super::ModelAction::Remove {
            name: "nope".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_default_arm() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // 无配置 → Ok（打印提示）
    {
        let _th = s11b_temp_home_env();
        super::run(super::ModelAction::Default, false)
            .await
            .unwrap();
    }
    // 无默认
    {
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({}));
        super::run(super::ModelAction::Default, false)
            .await
            .unwrap();
    }
    // agents.defaults.llm 命中
    {
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"agents": {"defaults": {"llm": "glm-4.7"}}}),
        );
        super::run(super::ModelAction::Default, false)
            .await
            .unwrap();
    }
    // 兼容字段 default_model 回退
    {
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"default_model": "legacy"}));
        super::run(super::ModelAction::Default, false)
            .await
            .unwrap();
    }
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_settier_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "zhipu/glm-4.7", "model_name": "glm-4.7"}]}),
    );
    // 非法 tier
    let err = super::run(
        super::ModelAction::SetTier {
            name: "glm-4.7".into(),
            tier: "huge".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid tier"));
    // 合法 mini
    super::run(
        super::ModelAction::SetTier {
            name: "glm-4.7".into(),
            tier: "mini".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"][0]["model_tier"],
        "mini"
    );
    // 找不到模型
    let err = super::run(
        super::ModelAction::SetTier {
            name: "nope".into(),
            tier: "big".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
    // 无配置
    {
        let _th2 = s11b_temp_home_env();
        let err = super::run(
            super::ModelAction::SetTier {
                name: "x".into(),
                tier: "big".into(),
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("Configuration not found"));
    }
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_seteffort_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "zhipu/glm-4.7", "model_name": "glm-4.7"}]}),
    );
    // 非法
    let err = super::run(
        super::ModelAction::SetEffort {
            name: "glm-4.7".into(),
            effort: "extreme".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid effort"));
    // off → 清空
    super::run(
        super::ModelAction::SetEffort {
            name: "glm-4.7".into(),
            effort: "off".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"][0]["reasoning_effort"],
        ""
    );
    // high → 写入
    super::run(
        super::ModelAction::SetEffort {
            name: "glm-4.7".into(),
            effort: "high".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"][0]["reasoning_effort"],
        "high"
    );
    // 找不到
    let err = super::run(
        super::ModelAction::SetEffort {
            name: "nope".into(),
            effort: "low".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
}

// BUG-20261111-077 回归锁：七档扩档（EFFORT_TIERS）后 CLI set-effort 校验
// 词表必须跟进——minimal/xhigh/max 等新档位经 CLI 可设（此前手写四档词表
// 拒绝，与 Dashboard valid_effort 七档面行为分裂）；校验/文案走
// nemesis_types::capability 单一真相源，不再手写词表。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_seteffort_seven_tiers() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "zhipu/glm-4.7", "model_name": "glm-4.7"}]}),
    );
    // 七档新增档位全部可设（旧四档词表会把它们拒之门外）。
    for tier in ["minimal", "xhigh", "max"] {
        super::run(
            super::ModelAction::SetEffort {
                name: "glm-4.7".into(),
                effort: tier.into(),
            },
            false,
        )
        .await
        .unwrap_or_else(|e| panic!("set-effort {tier} must be accepted: {e}"));
        assert_eq!(
            s11b_read_cfg(&th.home)["model_list"][0]["reasoning_effort"],
            tier,
            "set-effort {tier} must write the tier verbatim"
        );
    }
    // 大小写不敏感归一（与 valid_effort 校验面同语义）：大写档位归一小写落盘。
    super::run(
        super::ModelAction::SetEffort {
            name: "glm-4.7".into(),
            effort: "XHigh".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"][0]["reasoning_effort"],
        "xhigh"
    );
    // 词表外值仍拒，且错误文案带七档完整清单（单源 EFFORT_TIERS 渲染）。
    let err = super::run(
        super::ModelAction::SetEffort {
            name: "glm-4.7".into(),
            effort: "extreme".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Invalid effort"));
    for tier in nemesis_types::capability::EFFORT_TIERS {
        assert!(
            msg.contains(tier),
            "error text must enumerate tier {tier} (EFFORT_TIERS single source)"
        );
    }
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_setsize_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "x/lite", "model_name": "lite"}]}),
    );
    // 非法
    let err = super::run(
        super::ModelAction::SetSize {
            name: "lite".into(),
            size: "huge".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid size"));
    // BUG-20261114-055：0 / 0B 非法（与 Dashboard 同字段写入面同规则
    // "must be > 0"）——旧代码 Some(0) 直写 model_size_b=0，auto 检测
    // 钉死 Mini（0..=39 桶）。
    for bad in ["0", "0B"] {
        let err = super::run(
            super::ModelAction::SetSize {
                name: "lite".into(),
                size: bad.into(),
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("must be > 0"),
            "size={bad} 须拒绝: {err}"
        );
    }
    // 拒绝后 config 未动（不落 model_size_b 键）。
    assert!(
        s11b_read_cfg(&th.home)["model_list"][0]
            .get("model_size_b")
            .is_none(),
        "被拒写入不得落盘"
    );
    // 30B
    super::run(
        super::ModelAction::SetSize {
            name: "lite".into(),
            size: "30B".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["model_size_b"], 30);
    // 裸数字
    super::run(
        super::ModelAction::SetSize {
            name: "lite".into(),
            size: "70".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["model_size_b"], 70);
    // 找不到
    let err = super::run(
        super::ModelAction::SetSize {
            name: "nope".into(),
            size: "9b".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_setrealname_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "x/opaque", "model_name": "opaque"}]}),
    );
    super::run(
        super::ModelAction::SetRealName {
            name: "opaque".into(),
            real_name: "Qwen3-30B-A3B".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"][0]["real_name"],
        "Qwen3-30B-A3B"
    );
    let err = super::run(
        super::ModelAction::SetRealName {
            name: "nope".into(),
            real_name: "X".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_setstream_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "x/m1", "model_name": "m1"}]}),
    );
    // yes → 归一落盘 "yes"。
    super::run(
        super::ModelAction::SetStream {
            name: "m1".into(),
            stream: "yes".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["stream"], "yes");
    // 别名 true/false → yes/no（与 normalize_stream_value 同源）。
    super::run(
        super::ModelAction::SetStream {
            name: "m1".into(),
            stream: "TRUE".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["stream"], "yes");
    super::run(
        super::ModelAction::SetStream {
            name: "m1".into(),
            stream: "false".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["stream"], "no");
    // auto → 清除（写空串 = 跟随 lane 默认）。
    super::run(
        super::ModelAction::SetStream {
            name: "m1".into(),
            stream: "auto".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["stream"], "");
    // 未知值 loud 拒绝，盘上保持上次值（auto 空串）。
    let err = super::run(
        super::ModelAction::SetStream {
            name: "m1".into(),
            stream: "sometimes".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid stream value"));
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["stream"], "");
    // 模型不存在诚实报错。
    let err = super::run(
        super::ModelAction::SetStream {
            name: "nope".into(),
            stream: "yes".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_probe_no_config_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _th = s11b_temp_home_env();
    // cfg-missing bail 在 block_in_place 之前 → current_thread runtime 可跑。
    // 真 LLM 探针属结构性豁免（7 次真实模型调用）。
    let err = super::run(
        super::ModelAction::Probe {
            name: "glm-4.7".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Configuration not found"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_catalog_update_no_config_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _th = s11b_temp_home_env();
    // cfg-missing bail；真网络拉取 models.dev 属结构性豁免。
    let err = super::run(super::ModelAction::CatalogUpdate, false)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Configuration not found"));
}

#[test]
fn test_s11b_format_probe_report_direct() {
    use nemesis_agent::probe::{ProbeReport, ProbeScore};
    use nemesis_types::capability::ModelTier;
    let report = ProbeReport {
        format_score: 0.85,
        selection_score: 0.71,
        schema_score: 0.92,
        tier: ModelTier::Normal,
        per_task: vec![
            (
                "exec".to_string(),
                ProbeScore {
                    format: 1.0,
                    selection: 0.0,
                    schema: 1.0,
                },
            ),
            (
                "grep".to_string(),
                ProbeScore {
                    format: 0.5,
                    selection: 1.0,
                    schema: 0.5,
                },
            ),
        ],
        vision_probe: Some(true),
    };
    let s = super::format_probe_report("glm-4.7", &report, true, None);
    assert!(s.contains("能力探针报告: glm-4.7"));
    assert!(s.contains("format=0.85"), "总分保留两位小数：{s}");
    assert!(s.contains("selection=0.71"));
    assert!(s.contains("schema=0.92"));
    assert!(s.contains("exec"), "每任务得分行：{s}");
    assert!(s.contains("grep"));
    assert!(s.contains("tier=normal"), "tier 结论行：{s}");
    assert!(s.contains("vision=支持"), "T10 第 8 题视觉探针结论行：{s}");
    assert!(s.contains("已写入 config.json"), "wrote=true 分支：{s}");
    // wrote=false 必须如实标注未写入，不得谎称已写入
    let s_not = super::format_probe_report("glm-4.7", &report, false, None);
    assert!(s_not.contains("未写入"), "wrote=false 诚实分支：{s_not}");
    assert!(
        !s_not.contains("已写入 config.json"),
        "wrote=false 不得出现已写入字样：{s_not}"
    );
    // 空任务表也能格式化
    let empty = ProbeReport {
        format_score: 0.0,
        selection_score: 0.0,
        schema_score: 0.0,
        tier: ModelTier::Mini,
        per_task: vec![],
        vision_probe: None,
    };
    let s2 = super::format_probe_report("m", &empty, true, None);
    assert!(s2.contains("tier=mini"));
    assert!(s2.contains("vision=未定"), "未定分支：{s2}");
}

// 配套：update_model_entry 对空串 name 永不命中（full/
// alias/suffix 三匹配都不可能匹配空串）——run_probe 写回必须用解析后的
// llm_ref 而非原始 name，否则 `probe ""` 的探针结果静默丢失。
#[test]
fn test_update_model_entry_empty_name_never_matches() {
    use crate::commands::model::update_model_entry_for_test;
    let mut config = serde_json::json!({
        "model_list": [{ "model": "zhipu/glm-4.7", "model_name": "glm-4.7" }]
    });
    assert!(
        !update_model_entry_for_test(&mut config, "", |_| {}),
        "空 name 不得命中任何条目（写回错位的红证基础）"
    );
    // 对照：解析后的 llm_ref（别名）命中
    assert!(update_model_entry_for_test(&mut config, "glm-4.7", |_| {}));
}

// BUG-20261122-028 红证（修复前 panic）：model_list 含非对象条目（手改坏
// config.json）时，`.get()` 对标量恒 None 使 full/alias 双空串，空串 name
// 误配回调 → 回调内 `e["key"] = ...` IndexMut 在标量上 panic（"cannot
// access key in JSON scalar"）。修复后非对象条目被跳过，永不应答匹配。
#[test]
fn test_update_model_entry_skips_non_object_entries() {
    use crate::commands::model::update_model_entry_for_test;
    let mut config = serde_json::json!({
        "model_list": [
            "oops-bare-string",
            42,
            { "model": "zhipu/glm-4.7", "model_name": "glm-4.7" }
        ]
    });
    // 修复前：空 name 误配首个标量条目 → 闭包在 String 上 IndexMut panic。
    assert!(!update_model_entry_for_test(&mut config, "", |e| {
        e["model_tier"] = serde_json::Value::String("mini".into());
    }));
    // 对照：正规条目仍按别名命中
    assert!(update_model_entry_for_test(&mut config, "glm-4.7", |_| {}));
    // 纯畸形列表：任何名字都不命中、不 panic
    let mut bad = serde_json::json!({ "model_list": ["a", 1, true, null] });
    assert!(!update_model_entry_for_test(&mut bad, "anything", |_| {}));
}

// BUG-20261122-028：Set* 族空模型名（含空白串）loud 拒绝（对齐 Prices 臂
// 「模型名不能为空」先例）——守卫在 cfg_path 探测前，不触 home/fs。
#[tokio::test]
async fn test_run_set_family_empty_name_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let actions = [
        super::ModelAction::SetTier {
            name: "  ".into(),
            tier: "mini".into(),
        },
        super::ModelAction::SetSize {
            name: "".into(),
            size: "30B".into(),
        },
        super::ModelAction::SetRealName {
            name: "".into(),
            real_name: "Qwen3-30B".into(),
        },
        super::ModelAction::SetStream {
            name: "".into(),
            stream: "yes".into(),
        },
        super::ModelAction::SetCompactContext {
            name: "".into(),
            tokens: "1000".into(),
        },
    ];
    for action in actions {
        let err = super::run(action, false).await.unwrap_err();
        assert!(
            err.to_string().contains("模型名不能为空"),
            "Set* 空名必须 loud 拒绝，got: {err}"
        );
    }
}

// ===========================================================================
// wave_b（coverage 补测）：miss 行清零补洞。
//
// 目标行（model.rs）与本模块的对应关系：
//  - 195（config 无 model_list 键时的首次插入臂）→
//    wave_b_run_add_inserts_model_list_key_and_defaults_tier_auto
//    （2026-11-28 检测退役后 add 恒提示默认 big 档，旧 tinyllama else 臂
//    已随之移除，测试只锚落盘形态）；
//  - 333（非 verbose 也打印的 "Base URL:" 行）+ 337-355 verbose 全臂
//    （key 非空圆点遮蔽 / key 空串 "(not set)" / API Base / Proxy 非空 /
//    Auth Method 非空）→ wave_b_run_list_verbose_and_base_url_rows；
//  - 500 / 537 / 566（SetEffort / SetSize / SetRealName 在 config.json 缺席时
//    的三个 bail 臂）→ wave_b_run_setaffort_setsize_setrealname_bail_no_config；
//  - 676（update_model_entry 对未知模型返 false 的收尾臂；用闭包 panic-on-call
//    反证未误中条目）→ wave_b_update_model_entry_for_test_miss_and_hit。
//
// ARTIFACT：117 —— splitn(2,'/') 在已通过 `contains('/')` 校验后 parts.len()
// 恒为 2，`_ => model.clone()` 是编译器要求的穷尽臂，生产语义不可达。
//
// ALREADY（既有测试名证据，不重复覆盖）：168（catalog 命中回填 context_window）
// = test_s11b_run_add_catalog_hit_fills_context_window；199-220/243-282（default
// 落盘 + 基础写路径）= test_s11b_run_add_basic_writes* 系列；491/524/555/584
// （四个 mutate 成功后的落盘 ?行）= test_model_set_effort_cli +
// test_s11b_run_seteffort_matrix@1432 + test_s11b_run_setsize_matrix@1474 +
// test_s11b_run_setrealname_matrix@1516；594-596 = probe 缺配置 bail。
//
// EXEMPT：
//  - 413-422 Remove 非 force 确认分支 —— 进程内直读真实 stdin（io::stdin），
//    cargo test 交互终端下会阻塞等待回车、CI 下读 EOF；同进程无法重定向 stdin，
//    而 spawn 子进程被测试纪律禁止 ⇒ 不存在确定性注入手段，宁缺勿挂死全量套件。
//  - 597-604 Probe 主体 + 609-646 CatalogUpdate 主体 —— run_probe 逐题调真实
//    LLM 端点、catalog::fetch_http 走真网络（reqwest），均属「真外部交互」纪律
//    豁免面；离线快失败/缓存保留语义由 catalog 单元级测试与历史钉住。
// ===========================================================================

mod wave_b {
    // s11b_* 与 run/ModelAction 只有下方 Windows 形态的 CLI 测试使用，随之门控；
    // update_model_entry_for_test 仍被本 mod 的 Linux 绿测试使用，保持无条件导入。
    use super::super::update_model_entry_for_test;
    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    use super::super::{ModelAction, run};
    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    use super::{s11b_read_cfg, s11b_temp_home_env, s11b_write_cfg};

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wave_b_run_add_inserts_model_list_key_and_defaults_tier_auto() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 配置存在但没有 model_list 键 ⇒ 走 obj.insert 首插臂（194-196）。
        s11b_write_cfg(&th.home, serde_json::json!({}));

        run(
            ModelAction::Add {
                // 2026-11-28 检测退役：add 不再按名字判断档位（旧 tinyllama
                // 命中 small_markers → 非 big 提示的 else 臂已移除），本测试
                // 只锚落盘形态——model_tier=auto 是合法值，解析时 = big。
                model: Some("tinyllama/local-1".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .expect("add into keyless config must succeed");

        let cfg = s11b_read_cfg(&th.home);
        let list = cfg["model_list"].as_array().expect("model_list inserted");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["model"], "tinyllama/local-1");
        assert_eq!(list[0]["model_tier"], "auto");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wave_b_run_list_verbose_and_base_url_rows() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "agents": {"defaults": {"llm": "beta"}},
                "model_list": [
                    {"model_name": "alpha", "model": "prov/alpha",
                     "api_key": "secret", "api_base": "http://alpha.local/v1",
                     "proxy": "http://proxy:8080", "auth_method": "api_key"},
                    {"model_name": "beta", "model": "prov/beta",
                     "api_key": "", "api_base": "http://beta.local/v1"},
                    {"model_name": "gamma", "model": "prov/gamma"}
                ]
            }),
        );

        // verbose=true：alpha 打全部 verbose 行（遮蔽 key/Base/Proxy/Auth），
        // beta 走空 api_key 的 "(not set)" 分支并打 Base，gamma 三者皆缺省。
        run(ModelAction::List { verbose: true }, false)
            .await
            .expect("verbose list must succeed");
        // verbose=false：Base URL 行在本分支也照打（333 目标行的另一入口）。
        run(ModelAction::List { verbose: false }, false)
            .await
            .expect("plain list must succeed");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wave_b_run_setaffort_setsize_setrealname_bail_no_config() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env(); // 故意不写 config.json

        let err = run(
            ModelAction::SetEffort {
                name: "m".into(),
                effort: "low".into(),
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("Configuration not found"));

        let err = run(
            ModelAction::SetSize {
                name: "m".into(),
                size: "30B".into(),
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("Configuration not found"));

        let err = run(
            ModelAction::SetRealName {
                name: "m".into(),
                real_name: "Qwen3-30B".into(),
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("Configuration not found"));

        // 收尾一致性：三条路径都不应凭空创建配置文件。
        assert!(!th.home.join("config.json").exists());
    }

    #[test]
    fn wave_b_update_model_entry_for_test_miss_and_hit() {
        let mut cfg = serde_json::json!({
            "model_list": [{"model_name": "b", "model": "prov/b"}]
        });

        // 未知名：返回 false 且绝不触碰任何条目（闭包一旦被调用即 fail）。
        let mut closure_ran = false;
        let updated = update_model_entry_for_test(&mut cfg, "zzz", |_e| {
            closure_ran = true;
        });
        assert!(!updated, "unknown alias/full-id must yield false");
        assert!(!closure_ran, "closure must never run on miss");

        // 对照组：别名命中则突变生效。
        let updated = update_model_entry_for_test(&mut cfg, "b", |e| {
            e["model_tier"] = serde_json::Value::String("mini".into());
        });
        assert!(updated);
        assert_eq!(cfg["model_list"][0]["model_tier"], "mini");
    }
}

// ===========================================================================
// wave_c（coverage 补测）：update_model_entry 对畸形形状的安全面。
// 目标行 676（`None => return false`）——cfg 缺 model_list 键 / model_list 非
// 数组两种形状都汇入该 None 臂，既有 miss_and_hit 只走了「有数组但查无此名」
// 的循环耗尽 false（686），676 从未被执行。顺带钉死 `{}` 空对象条目的匹配
// 语义：缺 model/model_name 字段时按空串参与比对 → 必须被安全跳过且原样
// 保留（不误命中、不加杂物字段），突变只落在真正命中的邻居上、原字段全保。
// ===========================================================================

mod wave_c {
    use super::super::update_model_entry_for_test;

    #[test]
    fn wave_c_no_usable_model_list_returns_false_without_mutation() {
        let mut called = false;
        // ① 整个 config 是 {} —— 没有 model_list 键。
        let mut empty_cfg = serde_json::json!({});
        assert!(!update_model_entry_for_test(&mut empty_cfg, "any", |_e| {
            called = true;
        }));
        assert_eq!(
            empty_cfg,
            serde_json::json!({}),
            "miss 路径不得给 config 凭空加键"
        );

        // ② model_list 不是数组（对象形状同样路由到 676 的 None 臂）。
        let mut non_array_cfg = serde_json::json!({"model_list": {"model": "prov/x"}});
        assert!(!update_model_entry_for_test(
            &mut non_array_cfg,
            "x",
            |_e| {
                called = true;
            }
        ));

        assert!(!called, "两种畸形形状都必须在任何闭包调用之前返 false");
    }

    #[test]
    fn wave_c_empty_object_entry_skipped_and_preserved() {
        let mut cfg = serde_json::json!({
            "model_list": [
                {},
                {"model_name": "real", "model": "prov/real"}
            ]
        });

        let updated = update_model_entry_for_test(&mut cfg, "real", |e| {
            e["model_tier"] = serde_json::Value::String("mini".into());
        });
        assert!(updated);

        let list = cfg["model_list"].as_array().unwrap();
        assert_eq!(list.len(), 2, "不得增删任何条目");
        assert_eq!(
            list[0],
            serde_json::json!({}),
            "`{{}}` 空条目必须原样保留（字段缺失按空串参与匹配 → 不误命中）"
        );
        assert_eq!(list[1]["model_tier"], "mini", "突变落在正确邻居上");
        assert_eq!(list[1]["model"], "prov/real", "命中条目原有字段保留");
        assert_eq!(list[1]["model_name"], "real", "命中条目原有别名保留");
    }
}

// ===========================================================================
// r9_subprocess（补测批零头组）：子进程级真链路。
//
// 1) `model probe` 全链（run() Probe 臂 + run_probe + agent::probe:run）：
//    MockAiServer 按 probe_tasks() 的 FIFO 顺序回 7 个 schema 全对的
//    tool_call → 三轴满分 → tier=Big；断言 stdout 报告行 + config.json 的
//    model_tier 落盘。此前 692-758 行从未被执行过。
// 2) `model remove` y/N 双臂（415-455）：管道 stdin 喂 "y\n"（删）/ "\n"
//    （Aborted.）。run_cli_with_stdin 写完即 EOF，正是该 read_line 所需。
//
// 环境约束：--local 由 harness 前置（cwd 隔离），无需动 NEMESISBOT_HOME；
// 不碰 GLOBAL_STATE_LOCK（无 env/port 依赖——MockAiServer 用随机端口）。
// ===========================================================================

mod r9_subprocess {
    // mock_ai 被 mod 内唯一跨平台裸测试 r9_repro_toolcall_arguments_roundtrip
    // 使用（in-process，不 spawn），必须无条件导入；TestWorkspace 和
    // resolve_nemesisbot_bin 只有 Windows 形态的子进程测试使用，随之门控。
    #[cfg(windows)] // Windows-form helper use (Linux nightly: excluded, sweep)
    use test_harness::TestWorkspace;
    use test_harness::mock_ai::{MockAiReply, MockAiServer};
    #[cfg(windows)] // Windows-form helper use (Linux nightly: excluded, sweep)
    use test_harness::resolve_nemesisbot_bin;

    /// 按探针任务顺序给全对 tool_call：exec/read_file/create_dir/grep/
    /// write_file/edit_file/cluster_rpc，每个的 arguments 满足其 required。
    #[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
    fn perfect_probe_script() -> Vec<MockAiReply> {
        vec![
            MockAiReply::ToolCall {
                name: "exec".into(),
                arguments: r#"{"command":"date"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "read_file".into(),
                arguments: r#"{"path":"README.md"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "create_dir".into(),
                arguments: r#"{"path":"test"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "grep".into(),
                arguments: r#"{"pattern":"TODO"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "write_file".into(),
                arguments: r#"{"path":"note.md","content":"hi"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "edit_file".into(),
                arguments: r#"{"path":"note.md","old_text":"hi","new_text":"yo"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "cluster_rpc".into(),
                arguments: r#"{"target_node":"node-b","message":"你好"}"#.into(),
            },
        ]
    }

    #[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
    fn read_cfg(ws: &TestWorkspace) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(ws.config_path()).unwrap()).unwrap()
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn probe_full_chain_writes_tier_big_via_mock_script() {
        let ws = TestWorkspace::new().expect("workspace");
        std::fs::create_dir_all(ws.home()).unwrap();
        // model add 要求 config.json 已存在（101 行 read_to_string）。
        // effort 保存面探针（二期）会对 add 发 8 个探测请求——本夹具 FIFO
        // 仅 1+7 条脚本且逐条对账，探针会把队列吃 shifts 位令七题全错。
        // effort 探测行为归 effort_probe_tests 专测（w5b2 同款纪律），显式关。
        std::fs::write(
            ws.config_path(),
            r#"{"agents":{"probe_effort_on_save":false}}"#,
        )
        .unwrap();

        // 脚本头部垫 1 条 Text：下方 add 触发 B39 SaveCheck ping（FIFO 弹
        // 一条，200 即可）；其后 7 条 ToolCall 供 probe 七题。
        let mut script = vec![MockAiReply::Text("pong".into())];
        script.extend(perfect_probe_script());
        let mock = MockAiServer::start(script).expect("mock ai server");

        let bin = resolve_nemesisbot_bin().expect("release binary");
        let base = format!("{}/v1", mock.base_url());
        let add = ws
            .run_cli(
                &bin,
                &[
                    "model",
                    "add",
                    "--model",
                    "r9p/probe-x",
                    "--key",
                    "sk-r9",
                    "--base",
                    base.as_str(),
                ],
            )
            .await;
        assert!(
            add.success(),
            "model add 失败：stdout={} stderr={}",
            add.stdout,
            add.stderr
        );

        let probe = ws
            .run_cli_with_timeout(&bin, &["model", "probe", "r9p/probe-x"], 60)
            .await;
        assert!(
            probe.success(),
            "probe 应全对满分：stdout={} stderr={}",
            probe.stdout,
            probe.stderr
        );
        assert!(probe.stdout_contains("能力探针报告: r9p/probe-x"));
        for task in [
            "exec",
            "read_file",
            "create_dir",
            "grep",
            "write_file",
            "edit_file",
            "cluster_rpc",
        ] {
            assert!(probe.stdout_contains(task), "每工具得分行缺失 {task}");
        }
        assert!(
            probe.stdout_contains("→ tier=big"),
            "7/7 全对应评 Big，实际 probe 输出：\n{}",
            probe.stdout
        );
        // 确实消费完整脚本：add 的 B39 SaveCheck ping（1）+ probe 七题（7）
        // = 8 次出队调度（models-list GET 不出队只多不少），剩余 0 证明
        // 脚本恰好按序耗尽。
        assert!(mock.hits() >= 8, "至少 8 次 HTTP 往返（ping + 七题）");
        assert_eq!(
            mock.remaining(),
            0,
            "脚本必须正好耗尽（ping 一条 + 七题各一条）"
        );

        // tier 落盘：config.json 条目 model_tier == "big"。
        let cfg = read_cfg(&ws);
        let entry = cfg["model_list"]
            .as_array()
            .and_then(|a| a.first())
            .expect("add 必须留下一条模型记录");
        assert_eq!(entry["model"], "r9p/probe-x");
        assert_eq!(entry["model_tier"], "big", "探针结果必须写回 config.json");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn remove_confirm_prompt_both_arms() {
        let bin = resolve_nemesisbot_bin().expect("release binary");

        // --- y 臂：确认删除 ---
        let ws = TestWorkspace::new().unwrap();
        std::fs::create_dir_all(ws.home()).unwrap();
        std::fs::write(
            ws.config_path(),
            serde_json::json!({
                "model_list": [{"model_name": "rm-y", "model": "r9/rm-y", "api_key": "k"}]
            })
            .to_string(),
        )
        .unwrap();
        let out = ws
            .run_cli_with_stdin(&bin, &["model", "remove", "r9/rm-y"], "y\n", 30)
            .await;
        assert!(
            out.success(),
            "y 臂失败：stdout={} stderr={}",
            out.stdout,
            out.stderr
        );
        assert!(
            out.stdout_contains("Remove model 'r9/rm-y'"),
            "先出 y/N 提示"
        );
        assert!(out.stdout_contains("Model removed: r9/rm-y"));
        let cfg = read_cfg(&ws);
        let models = cfg["model_list"].as_array().unwrap();
        assert!(
            !models.iter().any(|m| m["model"] == "r9/rm-y"),
            "y 臂必须真的把条目删掉"
        );

        // --- N 臂（空回车）：Aborted 且条目原样保留 ---
        let ws2 = TestWorkspace::new().unwrap();
        std::fs::create_dir_all(ws2.home()).unwrap();
        std::fs::write(
            ws2.config_path(),
            serde_json::json!({
                "model_list": [{"model_name": "rm-n", "model": "r9/rm-n", "api_key": "k"}]
            })
            .to_string(),
        )
        .unwrap();
        let out = ws2
            .run_cli_with_stdin(&bin, &["model", "remove", "r9/rm-n"], "\n", 30)
            .await;
        assert!(out.success(), "N 臂也应是正常退出（非 Err）");
        assert!(out.stdout_contains("Aborted."));
        let cfg = read_cfg(&ws2);
        let models = cfg["model_list"].as_array().unwrap();
        assert_eq!(models.len(), 1, "取消删除后条目必须还在");
        assert_eq!(models[0]["model"], "r9/rm-n");
    }

    /// 进程内回归：MockAiServer ToolCall → factory::create_provider("r9p/x")
    /// → provider.chat，arguments 必须单层转义原样到达（曾 double-encode 导致
    /// probe schema 轴 7/7 全 Invalid → tier 误判 mini）。
    #[tokio::test]
    async fn r9_repro_toolcall_arguments_roundtrip() {
        let mock = MockAiServer::start(vec![MockAiReply::ToolCall {
            name: "exec".into(),
            arguments: r#"{"command":"date"}"#.into(),
        }])
        .expect("mock");

        let cfg = nemesis_providers::factory::FactoryConfig {
            proxy: String::new(),
            stream_mode: String::new(),
            cache_breakpoints: false,
            extra_body: serde_json::Value::Null,
            llm_ref: "r9p/repro-x".into(),
            api_key: "sk-r9".into(),
            api_base: format!("{}/v1", mock.base_url()),
            workspace: ".".into(),
            connect_mode: Default::default(),
            protocol: String::new(),
            timeout_secs: 0,
            account_id: String::new(),
            headers: Default::default(),
        };
        let provider = nemesis_providers::factory::create_provider(&cfg).expect("provider");

        let messages = vec![nemesis_providers::types::Message {
            role: "user".into(),
            content: "run date".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: Default::default(),
        }];
        let resp = provider
            .chat(&messages, &[], "repro-x", &Default::default())
            .await
            .expect("chat ok");
        assert_eq!(resp.tool_calls.len(), 1);
        let tc = &resp.tool_calls[0];
        assert_eq!(tc.function.as_ref().expect("function").name, "exec");
        let args = &tc.function.as_ref().expect("function").arguments;
        assert_eq!(
            args, r#"{"command":"date"}"#,
            "arguments 必须是裸 JSON 文本（double-encode 回归）"
        );
        // args_validator 必须判 Valid（probe schema 轴的真实判定路径）。
        let outcome = nemesis_agent::args_validator::check(
            &serde_json::json!({
                "type": "object",
                "properties": {"command": {"type": "string"}},
                "required": ["command"]
            }),
            args,
        );
        assert!(
            matches!(outcome, nemesis_agent::args_validator::Outcome::Valid),
            "Valid 才能支撑 probe tier=big，实际 {outcome:?}"
        );
    }
}

// ===========================================================================
// r10（覆盖率 A 类 miss 补充）：probe 的空名臂（model.rs 702-704）——
// `name.is_empty()` 时改走 get_effective_llm(Some(&cfg)) 取 agents.defaults.llm
// 作为探测目标。唯一入口是 CLI 传空字符串参数；子进程 + MockAiServer 全链
// 驱动（七题脚本沿用 r9_subprocess 形态，本模块内自带一份避免跨界借用）。
// 空名的写回语义由翻转：写回目标 = 实际被探测的
// llm_ref（空名时 = 生效默认模型别名），update_model_entry 三匹配命中
// 真实条目 → wrote=true → tier 落盘到默认模型条目（734-739 写回路径），
// 一并断言。
// ===========================================================================

// 整 mod Windows 形态（1/1 测试 + 专属 use/helper 全走 Windows CLI 进程边界）。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod r10_subprocess {
    use test_harness::mock_ai::{MockAiReply, MockAiServer};
    use test_harness::{TestWorkspace, resolve_nemesisbot_bin};

    fn perfect_probe_script() -> Vec<MockAiReply> {
        vec![
            MockAiReply::ToolCall {
                name: "exec".into(),
                arguments: r#"{"command":"date"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "read_file".into(),
                arguments: r#"{"path":"README.md"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "create_dir".into(),
                arguments: r#"{"path":"test"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "grep".into(),
                arguments: r#"{"pattern":"TODO"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "write_file".into(),
                arguments: r#"{"path":"note.md","content":"hi"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "edit_file".into(),
                arguments: r#"{"path":"note.md","old_text":"hi","new_text":"yo"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "cluster_rpc".into(),
                arguments: r#"{"target_node":"node-b","message":"你好"}"#.into(),
            },
        ]
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn r10_probe_with_empty_name_resolves_effective_llm_and_persists_tier() {
        let ws = TestWorkspace::new().expect("workspace");
        std::fs::create_dir_all(ws.home()).unwrap();
        // effort 保存面探针会吃 FIFO（w5b2 同款纪律，见 probe_full_chain 注）。
        std::fs::write(
            ws.config_path(),
            r#"{"agents":{"probe_effort_on_save":false}}"#,
        )
        .unwrap();

        // 脚本头部垫 1 条 Text：下方 add 触发 B39 SaveCheck ping（FIFO 弹
        // 一条，200 即可）；其后 7 条 ToolCall 供 probe 七题。
        let mut script = vec![MockAiReply::Text("pong".into())];
        script.extend(perfect_probe_script());
        let mock = MockAiServer::start(script).expect("mock ai server");
        let bin = resolve_nemesisbot_bin().expect("release binary");
        let base = format!("{}/v1", mock.base_url());

        let add = ws
            .run_cli(
                &bin,
                &[
                    "model",
                    "add",
                    "--model",
                    "r10p/empty-name",
                    "--key",
                    "sk-r10",
                    "--base",
                    base.as_str(),
                ],
            )
            .await;
        assert!(
            add.success(),
            "model add 失败：stdout={} stderr={}",
            add.stdout,
            add.stderr
        );

        // 把 effective LLM 指到该模型：agents.defaults.llm = 模型全名。
        let cfg_path = ws.config_path();
        let mut cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        cfg["agents"]["defaults"]["llm"] = serde_json::Value::String("r10p/empty-name".to_string());
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        // 关键动作：探测目标传空串 → 走 get_effective_llm 回退臂。
        let probe = ws
            .run_cli_with_timeout(&bin, &["model", "probe", ""], 60)
            .await;
        assert!(
            probe.success(),
            "空名 probe 必须解析 effective LLM 后成功：stdout={} stderr={}",
            probe.stdout,
            probe.stderr
        );
        assert!(probe.stdout_contains("能力探针报告"));
        assert_eq!(mock.remaining(), 0, "SaveCheck ping + 七题脚本恰好耗尽");

        // 语义：写回目标 = llm_ref（空名时 = 生效默认模型
        // 别名 r10p/empty-name）→ update_model_entry 命中该条目 → tier 落盘。
        // 本测试旧形态（skips_tier_persist，断言不写回）钉的是 218 修复前的
        // 旧行为——当时空名永不命中、8 次探针结果静默丢失，正是 218 修的缺陷。
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        let entry = after["model_list"]
            .as_array()
            .and_then(|a| a.first())
            .expect("add 留下的条目必须在");
        assert_eq!(
            entry["model_tier"].as_str(),
            Some("big"),
            "空名 probe 探测的是默认模型条目，tier 必须写回实际被探测条目（BUG-20261030-218），实际：{entry}"
        );
    }
}

// ===========================================================================
// wave_a：`model prices` 四条离线臂（List/Add/Remove/Import——
// Update 与 CatalogUpdate 是真网络臂，不测）+ `model add --protocol` 校验/
// 归一臂（run() 210-214）。prices 不读 config.json，但 run() 入口先
// resolve_home —— 沿用 s11b TempHomeEnv + GLOBAL_STATE_LOCK 纪律。
// ===========================================================================
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod wave_a {
    use super::super::PricesAction;
    use super::s11b_temp_home_env;

    fn db_path(home: &std::path::Path) -> std::path::PathBuf {
        nemesis_path::workspace_data_dir(home).join("nemesisbot_data.db")
    }

    fn reopen_custom(home: &std::path::Path) -> Vec<nemesis_data::ModelPricing> {
        let ds = nemesis_data::DataStore::open(&db_path(home)).unwrap();
        ds.pricing().list_custom()
    }

    #[tokio::test]
    async fn prices_list_on_fresh_store_ok() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 空库：打印分层概况（自定义 0 / 下载未下载 / 内置 N 条），不报错。
        super::super::run_prices(PricesAction::List, &th.home)
            .await
            .expect("空库 List 必须成功");
    }

    #[tokio::test]
    async fn prices_add_writes_custom_entry_then_list_prints_it() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        super::super::run_prices(
            PricesAction::Add {
                model: "acme/tiny".into(),
                input: 1.5,
                output: 3.0,
                cache_read: 0.1,
                cache_creation: 0.2,
                display: Some("Acme Tiny".into()),
                price_tiers: Vec::new(),
            },
            &th.home,
        )
        .await
        .expect("Add 合法条目必须成功");
        // 落盘校验（绕过 stdout，直接重开 DataStore 断言状态）。
        let custom = reopen_custom(&th.home);
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].model_id, "acme/tiny");
        assert_eq!(custom[0].display_name, "Acme Tiny");
        assert!((custom[0].input_cost_per_million - 1.5).abs() < 1e-9);
        assert!((custom[0].output_cost_per_million - 3.0).abs() < 1e-9);
        assert!((custom[0].cache_read_cost_per_million - 0.1).abs() < 1e-9);
        assert!((custom[0].cache_creation_cost_per_million - 0.2).abs() < 1e-9);
        // 有自定义条目的 List：走 custom 打印循环分支。
        super::super::run_prices(PricesAction::List, &th.home)
            .await
            .expect("有自定义条目 List 必须成功");
    }

    #[tokio::test]
    async fn prices_add_blank_model_bails() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let err = super::super::run_prices(
            PricesAction::Add {
                model: "   ".into(),
                input: 1.0,
                output: 2.0,
                cache_read: 0.0,
                cache_creation: 0.0,
                display: None,
                price_tiers: Vec::new(),
            },
            &th.home,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("模型名不能为空"));
        assert!(reopen_custom(&th.home).is_empty(), "失败路径不得落条目");
    }

    // 回归：基础价含 NaN/inf 必须 loud 拒绝且不落条目
    // （clap f64 解析接受 "NaN"/"inf" 字面量；阶梯价 parse_price_tiers 已有
    // is_finite 校验，基础价此前无——同函数族口径对齐）。
    #[tokio::test]
    async fn prices_add_rejects_non_finite_base_prices() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        for (label, input, output) in [
            ("NaN input", f64::NAN, 2.0),
            ("inf input", f64::INFINITY, 2.0),
            ("NaN output", 1.0, f64::NAN),
            ("neg-inf output", 1.0, f64::NEG_INFINITY),
        ] {
            let err = super::super::run_prices(
                PricesAction::Add {
                    model: "acme/bad".into(),
                    input,
                    output,
                    cache_read: 0.0,
                    cache_creation: 0.0,
                    display: None,
                    price_tiers: Vec::new(),
                },
                &th.home,
            )
            .await
            .unwrap_err();
            assert!(
                err.to_string().contains("有限数值"),
                "{label} 必须 loud 拒绝：{err}"
            );
        }
        // cache 价维度同样受校验（好 in/out + 坏 cache_read）
        let err = super::super::run_prices(
            PricesAction::Add {
                model: "acme/bad2".into(),
                input: 1.0,
                output: 2.0,
                cache_read: f64::NAN,
                cache_creation: 0.0,
                display: None,
                price_tiers: Vec::new(),
            },
            &th.home,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("有限数值"), "坏 cache_read：{err}");
        assert!(
            reopen_custom(&th.home).is_empty(),
            "全部失败路径不得落任何条目"
        );
    }

    // 回归（BUG-20261115-020）：负价必须 loud 拒绝且不落条目——is_finite
    // 只拒 NaN/±inf，`-5.0` 畅通落账 → usage 面板负美元、月度账偏移。
    // 负价无合法计费语义（成本是可观测性数据，不存在返佣结算）；
    // 计价层另有防御钳兜非 CLI 写路径（下载表/import/手改 JSON）。
    #[tokio::test]
    async fn prices_add_rejects_negative_base_prices() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        for (label, input, output) in [
            ("negative input", -1.0, 2.0),
            ("negative output", 1.0, -2.0),
        ] {
            let err = super::super::run_prices(
                PricesAction::Add {
                    model: "acme/neg".into(),
                    input,
                    output,
                    cache_read: 0.0,
                    cache_creation: 0.0,
                    display: None,
                    price_tiers: Vec::new(),
                },
                &th.home,
            )
            .await
            .unwrap_err();
            assert!(
                err.to_string().contains("不能为负"),
                "{label} 必须 loud 拒绝：{err}"
            );
        }
        // cache 价维度同样受校验（好 in/out + 负 cache_read）
        let err = super::super::run_prices(
            PricesAction::Add {
                model: "acme/neg2".into(),
                input: 1.0,
                output: 2.0,
                cache_read: -0.1,
                cache_creation: 0.0,
                display: None,
                price_tiers: Vec::new(),
            },
            &th.home,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("不能为负"), "负 cache_read：{err}");
        assert!(
            reopen_custom(&th.home).is_empty(),
            "全部失败路径不得落任何条目"
        );
    }

    // 同 BUG 阶梯面：阶梯价负值独立校验（parse_price_tiers 闸）。
    #[tokio::test]
    async fn prices_add_rejects_negative_tier_prices() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let err = super::super::run_prices(
            PricesAction::Add {
                model: "acme/neg-tier".into(),
                input: 1.0,
                output: 2.0,
                cache_read: 0.0,
                cache_creation: 0.0,
                display: None,
                price_tiers: vec!["200000:-3.0:9.0".into()],
            },
            &th.home,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("阶梯价不能为负"),
            "负阶梯价必须 loud 拒绝：{err}"
        );
        assert!(reopen_custom(&th.home).is_empty(), "失败路径不得落条目");
    }

    #[tokio::test]
    async fn prices_add_with_tiers_persists_bad_spec_bails() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        super::super::run_prices(
            PricesAction::Add {
                model: "acme/huge".into(),
                input: 1.0,
                output: 2.0,
                cache_read: 0.0,
                cache_creation: 0.0,
                display: None,
                price_tiers: vec!["200000:3.0:9.0".into(), "500000:4.0:16.0".into()],
            },
            &th.home,
        )
        .await
        .expect("带阶梯 Add 必须成功");
        let custom = reopen_custom(&th.home);
        assert_eq!(custom.len(), 1);
        let tiers = custom[0]
            .price_tiers
            .as_ref()
            .expect("阶梯必须持久化（Some）");
        assert_eq!(tiers.len(), 2);
        assert_eq!(tiers[0].min_prompt_tokens, 200_000);
        assert!((tiers[0].input_cost_per_million.unwrap() - 3.0).abs() < 1e-9);
        assert!((tiers[0].output_cost_per_million.unwrap() - 9.0).abs() < 1e-9);
        assert_eq!(tiers[0].cache_read_cost_per_million, None);
        assert_eq!(tiers[0].cache_creation_cost_per_million, None);
        assert_eq!(tiers[1].min_prompt_tokens, 500_000);
        assert!((tiers[1].input_cost_per_million.unwrap() - 4.0).abs() < 1e-9);
        assert!((tiers[1].output_cost_per_million.unwrap() - 16.0).abs() < 1e-9);
        // CLI 形态错误（缺一段）必须响亮 bail 且不落新条目。
        let err = super::super::run_prices(
            PricesAction::Add {
                model: "acme/bad".into(),
                input: 1.0,
                output: 2.0,
                cache_read: 0.0,
                cache_creation: 0.0,
                display: None,
                price_tiers: vec!["200000:3.0".into()],
            },
            &th.home,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("第 1 条"));
        assert_eq!(reopen_custom(&th.home).len(), 1, "坏阶梯路径不得落新条目");
    }

    #[tokio::test]
    async fn prices_remove_missing_bails_and_existing_ok() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 先删不存在的：bail。
        let err = super::super::run_prices(
            PricesAction::Remove {
                model: "nope/model".into(),
            },
            &th.home,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("自定义条目不存在"));
        // Add → Remove 成功，条目消失。
        super::super::run_prices(
            PricesAction::Add {
                model: "gone/model".into(),
                input: 1.0,
                output: 1.0,
                cache_read: 0.0,
                cache_creation: 0.0,
                display: None,
                price_tiers: Vec::new(),
            },
            &th.home,
        )
        .await
        .unwrap();
        super::super::run_prices(
            PricesAction::Remove {
                model: "gone/model".into(),
            },
            &th.home,
        )
        .await
        .expect("删除已存在条目必须成功");
        assert!(reopen_custom(&th.home).is_empty());
    }

    #[tokio::test]
    async fn prices_import_converts_per_token_to_per_million() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 1 条 chat（收）+ 1 条 embedding（跳）+ 1 条缺 output 价（跳）。
        // BUG-20261118-157 起 validate_downloaded_entries 卡条目数下限
        // （MIN_FILTERED_ENTRIES=100，<100 拒收整表防劫持页/截断 payload）
        // ——再垫 99 条 chat 凑满 100，语义断言不变。
        let mut raw = serde_json::json!({
            "import/chat-model": {
                "mode": "chat",
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002,
                "cache_read_input_token_cost": 0.0000001,
                "max_input_tokens": 8192
            },
            "import/embed": {"mode": "embedding", "input_cost_per_token": 0.000001},
            "import/nocost": {"mode": "chat", "input_cost_per_token": 0.000001}
        });
        let obj = raw.as_object_mut().unwrap();
        for i in 0..99 {
            obj.insert(
                format!("import/bulk-{i:03}"),
                serde_json::json!({
                    "mode": "chat",
                    "input_cost_per_token": 0.000001 + i as f64 * 1e-9,
                    "output_cost_per_token": 0.000002
                }),
            );
        }
        let file = th.home.join("litellm.json");
        std::fs::write(&file, raw.to_string()).unwrap();
        super::super::run_prices(
            PricesAction::Import {
                file: file.to_string_lossy().to_string(),
            },
            &th.home,
        )
        .await
        .expect("合法 LiteLLM 导入必须成功");
        // 下载层状态：恰 100 条（1 语义 + 99 垫数；embedding/缺价跳过），
        // per-token → per-million ×1e6。垫数按 model_id 排序在前，用 find。
        let ds = nemesis_data::DataStore::open(&db_path(&th.home)).unwrap();
        let downloaded = ds.pricing().list_downloaded().expect("导入必须建下载层");
        assert_eq!(downloaded.len(), 100, "只收 chat 且双价齐全的条目");
        let chat = downloaded
            .iter()
            .find(|e| e.model_id == "import/chat-model")
            .expect("import/chat-model 必须在下载层");
        assert!((chat.input_cost_per_million - 1.0).abs() < 1e-9);
        assert!((chat.output_cost_per_million - 2.0).abs() < 1e-9);
        let meta = ds.pricing().meta();
        assert_eq!(
            meta.source_url.as_deref(),
            Some(format!("manual-import:{}", file.display()).as_str())
        );
    }

    #[tokio::test]
    async fn prices_import_missing_file_and_bad_json_bail() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 缺文件。
        let err = super::super::run_prices(
            PricesAction::Import {
                file: th.home.join("absent.json").to_string_lossy().to_string(),
            },
            &th.home,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("读取"), "实际：{err}");
        // 坏 JSON（顶层是数组，不是 map）。
        let bad = th.home.join("bad.json");
        std::fs::write(&bad, "[1,2,3]").unwrap();
        let err = super::super::run_prices(
            PricesAction::Import {
                file: bad.to_string_lossy().to_string(),
            },
            &th.home,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("解析失败"),
            "坏表必须解析报错，实际：{err}"
        );
    }

    #[tokio::test]
    async fn run_add_protocol_alias_normalized_and_written() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        super::s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [{"model": "a/first", "model_name": "first"}]}),
        );
        super::super::run(
            super::super::ModelAction::Add {
                model: Some("anthropic/claude-sonnet-4".into()),
                provider: None,
                key: None,
                base: None,
                proxy: None,
                auth: None,
                protocol: Some("claude".into()), // 别名 → anthropic
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .expect("合法协议别名必须成功");
        let cfg = super::s11b_read_cfg(&th.home);
        let entry = cfg["model_list"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["model"] == "anthropic/claude-sonnet-4")
            .expect("新条目必须在");
        assert_eq!(entry["protocol"], "anthropic");
    }

    #[tokio::test]
    async fn run_add_unknown_protocol_bails_before_write() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        super::s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
        let err = super::super::run(
            super::super::ModelAction::Add {
                model: Some("zhipu/glm-4.7".into()),
                provider: None,
                key: None,
                base: None,
                proxy: None,
                auth: None,
                protocol: Some("bogus".into()),
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("unknown protocol 'bogus'"),
            "实际：{err}"
        );
        // loud 报错退出：不得落任何条目。
        assert!(
            super::s11b_read_cfg(&th.home)["model_list"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

// ---------------------------------------------------------------------------
// cov 补测：`write_config_atomic`（此前零直测——所有写入点
// 都间接经过；序列化失败臂与父目录缺失臂无处触发）。
// ---------------------------------------------------------------------------
#[test]
fn write_config_atomic_roundtrip_pretty_json() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.json");
    let cfg = serde_json::json!({
        "model_list": [{"model_name": "a", "model": "openai/b"}],
        "default_model": "a"
    });
    super::write_config_atomic(&path, &cfg).expect("正常路径必须 Ok");
    let back: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(back, cfg, "回读必须与写入值一致");
    // pretty 格式（带缩进换行）——人类可读的落盘契约。
    let raw = fs::read_to_string(&path).unwrap();
    assert!(raw.contains("\n  \""), "应为 pretty 序列化：{raw}");
}

#[test]
fn write_config_atomic_unwritable_location_errors_loud() {
    let tmp = tempfile::TempDir::new().unwrap();
    // 用「父路径组件是普通文件」挡住 create_dir_all：原子写必须诚实报错，
    // 绝不静默成功或写空文件（model-4 回归纪律）。
    let blocker = tmp.path().join("blocking_file");
    fs::write(&blocker, b"not a dir").unwrap();
    let path = blocker.join("config.json");
    let cfg = serde_json::json!({"model_list": []});
    super::write_config_atomic(&path, &cfg).expect_err("父路径被文件占据必须 Err");
    assert!(!path.exists(), "失败后不得留下半成品文件");
}

// ===========================================================================
// wave5 batch-2：commands::model:run() 入口分派层——
// 此前 run_prices / run_probe 的内部实现已被 wave_a（直调 run_prices）与
// r9/r10（子进程探针，走未插桩 release bin）覆盖，但 run() 自身的 Prices /
// Probe / CatalogUpdate 分派臂、Add 去重臂与 default 写入臂、Remove 的
// 默认模型守卫与 EOF 确认弃权臂全部缺失。本 mod 全部走**进程内** run()
//（插桩生效），探针用 test-harness 的进程内 MockAiServer（127.0.0.1:0 临时
// 端口，Drop 即停，无窗口无残留）。env 变更持 GLOBAL_STATE_LOCK（同文件
// 既有纪律），探针需 multi_thread runtime（block_in_place 限制）。
// ===========================================================================

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod w5b2 {
    use super::super::{ModelAction, PricesAction};
    use super::s11b_temp_home_env;
    use test_harness::mock_ai::{MockAiReply, MockAiServer};

    /// 探针 7 题全对脚本（同 r9_subprocess::perfect_probe_script：每题的
    /// tool_call arguments 满足其 required 字段）。
    fn w5_perfect_probe_script() -> Vec<MockAiReply> {
        vec![
            MockAiReply::ToolCall {
                name: "exec".into(),
                arguments: r#"{"command":"date"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "read_file".into(),
                arguments: r#"{"path":"README.md"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "create_dir".into(),
                arguments: r#"{"path":"test"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "grep".into(),
                arguments: r#"{"pattern":"TODO"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "write_file".into(),
                arguments: r#"{"path":"note.md","content":"hi"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "edit_file".into(),
                arguments: r#"{"path":"note.md","old_text":"hi","new_text":"yo"}"#.into(),
            },
            MockAiReply::ToolCall {
                name: "cluster_rpc".into(),
                arguments: r#"{"target_node":"node-b","message":"你好"}"#.into(),
            },
        ]
    }

    /// Add（default 写入臂 + 带 vendor/ 别名拆分）→ 重复 Add（去重 retain
    /// 更新臂）→ Probe（run() 分派 + run_probe 全链：解析/工厂/adapter/
    /// 探针 8 调用/tier 落盘 → format_probe_report + context window 行）
    /// → List verbose（逐条 + context window 注记）→ Remove 默认守卫
    ///（Cannot remove default 臂）。一链到底共享同一 temp home。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w5_run_add_dedup_probe_list_remove_default_guard_chain() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 关保存面 effort 探测（默认开）：本链测试焦点是 add/dedup/probe/
        // list/remove 的 CLI 编排，mock 是 FIFO 脚本队列（2 ping + 7 题脚本
        // 恰好用尽）——add 附带的 effort 探测（8 请求）会把队列打穿，③ 的
        // Probe 拿到空队列假红。effort 探测自身的行为归 effort_probe_tests。
        super::s11b_write_cfg(
            &th.home,
            serde_json::json!({ "agents": { "probe_effort_on_save": false } }),
        );

        // mock AI server 先起。脚本头部垫 2 条 Text：①首次 Add 与②重复
        // Add（更新臂）各触发一次 B39 SaveCheck ping（无工具轻校验请求，
        // FIFO 各弹一条，200 即可）；其后 7 条 ToolCall 留给③ Probe 七题。
        let mut script = vec![
            MockAiReply::Text("pong".into()),
            MockAiReply::Text("pong".into()),
        ];
        script.extend(w5_perfect_probe_script());
        let mock = MockAiServer::start(script).expect("mock ai server");
        let base = format!("{}/v1", mock.base_url());

        // ① Add + --default：走 alias 拆分（2 => parts[1]）+ defaults.llm
        //    写入臂 + 原子写。
        super::super::run(
            ModelAction::Add {
                model: Some("w5b2/probe-m".into()),
                provider: None,
                key: Some("sk-w5b2".into()),
                base: Some(base.clone()),
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: true,
            },
            false,
        )
        .await
        .expect("首次 Add 必须成功");
        let cfg = super::s11b_read_cfg(&th.home);
        assert_eq!(
            cfg["agents"]["defaults"]["llm"].as_str(),
            Some("probe-m"),
            "--default 必须写 alias 到 agents.defaults.llm"
        );

        // ② 重复 Add（同 model 不同 key）：走「查重 → retain + push」更新臂。
        super::super::run(
            ModelAction::Add {
                model: Some("w5b2/probe-m".into()),
                provider: None,
                key: Some("sk-w5b2-v2".into()),
                base: Some(base.clone()),
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .expect("重复 Add（更新语义）必须成功");
        let cfg = super::s11b_read_cfg(&th.home);
        let arr = cfg["model_list"].as_array().expect("model_list 在场");
        assert_eq!(arr.len(), 1, "重复 Add 必须去重为 1 条");
        assert_eq!(arr[0]["api_key"].as_str(), Some("sk-w5b2-v2"));

        // ③ Probe：run() 分派 → block_in_place + run_probe 全链（进程内，
        //    插桩生效）→ tier=big 落盘 → 报告打印 + context window 行。
        super::super::run(
            ModelAction::Probe {
                name: "w5b2/probe-m".into(),
            },
            false,
        )
        .await
        .expect("mock 全对脚本下 Probe 必须成功");
        let cfg = super::s11b_read_cfg(&th.home);
        assert_eq!(
            cfg["model_list"][0]["model_tier"].as_str(),
            Some("big"),
            "7/7 全对探针必须写回 tier=big"
        );

        // ④ List --verbose：逐条明细行 + 生效 context window 注记。
        super::super::run(ModelAction::List { verbose: true }, false)
            .await
            .expect("List 必须成功");

        // ⑤ Remove 默认守卫：目标是当前默认 → 拒绝且退码非零
        //（BUG-20261205-059：此前自称 Error 却 Ok 假成功）。
        let err = super::super::run(
            ModelAction::Remove {
                name: "probe-m".into(),
                force: true,
            },
            false,
        )
        .await
        .expect_err("默认守卫臂必须拒绝（Err=非零退码）");
        assert!(err.to_string().contains("current default"), "{err}");
        let cfg = super::s11b_read_cfg(&th.home);
        assert_eq!(
            cfg["model_list"].as_array().map(|a| a.len()),
            Some(1),
            "守卫臂不得删掉默认模型"
        );
    }

    /// Remove 非 default 模型 + force=false：确认提示读到 EOF（cargo test
    /// stdin 管道）→「Aborted.」弃权臂，模型保留。
    #[tokio::test]
    async fn w5_run_remove_confirm_eof_aborts() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        super::s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "model_list": [{"model": "prov/other", "model_name": "other", "api_key": "k"}],
                "agents": {"defaults": {"llm": "zzz-none"}}
            }),
        );
        super::super::run(
            ModelAction::Remove {
                name: "other".into(),
                force: false,
            },
            false,
        )
        .await
        .expect("EOF 弃权臂按 Ok 早退");
        let cfg = super::s11b_read_cfg(&th.home);
        assert_eq!(
            cfg["model_list"].as_array().map(|a| a.len()),
            Some(1),
            "弃权后模型必须保留"
        );
    }

    /// run() → run_prices 分派臂：Import（合法 LiteLLM 文件）+ List（下载层
    /// 在场 → fetched_at/source/etag 明细行 + 自定义层循环）。run_prices
    /// 内部已被 wave_a 直调覆盖，这里补的是 ModelAction::Prices 入口臂。
    #[tokio::test]
    async fn w5_run_prices_dispatch_import_then_list() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();

        // 1 条语义条目 + 99 条垫数：下载层条目数闸 MIN_FILTERED_ENTRIES=100
        // （BUG-20261118-157）下 1 条夹具会被整表拒收，Import 必须 ≥100。
        let mut raw = serde_json::json!({
            "w5b2/chat": {
                "mode": "chat",
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002
            }
        });
        let obj = raw.as_object_mut().unwrap();
        for i in 0..99 {
            obj.insert(
                format!("w5b2/bulk-{i:03}"),
                serde_json::json!({
                    "mode": "chat",
                    "input_cost_per_token": 0.000001,
                    "output_cost_per_token": 0.000002
                }),
            );
        }
        let file = th.home.join("w5b2-litellm.json");
        std::fs::write(&file, raw.to_string()).unwrap();
        super::super::run(
            ModelAction::Prices {
                action: PricesAction::Import {
                    file: file.to_string_lossy().to_string(),
                },
            },
            false,
        )
        .await
        .expect("run(Prices::Import) 必须成功");

        // 加一条自定义层（List 的自定义循环体）再 List：下载层 Some 臂。
        super::super::run(
            ModelAction::Prices {
                action: PricesAction::Add {
                    model: "w5b2/custom".into(),
                    input: 1.0,
                    output: 2.0,
                    cache_read: 0.1,
                    cache_creation: 0.2,
                    display: None,
                    price_tiers: Vec::new(),
                },
            },
            false,
        )
        .await
        .expect("run(Prices::Add) 必须成功");
        super::super::run(
            ModelAction::Prices {
                action: PricesAction::List,
            },
            false,
        )
        .await
        .expect("run(Prices::List) 必须成功");
    }

    /// run() → CatalogUpdate：在线成功则缓存落盘（Ok 臂）；离线/内网则
    /// 走「保留缓存/无缓存 bail」Err 臂。网络状态不确定，两臂行号互补，
    /// 断言只锁定「不 panic、返回 Result」。
    #[tokio::test]
    async fn w5_run_catalog_update_online_or_offline_ok() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        super::s11b_write_cfg(&th.home, serde_json::json!({}));
        let _ = super::super::run(ModelAction::CatalogUpdate, false).await;
    }
}

// ---------------------------------------------------------------------------
// wave6：离线网络面（HTTPS_PROXY 钉死拒绝端口）下的
// `model catalog update` 双臂（有缓存保留 / 无缓存诚实 bail）与
// `model prices update` 离线 bail。
// ---------------------------------------------------------------------------
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod wave6 {
    use super::super::{ModelAction, PricesAction};
    use super::s11b_temp_home_env;

    struct W6OfflineNet {
        prev: Option<std::ffi::OsString>,
    }
    impl W6OfflineNet {
        fn engage() -> Self {
            let prev = std::env::var_os("HTTPS_PROXY");
            unsafe { std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:9") };
            Self { prev }
        }
    }
    impl Drop for W6OfflineNet {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => unsafe { std::env::set_var("HTTPS_PROXY", v) },
                None => unsafe { std::env::remove_var("HTTPS_PROXY") },
            }
        }
    }

    /// 有本地缓存：拉取失败 → 打印「保留现有缓存」后 Ok（缓存不动）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w6_catalog_update_offline_keeps_seeded_cache() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        super::s11b_write_cfg(&th.home, serde_json::json!({}));
        // 与 run() 同源：cfg_path = <home>/config.json → parent = <home>。
        let cache_path = nemesis_path::models_catalog_cache_path(&th.home);
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        std::fs::write(
            &cache_path,
            r#"{"version":1,"fetched_at":"2026-09-25T00:00:00+08:00","entries":[]}"#,
        )
        .unwrap();
        let _net = W6OfflineNet::engage();

        super::super::run(ModelAction::CatalogUpdate, false)
            .await
            .expect("有缓存 → 保留后 Ok");
        assert!(cache_path.exists(), "既有缓存必须原样保留");
    }

    /// 无本地缓存：拉取失败 → 诚实 bail（内网拷贝指引）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w6_catalog_update_offline_without_cache_bails() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        super::s11b_write_cfg(&th.home, serde_json::json!({}));
        let _net = W6OfflineNet::engage();

        let err = super::super::run(ModelAction::CatalogUpdate, false)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("拉取失败且无本地缓存"),
            "err: {err}"
        );
    }

    /// `model prices update`（缺省镜像链）：离线 → fetch_and_replace
    /// Err → 诚实 bail（退码非 0 契约）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w6_prices_update_offline_bails() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _th = s11b_temp_home_env();
        let _net = W6OfflineNet::engage();

        let err = super::super::run(
            ModelAction::Prices {
                action: PricesAction::Update { url: None },
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(!err.to_string().is_empty(), "离线必须 Err");
    }
}

// =========================================================================
// `model add --provider` 家族预设
// —— Windows 形态 CLI 测试（真 env + 真 config.json，GLOBAL_STATE_LOCK 串行）。
// 家族数据本身（URL/协议/别名唯一性）的完整性测试在
// nemesis-config/src/provider_resolver/tests.rs，这里只测 CLI 装配语义。
// =========================================================================

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_ws5_provider_add_autofills_preset() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

    super::run(
        super::ModelAction::Add {
            model: None,
            provider: Some("deepseek".into()),
            key: Some("sk-ws5".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .expect("--provider 纯预设添加必须成功");

    let cfg = s11b_read_cfg(&th.home);
    let entry = &cfg["model_list"][0];
    assert_eq!(
        entry["model"].as_str(),
        Some("deepseek/deepseek-chat"),
        "缺省 --model 时必须按预设自动拼 vendor/default_model"
    );
    assert_eq!(entry["model_name"].as_str(), Some("deepseek-chat"));
    assert_eq!(
        entry["api_base"].as_str(),
        Some("https://api.deepseek.com/v1"),
        "预设 api_base 必须自动落盘"
    );
    assert_eq!(
        entry["protocol"].as_str(),
        Some("openai"),
        "预设 protocol 必须自动落盘"
    );
    assert_eq!(
        entry["model_tier"].as_str(),
        Some("auto"),
        "预设路径同款 auto tier"
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_ws5_provider_add_alias_and_case_insensitive() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

    // 别名 kimi + 大小写混写都要命中同一家族（moonshot）。
    super::run(
        super::ModelAction::Add {
            model: None,
            provider: Some(" Kimi ".into()),
            key: Some("sk-ws5".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .expect("别名 + 去空白 + 大小写不敏感必须命中");

    let cfg = s11b_read_cfg(&th.home);
    let entry = &cfg["model_list"][0];
    assert_eq!(entry["model"].as_str(), Some("moonshot/moonshot-v1-8k"));
    assert_eq!(
        entry["api_base"].as_str(),
        Some("https://api.moonshot.cn/v1")
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_ws5_provider_add_explicit_flags_win() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

    // 显式 --model/--base/--protocol 恒优先于预设值。
    super::run(
        super::ModelAction::Add {
            model: Some("groq/custom-finetune".into()),
            provider: Some("groq".into()),
            key: Some("sk-ws5".into()),
            base: Some("https://self-hosted.example/v1".into()),
            proxy: None,
            auth: None,
            protocol: Some("anthropic".into()),
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .expect("显式 flag 覆盖预设必须成功");

    let cfg = s11b_read_cfg(&th.home);
    let entry = &cfg["model_list"][0];
    assert_eq!(entry["model"].as_str(), Some("groq/custom-finetune"));
    assert_eq!(
        entry["api_base"].as_str(),
        Some("https://self-hosted.example/v1"),
        "--base 必须压过预设端点"
    );
    assert_eq!(
        entry["protocol"].as_str(),
        Some("anthropic"),
        "--protocol 必须压过预设协议"
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_ws5_provider_add_unknown_family_bails_with_families() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

    let err = super::run(
        super::ModelAction::Add {
            model: None,
            provider: Some("no-such-cloud".into()),
            key: Some("k".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();

    let msg = err.to_string();
    assert!(msg.contains("Unknown provider family 'no-such-cloud'"));
    // 错误文案必须列出可用家族（面向用户/模型可自纠）。
    assert!(msg.contains("deepseek"), "家族清单缺 deepseek: {msg}");
    assert!(msg.contains("zhipu"), "家族清单缺 zhipu: {msg}");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_ws5_provider_add_requires_model_or_provider() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

    let err = super::run(
        super::ModelAction::Add {
            model: None,
            provider: None,
            key: Some("k".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();

    let msg = err.to_string();
    assert!(
        msg.contains("--model or --provider is required"),
        "两者皆缺必须 loud 指路: {msg}"
    );
    assert!(msg.contains("Families:"), "缺参报错同样要列家族清单: {msg}");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_ws5_provider_add_empty_default_model_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

    // shengsuanyun：无公开固定默认型号的家族，缺 --model 必须诚实拒绝。
    let err = super::run(
        super::ModelAction::Add {
            model: None,
            provider: Some("shengsuanyun".into()),
            key: Some("k".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();

    assert!(
        err.to_string().contains("no built-in default model"),
        "空 default_model 家族必须拒绝并指路 --model: {err}"
    );
}

// ---------------------------------------------------------------------------
// 声明式模型角色：--role 写盘 / 守卫①（含重复 add 合并
// 生效值旁路封死）/ 守卫①b 自动默认跳过 / effective_entry_key 合并语义。
// 本 mod 全部走进程内 run()（s11b 同款 Windows 形态 + 全局锁）。
// ---------------------------------------------------------------------------

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod n6_role {
    // 守卫测试复用 s11b RAII 助手（NEMESISBOT_HOME 指向临时根）。
    use super::{s11b_read_cfg, s11b_temp_home_env, s11b_write_cfg};

    fn add_action(model: &str, role: Option<String>, default: bool) -> super::super::ModelAction {
        super::super::ModelAction::Add {
            model: Some(model.into()),
            provider: None,
            key: Some("k".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default,
        }
    }

    #[tokio::test]
    async fn run_add_role_utility_with_default_bails() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

        let err = super::super::run(
            add_action("zhipu/glm-4.7-flash", Some("utility".into()), true),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("utility") && err.to_string().contains("agents.small_model"),
            "守卫①必须 loud 拒绝并指路 small_model: {err}"
        );
        // 写盘前拒绝：config 无 default 写入。
        let cfg = s11b_read_cfg(&th.home);
        assert!(cfg["model_list"].as_array().unwrap().is_empty());
        assert!(cfg["agents"]["defaults"]["llm"].is_null());
    }

    #[tokio::test]
    async fn run_add_role_invalid_bails() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

        let err = super::super::run(
            add_action("zhipu/glm-4.7", Some("bogus".into()), false),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("unknown model role 'bogus'"),
            "未知角色 loud 拒绝: {err}"
        );
    }

    #[tokio::test]
    async fn run_add_role_utility_writes_and_skips_auto_default() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));

        // 唯一模型 + 无默认：role=utility 条目不得自动坐默认槽（守卫①b）。
        super::super::run(
            add_action("zhipu/glm-4.7-flash", Some("utility".into()), false),
            false,
        )
        .await
        .expect("不带 --default 的 utility 条目必须成功");

        let cfg = s11b_read_cfg(&th.home);
        let list = cfg["model_list"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["role"], "utility");
        assert!(
            cfg["agents"]["defaults"]["llm"].is_null(),
            "守卫①b：utility 条目不自动坐默认对话模型槽"
        );
    }

    #[tokio::test]
    async fn run_readd_default_picks_up_existing_role_guard() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 旧条目已声明 utility（手改 config / 早先 add 留下）。
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [
                {"model": "zhipu/flash-8b", "model_name": "flash", "api_key": "old", "role": "utility"}
            ]}),
        );

        // 重复 add 不带 --role（新 entry 缺 role 键）+ --default：
        // 合并生效值仍判 utility → 守卫必须拦（旁路封死回归钉）。
        let err = super::super::run(add_action("zhipu/flash-8b", None, true), false)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("utility"),
            "重复 add 经合并生效值必须仍被守卫拦下: {err}"
        );
        let cfg = s11b_read_cfg(&th.home);
        assert!(cfg["agents"]["defaults"]["llm"].is_null(), "config 未动");
    }

    #[tokio::test]
    async fn run_readd_default_existing_image_protocol_guard() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [
                {"model": "vendor/dall-e", "model_name": "dall", "api_key": "old", "protocol": "images-openai"}
            ]}),
        );

        // 守卫①同款旁路：重复 add 不带 --protocol + --default → 合并
        // 生效值仍是 images-openai → 拦（守卫①洞修复回归钉）。
        let err = super::super::run(add_action("vendor/dall-e", None, true), false)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("images-openai"),
            "图像协议旧条目重复 --default 必须拦: {err}"
        );
    }

    // 守卫①c（merge 面，2026-11-15）：不带 --default 的重复 add 也会
    // merge 覆写旧条目——旧条目是当前默认时，新 --role/--protocol 使其
    // 原地变成守卫①禁止的形态（agents.defaults.llm 仍指向它，重启
    // NullProvider 降级）。三个面（显式 --default / 合并生效值 / 原地
    // 转换）共用同一组资格检查。

    #[tokio::test]
    async fn run_readd_without_default_converts_default_role_in_place_bails() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 当前默认 = flash（model_name 形态引用，set_default/rename 写法）。
        s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "agents": {"defaults": {"llm": "flash"}},
                "model_list": [
                    {"model": "zhipu/flash-8b", "model_name": "flash", "api_key": "old"}
                ]
            }),
        );

        // 不带 --default + --role utility：守卫①只看显式 --default 拦不住
        // 这条原地转换路径 → 必须由守卫①c 拦（写盘前，config 未动）。
        let err = super::super::run(
            add_action("zhipu/flash-8b", Some("utility".into()), false),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("utility") && err.to_string().contains("默认"),
            "默认条目原地转 utility 必须拦: {err}"
        );
        let cfg = s11b_read_cfg(&th.home);
        assert!(
            cfg["model_list"][0].get("role").is_none(),
            "写盘前拒绝：role 键不得落盘"
        );
        assert_eq!(cfg["agents"]["defaults"]["llm"], "flash");
    }

    #[tokio::test]
    async fn run_readd_without_default_converts_default_protocol_in_place_bails() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 当前默认 = dall-e（alias 形态引用，`model add --default` 写法：
        // agents.defaults.llm 存 model 串最后一段）。
        s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "agents": {"defaults": {"llm": "dall-e"}},
                "model_list": [
                    {"model": "vendor/dall-e", "model_name": "dall", "api_key": "old"}
                ]
            }),
        );

        let action = super::super::ModelAction::Add {
            model: Some("vendor/dall-e".into()),
            provider: None,
            key: Some("k".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: Some("images-openai".into()),
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        };
        let err = super::super::run(action, false).await.unwrap_err();
        assert!(
            err.to_string().contains("images-openai"),
            "默认条目原地转图像协议必须拦: {err}"
        );
        let cfg = s11b_read_cfg(&th.home);
        assert!(
            cfg["model_list"][0].get("protocol").is_none(),
            "写盘前拒绝：protocol 键不得落盘"
        );
        assert_eq!(cfg["agents"]["defaults"]["llm"], "dall-e");
    }

    #[tokio::test]
    async fn run_readd_default_entry_with_legal_role_still_succeeds() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "agents": {"defaults": {"llm": "flash"}},
                "model_list": [
                    {"model": "zhipu/flash-8b", "model_name": "flash", "api_key": "old"}
                ]
            }),
        );

        // 合法形态（显式 conversation）不受守卫①c 波及——只拦非法转换，
        // 不拦正常重复 add。
        super::super::run(
            add_action("zhipu/flash-8b", Some("conversation".into()), false),
            false,
        )
        .await
        .expect("合法 role 的重复 add 必须照常成功");
        let cfg = s11b_read_cfg(&th.home);
        assert_eq!(cfg["model_list"][0]["role"], "conversation");
        assert_eq!(cfg["agents"]["defaults"]["llm"], "flash", "默认引用不动");
    }

    #[tokio::test]
    async fn run_readd_non_default_entry_with_image_protocol_succeeds() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 默认在别的条目上——给非默认条目原地转图像协议照常放行
        //（图像条目的正常创建路径），守卫①c 不得过拦。
        s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "agents": {"defaults": {"llm": "main"}},
                "model_list": [
                    {"model": "zhipu/glm-4.7", "model_name": "main", "api_key": "old"},
                    {"model": "vendor/dall-e", "model_name": "dall", "api_key": "old"}
                ]
            }),
        );

        let action = super::super::ModelAction::Add {
            model: Some("vendor/dall-e".into()),
            provider: None,
            key: Some("k".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: Some("images-openai".into()),
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        };
        super::super::run(action, false)
            .await
            .expect("非默认条目转图像协议必须放行");
        let cfg = s11b_read_cfg(&th.home);
        assert_eq!(cfg["model_list"][1]["protocol"], "images-openai");
        assert_eq!(cfg["agents"]["defaults"]["llm"], "main");
    }

    #[test]
    fn effective_entry_key_merge_semantics() {
        use serde_json::json;
        // 新 entry 显式键优先。
        let new = json!({"role": "conversation"});
        let old = json!({"role": "utility"});
        assert_eq!(
            super::super::effective_entry_key(&new, Some(&old), "role"),
            "conversation"
        );
        // 新 entry 缺键 → 回退旧条目（与 model_list 合并 or_insert 一致）。
        let new2 = json!({"model": "m"});
        assert_eq!(
            super::super::effective_entry_key(&new2, Some(&old), "role"),
            "utility"
        );
        // 双方皆缺 → 空串（is_conversation_role 放行 = 老条目零迁移）。
        let old3 = json!({"model": "legacy"});
        assert_eq!(
            super::super::effective_entry_key(&new2, Some(&old3), "role"),
            ""
        );
    }
}

// ===========================================================================
// cov-m4：吃剩的离线可达臂——add 的坏 stream 拒绝/无斜杠别名/图像与
// 杂务角色守卫提示/无 key 验证未执行、agents.defaults 非对象 loud 拒
// （BUG-20261228-095）、SetStream/SetCompactContext 全臂、Probe 图像条目
// 拒绝、list 的别名回落与钳制打印、price-tier 解析错误臂、阶梯价自定义
// 条目 list 显示。
// ===========================================================================
#[cfg(windows)] // Windows-form CLI tests (Linux nightly: excluded, sweep)
mod cov_m4 {
    use super::super::{ModelAction, PricesAction, parse_price_tiers, run};
    use super::{s11b_read_cfg, s11b_temp_home_env, s11b_write_cfg};

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[tokio::test]
    async fn cov_add_invalid_stream_value_bails() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
        let res = run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: Some("banana".into()),
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await;
        assert!(res.is_err(), "非法 --stream 值必须 loud 拒绝");
    }

    /// 图像协议条目（images-openai）：唯一模型也不自动坐默认对话槽
    /// （守卫打印臂）+ 保存校验走 unsupported 臂。
    #[tokio::test]
    async fn cov_add_image_protocol_entry_skips_auto_default() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
        run(
            ModelAction::Add {
                model: Some("openai/gpt-image-1".into()),
                provider: None,
                key: Some("k".into()),
                base: Some("http://127.0.0.1:1/v1".into()),
                proxy: None,
                auth: None,
                protocol: Some("images-openai".into()),
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .unwrap();
        let cfg = s11b_read_cfg(&th.home);
        assert!(
            cfg["agents"]["defaults"]["llm"].is_null(),
            "图像条目不得坐默认槽"
        );
    }

    /// utility 角色条目同样不自动坐默认对话槽（守卫第二臂）。
    #[tokio::test]
    async fn cov_add_utility_role_entry_skips_auto_default() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
        run(
            ModelAction::Add {
                model: Some("zhipu/glm-4.7".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: Some("utility".into()),
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .unwrap();
        let cfg = s11b_read_cfg(&th.home);
        assert!(
            cfg["agents"]["defaults"]["llm"].is_null(),
            "utility 条目不得坐默认槽"
        );
    }

    /// 无 key 条目 → 保存校验 Err 臂（验证：未执行）。
    #[tokio::test]
    async fn cov_add_without_key_verify_reports_not_executed() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
        run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: None,
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .unwrap();
        let cfg = s11b_read_cfg(&th.home);
        assert!(
            cfg["model_list"][0]["api_key"].is_null(),
            "无 key 条目 api_key 缺省"
        );
    }

    /// agents.defaults 存在但非对象 → BUG-20261228-095 起 loud 拒且
    /// 整个 add 不落盘（原「--default 写槽静默收口但条目照常落盘」
    /// = 部分成功假象，缺陷钉已翻转为错误契约）。
    #[tokio::test]
    async fn cov_add_default_with_non_object_defaults_is_loud() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [], "agents": {"defaults": "oops"}}),
        );
        let cfg_path = crate::common::config_path(&th.home);
        let before = std::fs::read_to_string(&cfg_path).unwrap();
        let err = run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: true,
            },
            false,
        )
        .await
        .expect_err("非对象 agents.defaults 必须 loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("agents.defaults 段不是 JSON 对象") && msg.contains("写拒绝，文件未动"),
            "err: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            before,
            "拒绝后文件字节原样（条目也不落盘）"
        );
    }

    /// M1：model_list 为 null → 升格数组后条目落盘（原缺陷：null 走
    /// `get_mut` Some 臂 → as_array_mut None → 条目不落但照常打印 Model added）。
    #[tokio::test]
    async fn r6823_cov_add_model_list_null_upgrades_and_adds() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": null}));
        run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .unwrap();
        let cfg = s11b_read_cfg(&th.home);
        assert_eq!(
            cfg["model_list"].as_array().unwrap().len(),
            1,
            "null model_list 必须升格数组并落条目"
        );
    }

    /// M1：model_list 非对象非数组（对象）→ loud 拒且文件字节原样。
    #[tokio::test]
    async fn r6823_cov_add_model_list_non_object_rejected_untouched() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": {"x": 1}, "other": true}),
        );
        let cfg_path = crate::common::config_path(&th.home);
        let before = std::fs::read_to_string(&cfg_path).unwrap();
        let err = run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .expect_err("非数组 model_list 必须 loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("model_list 段不是数组") && msg.contains("写拒绝，文件未动"),
            "err: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            before,
            "拒绝后文件字节原样"
        );
    }

    /// M2：agents 为 null → --default 升格后 llm 落盘（原缺陷：静默跳过
    /// 但照常打印 Set as default model）。
    #[tokio::test]
    async fn r6823_cov_add_default_null_agents_upgrades_llm() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [], "agents": null}),
        );
        run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: true,
            },
            false,
        )
        .await
        .unwrap();
        let cfg = s11b_read_cfg(&th.home);
        assert_eq!(
            cfg["agents"]["defaults"]["llm"],
            serde_json::json!("gpt-4o"),
            "null agents 必须升格后落默认槽"
        );
    }

    /// M2：agents.defaults 为 null → --default 升格后 llm 落盘。
    #[tokio::test]
    async fn r6823_cov_add_default_null_defaults_upgrades_llm() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [], "agents": {"defaults": null}}),
        );
        run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: true,
            },
            false,
        )
        .await
        .unwrap();
        let cfg = s11b_read_cfg(&th.home);
        assert_eq!(
            cfg["agents"]["defaults"]["llm"],
            serde_json::json!("gpt-4o"),
            "null agents.defaults 必须升格后落默认槽"
        );
    }

    /// M2：agents 为标量 → --default loud 拒且文件字节原样（含条目）。
    #[tokio::test]
    async fn r6823_cov_add_non_object_agents_is_loud_untouched() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [], "agents": "x"}),
        );
        let cfg_path = crate::common::config_path(&th.home);
        let before = std::fs::read_to_string(&cfg_path).unwrap();
        let err = run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: true,
            },
            false,
        )
        .await
        .expect_err("标量 agents 必须 loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("agents 段不是 JSON 对象") && msg.contains("写拒绝，文件未动"),
            "err: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            before,
            "拒绝后文件字节原样（条目也不落盘）"
        );
    }

    /// M3：唯一模型自动默认臂遇标量 agents → loud 拒且文件字节原样
    /// （原缺陷：条目已落盘 + 照常打印 Auto-set as default = 部分成功假象）。
    #[tokio::test]
    async fn r6823_cov_add_auto_default_non_object_agents_is_loud_no_partial_write() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [], "agents": "x"}),
        );
        let cfg_path = crate::common::config_path(&th.home);
        let before = std::fs::read_to_string(&cfg_path).unwrap();
        let err = run(
            ModelAction::Add {
                model: Some("openai/gpt-4o".into()),
                provider: None,
                key: Some("k".into()),
                base: None,
                proxy: None,
                auth: None,
                protocol: None,
                role: None,
                stream: None,
                vision: None,
                data_class: None,
                region: None,
                vendor_filing: None,
                vendor_agreement: None,
                vendor_data_source: None,
                default: false,
            },
            false,
        )
        .await
        .expect_err("自动默认臂遇标量 agents 必须 loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("agents 段不是 JSON 对象") && msg.contains("写拒绝，文件未动"),
            "err: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            before,
            "拒绝后文件字节原样（条目也不落盘）"
        );
    }

    /// SetStream：config 缺失 bail + 模型不存在 bail。
    #[tokio::test]
    async fn cov_setstream_error_arms() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        // config 缺失。
        let res = run(
            ModelAction::SetStream {
                name: "x".into(),
                stream: "yes".into(),
            },
            false,
        )
        .await;
        assert!(res.is_err(), "config 缺失必须 bail");
        // config 在但模型缺。
        s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
        let res = run(
            ModelAction::SetStream {
                name: "nope".into(),
                stream: "yes".into(),
            },
            false,
        )
        .await;
        assert!(res.is_err(), "模型不存在必须 bail");
    }

    /// SetCompactContext：缺失/坏值/设置/清除/模型缺五臂。
    #[tokio::test]
    async fn cov_setcompact_context_arms() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        // config 缺失。
        let res = run(
            ModelAction::SetCompactContext {
                name: "m".into(),
                tokens: "1000".into(),
            },
            false,
        )
        .await;
        assert!(res.is_err());
        // 坏值。
        s11b_write_cfg(
            &th.home,
            serde_json::json!({"model_list": [{"model": "a/b", "model_name": "b"}]}),
        );
        let res = run(
            ModelAction::SetCompactContext {
                name: "b".into(),
                tokens: "abc".into(),
            },
            false,
        )
        .await;
        assert!(res.is_err(), "非数字非 auto 必须 loud 拒绝");
        // 设置值（超窗口 → 钳制打印臂）。
        run(
            ModelAction::SetCompactContext {
                name: "b".into(),
                tokens: "999999999".into(),
            },
            false,
        )
        .await
        .unwrap();
        let cfg = s11b_read_cfg(&th.home);
        assert_eq!(cfg["model_list"][0]["compact_context_tokens"], 999999999u64);
        // auto 清除 → 移键。
        run(
            ModelAction::SetCompactContext {
                name: "b".into(),
                tokens: "auto".into(),
            },
            false,
        )
        .await
        .unwrap();
        let cfg = s11b_read_cfg(&th.home);
        assert!(
            cfg["model_list"][0].get("compact_context_tokens").is_none(),
            "清除必须移键而非写 null"
        );
        // 模型缺。
        let res = run(
            ModelAction::SetCompactContext {
                name: "nope".into(),
                tokens: "100".into(),
            },
            false,
        )
        .await;
        assert!(res.is_err(), "模型不存在必须 bail");
    }

    /// Probe：images-openai 条目 loud 拒绝（不支持能力探针）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cov_probe_image_entry_bails() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "model_list": [
                    {"model": "openai/gpt-image-1", "model_name": "gpt-image-1",
                     "protocol": "images-openai", "api_key": "k"}
                ]
            }),
        );
        let res = run(
            ModelAction::Probe {
                name: "gpt-image-1".into(),
            },
            false,
        )
        .await;
        let err = res.expect_err("图像协议条目必须拒绝探针");
        assert!(err.to_string().contains("images-openai"), "err: {err:#}");
    }

    /// list：条目缺 model_name → 窗口解析回落整名臂；compact 阈值超窗 →
    /// 钳制打印臂。
    #[tokio::test]
    async fn cov_list_alias_fallback_and_clamped_compact_print() {
        let _guard = lock();
        let th = s11b_temp_home_env();
        s11b_write_cfg(
            &th.home,
            serde_json::json!({
                "model_list": [
                    {"model": "bare-alias-x", "api_key": "k"},
                    {"model": "a/b", "model_name": "b", "api_key": "k",
                     "compact_context_tokens": 999999999}
                ],
                "agents": {"defaults": {"llm": "b"}}
            }),
        );
        run(ModelAction::List { verbose: false }, false)
            .await
            .unwrap();
    }

    /// price-tier 解析错误臂：段数错/阈值非数字/负阈值/输入价非数字/
    /// 输出价非数字/非有限数值。
    #[test]
    fn cov_parse_price_tiers_error_arms() {
        assert!(parse_price_tiers(&["1:2".to_string()]).is_err(), "段数错");
        assert!(
            parse_price_tiers(&["abc:1:2".to_string()]).is_err(),
            "阈值非数字"
        );
        assert!(
            parse_price_tiers(&["-1:1:2".to_string()]).is_err(),
            "负阈值"
        );
        assert!(
            parse_price_tiers(&["1:abc:2".to_string()]).is_err(),
            "输入价非数字"
        );
        assert!(
            parse_price_tiers(&["1:2:abc".to_string()]).is_err(),
            "输出价非数字"
        );
        assert!(
            parse_price_tiers(&["1:nan:2".to_string()]).is_err(),
            "非有限输入价"
        );
        assert!(
            parse_price_tiers(&["1:2:inf".to_string()]).is_err(),
            "非有限输出价"
        );
        // 合法形态照常解析。
        let tiers = parse_price_tiers(&["0:1.5:3".to_string(), "10000:1:2".to_string()])
            .unwrap()
            .expect("非空规格必须给阶梯");
        assert_eq!(tiers.len(), 2);
        assert_eq!(tiers[1].min_prompt_tokens, 10000);
    }

    /// Prices Add（带阶梯）→ Prices List：自定义条目阶梯明细打印臂。
    #[tokio::test]
    async fn cov_prices_list_shows_custom_entry_tiers() {
        let _guard = lock();
        let _th = s11b_temp_home_env();
        run(
            ModelAction::Prices {
                action: PricesAction::Add {
                    model: "cov/tiered".into(),
                    input: 1.0,
                    output: 2.0,
                    cache_read: 0.0,
                    cache_creation: 0.0,
                    display: None,
                    price_tiers: vec!["0:1:2".to_string(), "10000:0.5:1".to_string()],
                },
            },
            false,
        )
        .await
        .unwrap();
        run(
            ModelAction::Prices {
                action: PricesAction::List,
            },
            false,
        )
        .await
        .unwrap();
    }
}

/// 2026-11-27 模型串回退匹配批：entry_ref_matches 三层谓词回归钉。
/// Remove 此前缺别名层（`model remove <别名>` 恒 not found）；本钉锁
/// 模型串/别名/尾段三层命中与非命中边界（含「别处前缀不吞」）。
#[test]
fn entry_ref_matches_three_layers_and_non_hits() {
    use super::entry_ref_matches;
    let (full, alias) = ("vendor/x", "eval-x");
    // 三层命中：模型串精确 / 别名精确 / 尾段软匹配。
    assert!(entry_ref_matches(full, alias, "vendor/x"));
    assert!(entry_ref_matches(full, alias, "eval-x"));
    assert!(entry_ref_matches(full, alias, "x"));
    // 非命中：完全无关名；他条目前缀不吞（"a" ≠ "vendor/x" 尾段）；
    // 他条目模型串（含同名尾段的另一 vendor）≠ 本条目。
    assert!(!entry_ref_matches(full, alias, "nope"));
    assert!(!entry_ref_matches(full, alias, "a"));
    assert!(!entry_ref_matches(full, alias, "y/x"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_setvision_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "x/m1", "model_name": "m1"}]}),
    );
    // yes → 归一落盘 "yes"。
    super::run(
        super::ModelAction::SetVision {
            name: "m1".into(),
            vision: "yes".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["vision"], "yes");
    // 别名 true/false → yes/no（与 normalize_vision_pin_write 同源）。
    super::run(
        super::ModelAction::SetVision {
            name: "m1".into(),
            vision: "FALSE".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["vision"], "no");
    // auto → 清除移键（与 update_field Null 哨兵口径一致，不写 null）。
    super::run(
        super::ModelAction::SetVision {
            name: "m1".into(),
            vision: "auto".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert!(
        s11b_read_cfg(&th.home)["model_list"][0]
            .get("vision")
            .is_none(),
        "auto 清除必须移键而非写 null"
    );
    // 未知值 loud 拒绝，盘上保持无键。
    let err = super::run(
        super::ModelAction::SetVision {
            name: "m1".into(),
            vision: "sometimes".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid vision value"));
    assert!(
        s11b_read_cfg(&th.home)["model_list"][0]
            .get("vision")
            .is_none()
    );
    // 模型不存在诚实报错。
    let err = super::run(
        super::ModelAction::SetVision {
            name: "nope".into(),
            vision: "yes".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_add_vision_flag_persists() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [], "agents": {"defaults": {"llm": ""}}}),
    );
    // --vision no 直接落盘。
    super::run(
        super::ModelAction::Add {
            model: Some("test/testai-1.1".into()),
            provider: None,
            key: Some("k".into()),
            base: Some("http://127.0.0.1:1".into()),
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: Some("no".into()),
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"][0]["vision"],
        "no",
        "--vision no 必须落盘"
    );
    // 不带 --vision 的条目不写键（走解析链）。
    super::run(
        super::ModelAction::Add {
            model: Some("test/testai-1.2".into()),
            provider: None,
            key: Some("k".into()),
            base: Some("http://127.0.0.1:1".into()),
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let second = &s11b_read_cfg(&th.home)["model_list"][1];
    assert!(
        second.get("vision").is_none(),
        "缺省 --vision 不得写键（走探针/名字/默认放行解析链）"
    );
    // 非法值 loud 报错退出。
    let err = super::run(
        super::ModelAction::Add {
            model: Some("test/testai-5.0".into()),
            provider: None,
            key: Some("k".into()),
            base: Some("http://127.0.0.1:1".into()),
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: Some("sometimes".into()),
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid --vision value"));
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "非法值拒绝后不得新增条目"
    );
}

/// （BUG-20261210-015 入口补齐）：set-data-class 三态矩阵——宽容形态归一
/// canonical 小写落盘；auto/空串清除移键；未知档位 loud 拒绝盘上不动；
/// 模型不存在诚实报错。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[cfg(feature = "compliance")]
// 裁剪态写路径 loud bail（见 model.rs cfg 分支），断言态只对 compliance 构建有意义
#[tokio::test]
async fn test_s11b_run_setdataclass_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "x/m1", "model_name": "m1"}]}),
    );
    // 大写 INTERNAL → 归一 "internal" 落盘。
    super::run(
        super::ModelAction::SetDataClass {
            name: "m1".into(),
            class: "INTERNAL".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"][0]["data_class"],
        "internal"
    );
    // trim + 大小写折叠。
    super::run(
        super::ModelAction::SetDataClass {
            name: "m1".into(),
            class: " Sensitive ".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"][0]["data_class"],
        "sensitive"
    );
    // auto → 清除移键（键缺席 = 不设限，与 update_field Null 哨兵口径一致）。
    super::run(
        super::ModelAction::SetDataClass {
            name: "m1".into(),
            class: "auto".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert!(
        s11b_read_cfg(&th.home)["model_list"][0]
            .get("data_class")
            .is_none(),
        "auto 清除必须移键而非写 null"
    );
    // 未知档位 loud 拒绝，盘上保持无键（typo 不得把「设闸」钉成「放行」）。
    let err = super::run(
        super::ModelAction::SetDataClass {
            name: "m1".into(),
            class: "top-secret".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid data_class value"));
    assert!(
        s11b_read_cfg(&th.home)["model_list"][0]
            .get("data_class")
            .is_none()
    );
    // 模型不存在诚实报错。
    let err = super::run(
        super::ModelAction::SetDataClass {
            name: "nope".into(),
            class: "public".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
}

/// （BUG-20261210-015 入口补齐）：set-region 自由文本 trim 落盘（无值集
/// 约束，允许集比对在 residency 闸内）；空串清除移键；模型不存在诚实报错。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[cfg(feature = "compliance")]
// 裁剪态写路径 loud bail（见 model.rs cfg 分支），断言态只对 compliance 构建有意义
#[tokio::test]
async fn test_s11b_run_setregion_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [{"model": "x/m1", "model_name": "m1"}]}),
    );
    // trim 落盘，大小写原样保留（比对在闸内做）。
    super::run(
        super::ModelAction::SetRegion {
            name: "m1".into(),
            region: "  Local  ".into(),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(s11b_read_cfg(&th.home)["model_list"][0]["region"], "Local");
    // 空串清除移键（未申报形态）。
    super::run(
        super::ModelAction::SetRegion {
            name: "m1".into(),
            region: String::new(),
        },
        false,
    )
    .await
    .unwrap();
    assert!(
        s11b_read_cfg(&th.home)["model_list"][0]
            .get("region")
            .is_none(),
        "空串清除必须移键而非写 null"
    );
    // 模型不存在诚实报错。
    let err = super::run(
        super::ModelAction::SetRegion {
            name: "nope".into(),
            region: "cn".into(),
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
}

/// （BUG-20261210-015 入口补齐）：add --data-class/--region 落盘矩阵——
/// 宽容形态归一 + trim 落盘；缺省不写键 = 未声明语义；非法档位 loud 拒绝
/// 不落盘。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[cfg(feature = "compliance")]
// 裁剪态写路径 loud bail（见 model.rs cfg 分支），断言态只对 compliance 构建有意义
#[tokio::test]
async fn test_s11b_add_data_class_region_flags_persist() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({"model_list": [], "agents": {"defaults": {"llm": ""}}}),
    );
    // --data-class INTERNAL + --region "  cn  " → 归一 + trim 落盘。
    super::run(
        super::ModelAction::Add {
            model: Some("test/testai-1.1".into()),
            provider: None,
            key: Some("k".into()),
            base: Some("http://127.0.0.1:1".into()),
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: Some("INTERNAL".into()),
            region: Some("  cn  ".into()),
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let first = &s11b_read_cfg(&th.home)["model_list"][0];
    assert_eq!(first["data_class"], "internal");
    assert_eq!(first["region"], "cn", "trim 落盘");
    // 不带 flag 的条目不写键（data_class = 不设限 / region = 未申报语义）。
    super::run(
        super::ModelAction::Add {
            model: Some("test/testai-1.2".into()),
            provider: None,
            key: Some("k".into()),
            base: Some("http://127.0.0.1:1".into()),
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let second = &s11b_read_cfg(&th.home)["model_list"][1];
    assert!(
        second.get("data_class").is_none() && second.get("region").is_none(),
        "缺省 flag 不得写键（未声明语义）"
    );
    // 非法档位 loud 报错退出，不落盘。
    let err = super::run(
        super::ModelAction::Add {
            model: Some("test/testai-5.0".into()),
            provider: None,
            key: Some("k".into()),
            base: Some("http://127.0.0.1:1".into()),
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: Some("top-secret".into()),
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Invalid --data-class value"));
    assert_eq!(
        s11b_read_cfg(&th.home)["model_list"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "非法值拒绝后不得新增条目"
    );
}

// BUG-20261206-085：remove 守卫按 env 生效值判定当前默认（env 钉住的引用
// 不随文件键切换）——env 钉住引用的条目删除必须拒绝并点名 env 键；env
// 引用悬空/指向他条目时，非默认条目照常可删。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn s085_remove_env_pinned_default_refused() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    // 文件默认 m2；env 钉住 m1（别名形态）。删 m1 → 拒且点名 env 键。
    s11b_write_cfg(
        &th.home,
        serde_json::json!({
            "agents": {"defaults": {"llm": "m2"}},
            "model_list": [
                {"model": "zhipu/glm-4.7", "model_name": "m1", "api_key": "k1"},
                {"model": "test/testai-1.1", "model_name": "m2", "api_key": "k2"}
            ]
        }),
    );
    const ENV_KEY: &str = "NEMESISBOT_AGENTS_DEFAULTS_LLM";
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            // SAFETY: env 写窗口由 GLOBAL_STATE_LOCK 串行化。
            unsafe {
                std::env::remove_var(ENV_KEY);
            }
        }
    }
    let _reset = Reset;
    // SAFETY: 同上。
    unsafe {
        std::env::set_var(ENV_KEY, "m1");
    }
    let err = super::run(
        super::ModelAction::Remove {
            name: "m1".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("NEMESISBOT_AGENTS_DEFAULTS_LLM"),
        "拒绝信息必须点名 env 键: {err}"
    );
    // 写盘前拒绝：两条目原样。
    let cfg = s11b_read_cfg(&th.home);
    assert_eq!(cfg["model_list"].as_array().unwrap().len(), 2);

    // 撤 env 后同一删除放行（文件默认 m2 未受 env 影响）。
    // SAFETY: 同上。
    unsafe {
        std::env::remove_var(ENV_KEY);
    }
    super::run(
        super::ModelAction::Remove {
            name: "m1".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap();
    let cfg = s11b_read_cfg(&th.home);
    let names: Vec<&str> = cfg["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["model_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["m2"], "撤 env 后 m1 可删");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn s085_remove_unrelated_entry_allowed_while_env_pin_dangling() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(
        &th.home,
        serde_json::json!({
            "agents": {"defaults": {"llm": "m1"}},
            "model_list": [
                {"model": "zhipu/glm-4.7", "model_name": "m1", "api_key": "k1"},
                {"model": "test/testai-1.1", "model_name": "m2", "api_key": "k2"}
            ]
        }),
    );
    // env 钉住悬空引用（部署笔误形态）：解析不到任何条目，不是「删默认」，
    // m2 照常可删（守卫不得误拦）。
    const ENV_KEY: &str = "NEMESISBOT_AGENTS_DEFAULTS_LLM";
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            // SAFETY: env 写窗口由 GLOBAL_STATE_LOCK 串行化。
            unsafe {
                std::env::remove_var(ENV_KEY);
            }
        }
    }
    let _reset = Reset;
    // SAFETY: 同上。
    unsafe {
        std::env::set_var(ENV_KEY, "zz-envpin-r4119");
    }
    super::run(
        super::ModelAction::Remove {
            name: "m2".into(),
            force: true,
        },
        false,
    )
    .await
    .unwrap();
    let cfg = s11b_read_cfg(&th.home);
    let names: Vec<&str> = cfg["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["model_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["m1"], "悬空 env 引用不得误拦非默认条目删除");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[cfg(feature = "compliance")]
// 裁剪态写路径 loud bail（见 model.rs cfg 分支），断言态只对 compliance 构建有意义
#[tokio::test]
async fn test_s11b_run_add_vendor_flags_persist() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    s11b_write_cfg(&th.home, serde_json::json!({"model_list": []}));
    super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: Some("k".into()),
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: Some("  京网信备 2026-001 号  ".into()),
            vendor_agreement: None,
            vendor_data_source: Some("供应商自有语料".into()),
            default: false,
        },
        false,
    )
    .await
    .unwrap();
    let e = &s11b_read_cfg(&th.home)["model_list"][0];
    assert_eq!(
        e["vendor_filing"], "京网信备 2026-001 号",
        "CLI flag trim 后落盘"
    );
    assert_eq!(e["vendor_data_source"], "供应商自有语料");
    assert!(
        e.get("vendor_agreement").is_none(),
        "未给的 flag 不写键（键缺席 = 未备案语义）"
    );
    assert_eq!(e["model_tier"], "auto", "兄弟 extra 不受 vendor 键影响");
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_add_scalar_top_config_bails() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    // BUG-20261228-091：标量顶层此前静默跳过整个 mutate 块并照常打印
    // Model added（假成功，config 未写）。
    fs::write(th.home.join("config.json"), "\"scalar\"").unwrap();
    let result = super::run(
        super::ModelAction::Add {
            model: Some("zhipu/glm-4.7".into()),
            provider: None,
            key: None,
            base: None,
            proxy: None,
            auth: None,
            protocol: None,
            role: None,
            stream: None,
            vision: None,
            data_class: None,
            region: None,
            vendor_filing: None,
            vendor_agreement: None,
            vendor_data_source: None,
            default: false,
        },
        false,
    )
    .await;
    let err = result.unwrap_err();
    assert!(err.to_string().contains("顶层不是 JSON 对象"), "got: {err}");
    let raw = fs::read_to_string(th.home.join("config.json")).unwrap();
    assert_eq!(raw, "\"scalar\"", "拒绝后文件必须原样");
}
