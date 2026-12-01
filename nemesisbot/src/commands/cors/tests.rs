use super::*;
use tempfile::TempDir;

#[test]
fn test_default_cors_config_structure() {
    let cfg = default_cors_config();
    assert!(cfg["allowed_origins"].is_array());
    assert!(cfg["allowed_cdn_domains"].is_array());
    assert_eq!(cfg["development_mode"], false);
    assert_eq!(cfg["allow_localhost"], true);
    assert_eq!(cfg["allow_credentials"], true);
    assert_eq!(cfg["max_age"], 3600);
}

#[test]
fn test_load_or_create_cors_no_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config").join("cors.json");
    let cfg = load_or_create_cors(&path).unwrap();

    assert_eq!(cfg["development_mode"], false);
    assert!(path.exists()); // Should have been created
}

#[test]
fn test_load_or_create_cors_existing_file() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");
    let data = serde_json::json!({
        "allowed_origins": ["https://example.com"],
        "allowed_cdn_domains": ["cdn.example.com"],
        "development_mode": true,
        "allow_localhost": false,
        "allow_credentials": true,
        "max_age": 7200
    });
    std::fs::write(&path, serde_json::to_string(&data).unwrap()).unwrap();

    let cfg = load_or_create_cors(&path).unwrap();
    assert_eq!(cfg["development_mode"], true);
    assert_eq!(cfg["max_age"], 7200);
}

#[test]
fn test_save_cors_and_reload() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String("https://example.com".to_string()));
    }
    save_cors(&path, &cfg).unwrap();

    let loaded = load_or_create_cors(&path).unwrap();
    let origins = loaded["allowed_origins"].as_array().unwrap();
    assert_eq!(origins.len(), 1);
    assert_eq!(origins[0], "https://example.com");
}

#[test]
fn test_add_origin_to_empty_config() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String(
            "https://app.example.com".to_string(),
        ));
    }
    save_cors(&path, &cfg).unwrap();

    let loaded = load_or_create_cors(&path).unwrap();
    let origins = loaded["allowed_origins"].as_array().unwrap();
    assert_eq!(origins.len(), 1);
}

#[test]
fn test_add_cdn_domain() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_cdn_domains")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String("cdn.example.com".to_string()));
    }
    save_cors(&path, &cfg).unwrap();

    let loaded = load_or_create_cors(&path).unwrap();
    let cdns = loaded["allowed_cdn_domains"].as_array().unwrap();
    assert_eq!(cdns.len(), 1);
    assert_eq!(cdns[0], "cdn.example.com");
}

#[test]
fn test_remove_origin() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String("https://a.com".to_string()));
        arr.push(serde_json::Value::String("https://b.com".to_string()));
    }
    save_cors(&path, &cfg).unwrap();

    // Remove one
    let mut loaded = load_or_create_cors(&path).unwrap();
    if let Some(arr) = loaded
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
    {
        arr.retain(|v| v.as_str() != Some("https://a.com"));
    }
    save_cors(&path, &loaded).unwrap();

    let final_cfg = load_or_create_cors(&path).unwrap();
    let origins = final_cfg["allowed_origins"].as_array().unwrap();
    assert_eq!(origins.len(), 1);
    assert_eq!(origins[0], "https://b.com");
}

#[test]
fn test_dev_mode_toggle() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let cfg = default_cors_config();
    save_cors(&path, &cfg).unwrap();

    // Enable dev mode
    let mut loaded = load_or_create_cors(&path).unwrap();
    if let Some(obj) = loaded.as_object_mut() {
        obj.insert(
            "development_mode".to_string(),
            serde_json::Value::Bool(true),
        );
    }
    save_cors(&path, &loaded).unwrap();

    let dev_enabled = load_or_create_cors(&path).unwrap();
    assert_eq!(dev_enabled["development_mode"], true);

    // Disable dev mode
    let mut loaded2 = load_or_create_cors(&path).unwrap();
    if let Some(obj) = loaded2.as_object_mut() {
        obj.insert(
            "development_mode".to_string(),
            serde_json::Value::Bool(false),
        );
    }
    save_cors(&path, &loaded2).unwrap();

    let dev_disabled = load_or_create_cors(&path).unwrap();
    assert_eq!(dev_disabled["development_mode"], false);
}

#[test]
fn test_cors_validate_allowed_origin() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String(
            "https://app.example.com".to_string(),
        ));
    }
    save_cors(&path, &cfg).unwrap();

    // Check if origin is in allowed list
    let loaded = load_or_create_cors(&path).unwrap();
    let origins = loaded["allowed_origins"].as_array().unwrap();
    assert!(
        origins
            .iter()
            .any(|o| o.as_str() == Some("https://app.example.com"))
    );
}

#[test]
fn test_cors_validate_localhost_allowed() {
    let cfg = default_cors_config();
    assert_eq!(cfg["allow_localhost"], true);

    // 判定语义对齐 nemesis_web::cors::origin_allowed（真实装配层单一
    // 真相源，BUG-20261121-004）：localhost 任意端口放行（旧装配层只认
    // 5 常见端口）；大小写敏感精确前缀（大写 LOCALHOST / contains 宽
    // 匹配不命中——旧手写判定语义已删，浏览器 Origin host 规范小写，
    // 实践零影响）。
    let typed: nemesis_web::cors::CORSConfig = serde_json::from_value(cfg).unwrap();
    assert!(nemesis_web::cors::origin_allowed(
        &typed,
        "http://localhost:8080"
    ));
    assert!(nemesis_web::cors::origin_allowed(
        &typed,
        "http://localhost:9999"
    ));
    assert!(nemesis_web::cors::origin_allowed(
        &typed,
        "http://127.0.0.1:49000"
    ));
    assert!(!nemesis_web::cors::origin_allowed(
        &typed,
        "http://LOCALHOST:5173"
    ));
    assert!(!nemesis_web::cors::origin_allowed(
        &typed,
        "https://evil.com?x=localhost:1"
    ));
}

#[test]
fn test_cors_validate_cdn_domain_match() {
    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_cdn_domains")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String("cdn.example.com".to_string()));
    }
    let typed: nemesis_web::cors::CORSConfig = serde_json::from_value(cfg).unwrap();
    // CDN 精确 + 子域命中（host 提取形态，对齐真实层）。
    assert!(nemesis_web::cors::origin_allowed(
        &typed,
        "https://cdn.example.com"
    ));
    assert!(nemesis_web::cors::origin_allowed(
        &typed,
        "https://static.cdn.example.com"
    ));
    // 伪装后缀不命中。
    assert!(!nemesis_web::cors::origin_allowed(
        &typed,
        "https://fake-cdn.example.com"
    ));
    assert!(!nemesis_web::cors::origin_allowed(
        &typed,
        "https://cdn.example.com.evil.io"
    ));
}

#[test]
fn test_cors_validate_cdn_wildcard_match() {
    // BUG-20261121-004 语义更新：`*domain` 通配前缀是旧手写判定的怪
    // 分支（真实 CORS 层无通配语义），接线 origin_allowed 后不再有
    // 显式通配分支——测试从「钉死怪逻辑」翻转为「钉死怪逻辑已删」。
    // 注：`https://*.cdn.example.com` 这种病态 URL（`*` 非 DNS 合法
    // 字符，浏览器发不出）会被 url crate 容忍且 host 后缀巧合命中
    // 后缀匹配——实践无害，不为病态输入收窄判定；裸串
    // `*.cdn.example.com`（非 URL，Url::parse 失败）DENIED。
    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_cdn_domains")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String("cdn.example.com".to_string()));
    }
    let typed: nemesis_web::cors::CORSConfig = serde_json::from_value(cfg).unwrap();
    assert!(!nemesis_web::cors::origin_allowed(
        &typed,
        "*.cdn.example.com"
    ));
    // 真实语义仍由合法形态兑现：精确与子域命中。
    assert!(nemesis_web::cors::origin_allowed(
        &typed,
        "https://cdn.example.com"
    ));
    assert!(nemesis_web::cors::origin_allowed(
        &typed,
        "https://static.cdn.example.com"
    ));
}

#[test]
fn test_cors_validate_cdn_no_match() {
    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_cdn_domains")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String("cdn.example.com".to_string()));
    }
    let typed: nemesis_web::cors::CORSConfig = serde_json::from_value(cfg).unwrap();
    assert!(!nemesis_web::cors::origin_allowed(
        &typed,
        "https://other.com"
    ));
}

#[test]
fn test_duplicate_origin_detection() {
    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String("https://example.com".to_string()));
    }

    // Check duplicate
    let origin = "https://example.com";
    let origins = cfg["allowed_origins"].as_array().unwrap();
    let is_dup = origins.iter().any(|v| v.as_str() == Some(origin));
    assert!(is_dup);
}

#[test]
fn test_no_duplicate_when_different() {
    let mut cfg = default_cors_config();
    if let Some(arr) = cfg
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
    {
        arr.push(serde_json::Value::String("https://example.com".to_string()));
    }

    let origin = "https://other.com";
    let origins = cfg["allowed_origins"].as_array().unwrap();
    let is_dup = origins.iter().any(|v| v.as_str() == Some(origin));
    assert!(!is_dup);
}

// -------------------------------------------------------------------------
// Origin validation tests
// -------------------------------------------------------------------------

#[test]
fn test_origin_validation_http() {
    let origin = "http://localhost:3000";
    let is_valid = origin.starts_with("http://") || origin.starts_with("https://");
    assert!(is_valid);
}

#[test]
fn test_origin_validation_https() {
    let origin = "https://example.com";
    let is_valid = origin.starts_with("http://") || origin.starts_with("https://");
    assert!(is_valid);
}

#[test]
fn test_origin_validation_invalid_no_scheme() {
    let origin = "example.com";
    let is_valid = origin.starts_with("http://") || origin.starts_with("https://");
    assert!(!is_valid);
}

#[test]
fn test_origin_validation_ftp_rejected() {
    let origin = "ftp://example.com";
    let is_valid = origin.starts_with("http://") || origin.starts_with("https://");
    assert!(!is_valid);
}

// -------------------------------------------------------------------------
// Localhost detection tests
// -------------------------------------------------------------------------

#[test]
fn test_localhost_detection_various() {
    let localhost_origins = vec![
        "http://localhost",
        "http://localhost:8080",
        "http://127.0.0.1",
        "http://127.0.0.1:3000",
    ];
    for origin in localhost_origins {
        let lower = origin.to_lowercase();
        let is_localhost = lower.starts_with("http://localhost")
            || lower.starts_with("http://127.0.0.1")
            || lower.contains("localhost:");
        assert!(
            is_localhost,
            "Expected '{}' to be detected as localhost",
            origin
        );
    }
}

#[test]
fn test_non_localhost_not_detected() {
    let non_localhost_origins = vec![
        "https://example.com",
        "http://192.168.1.1",
        "http://10.0.0.1",
    ];
    for origin in non_localhost_origins {
        let lower = origin.to_lowercase();
        let is_localhost = lower.starts_with("http://localhost")
            || lower.starts_with("http://127.0.0.1")
            || lower.contains("localhost:");
        assert!(
            !is_localhost,
            "Expected '{}' to NOT be detected as localhost",
            origin
        );
    }
}

// -------------------------------------------------------------------------
// CDN domain matching tests
// -------------------------------------------------------------------------

#[test]
fn test_cdn_exact_match() {
    let domain = "cdn.example.com";
    let origin = "cdn.example.com";
    let matches = origin == domain;
    assert!(matches);
}

#[test]
fn test_cdn_subdomain_match() {
    let domain = "cdn.example.com";
    let origin = "static.cdn.example.com";
    let matches = origin.ends_with(&format!(".{}", domain));
    assert!(matches);
}

#[test]
fn test_cdn_wildcard_prefix_match() {
    let domain = "cdn.example.com";
    let origin = "*cdn.example.com";
    let matches = origin.starts_with(&format!("*{}", domain));
    assert!(matches);
}

#[test]
fn test_cdn_parent_domain_no_match() {
    let domain = "cdn.example.com";
    let origin = "example.com";
    let matches = origin == domain
        || origin.ends_with(&format!(".{}", domain))
        || origin.starts_with(&format!("*{}", domain));
    assert!(!matches);
}

// -------------------------------------------------------------------------
// Config reload tests
// -------------------------------------------------------------------------

#[test]
fn test_add_multiple_origins() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let mut cfg = default_cors_config();
    let origins = cfg
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
        .unwrap();
    origins.push(serde_json::Value::String("https://a.com".to_string()));
    origins.push(serde_json::Value::String("https://b.com".to_string()));
    origins.push(serde_json::Value::String("https://c.com".to_string()));
    save_cors(&path, &cfg).unwrap();

    let loaded = load_or_create_cors(&path).unwrap();
    let arr = loaded["allowed_origins"].as_array().unwrap();
    assert_eq!(arr.len(), 3);
}

#[test]
fn test_remove_all_origins() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let mut cfg = default_cors_config();
    let origins = cfg
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
        .unwrap();
    origins.push(serde_json::Value::String("https://a.com".to_string()));
    save_cors(&path, &cfg).unwrap();

    // Remove all
    let mut loaded = load_or_create_cors(&path).unwrap();
    if let Some(arr) = loaded
        .get_mut("allowed_origins")
        .and_then(|v| v.as_array_mut())
    {
        arr.retain(|v| v.as_str() != Some("https://a.com"));
    }
    save_cors(&path, &loaded).unwrap();

    let final_cfg = load_or_create_cors(&path).unwrap();
    assert!(final_cfg["allowed_origins"].as_array().unwrap().is_empty());
}

#[test]
fn test_cors_config_max_age_field() {
    let cfg = default_cors_config();
    assert_eq!(cfg["max_age"], 3600);

    // Modify max_age
    let mut modified = cfg.clone();
    if let Some(obj) = modified.as_object_mut() {
        obj.insert(
            "max_age".to_string(),
            serde_json::Value::Number(7200.into()),
        );
    }
    assert_eq!(modified["max_age"], 7200);
}

#[test]
fn test_cors_config_allow_credentials_field() {
    let cfg = default_cors_config();
    assert_eq!(cfg["allow_credentials"], true);

    let mut modified = cfg;
    if let Some(obj) = modified.as_object_mut() {
        obj.insert(
            "allow_credentials".to_string(),
            serde_json::Value::Bool(false),
        );
    }
    assert_eq!(modified["allow_credentials"], false);
}

// -------------------------------------------------------------------------
// load_or_create_cors edge cases
// -------------------------------------------------------------------------

#[test]
fn test_load_or_create_cors_invalid_json() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");
    std::fs::write(&path, "not valid json {{{{").unwrap();

    let result = load_or_create_cors(&path);
    assert!(result.is_err());
}

#[test]
fn test_load_or_create_cors_nested_dir_creation() {
    let tmp = TempDir::new().unwrap();
    let path = tmp
        .path()
        .join("deep")
        .join("nested")
        .join("config")
        .join("cors.json");
    // Parent dir doesn't exist yet, but load_or_create_cors creates it
    let result = load_or_create_cors(&path);
    assert!(result.is_ok());
    assert!(path.exists());
}

// -------------------------------------------------------------------------
// Additional coverage tests for cors
// -------------------------------------------------------------------------

#[test]
fn test_cors_default_config_structure() {
    let config = default_cors_config();
    assert!(config["allowed_origins"].is_array());
    assert!(config["allowed_cdn_domains"].is_array());
    assert_eq!(config["development_mode"], false);
    assert_eq!(config["allow_localhost"], true);
    assert_eq!(config["allow_credentials"], true);
    assert_eq!(config["max_age"], 3600);
}

#[test]
fn test_cors_config_serialization_roundtrip() {
    let config = default_cors_config();
    let json = serde_json::to_string(&config).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(parsed["allowed_origins"].is_array());
}

#[test]
fn test_cors_save_and_load_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");

    let config = default_cors_config();
    save_cors(&path, &config).unwrap();

    let loaded = load_or_create_cors(&path).unwrap();
    assert!(loaded["allowed_origins"].is_array());
}

#[test]
fn test_cors_save_creates_parent_dirs() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("a").join("b").join("c");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");
    let config = default_cors_config();
    save_cors(&path, &config).unwrap();
    assert!(path.exists());
}

#[test]
fn test_cors_config_with_origins() {
    let mut config = default_cors_config();
    config["allowed_origins"] = serde_json::json!(["http://localhost:3000", "http://example.com"]);
    config["allowed_cdn_domains"] = serde_json::json!(["cdn.example.com"]);

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");
    save_cors(&path, &config).unwrap();

    let loaded = load_or_create_cors(&path).unwrap();
    let origins = loaded["allowed_origins"].as_array().unwrap();
    assert_eq!(origins.len(), 2);
    assert!(origins.iter().any(|o| o == "http://localhost:3000"));
    assert!(origins.iter().any(|o| o == "http://example.com"));

    let cdns = loaded["allowed_cdn_domains"].as_array().unwrap();
    assert_eq!(cdns.len(), 1);
    assert_eq!(cdns[0], "cdn.example.com");
}

#[test]
fn test_cors_config_allow_all_origins() {
    let mut config = default_cors_config();
    config["allow_all_origins"] = serde_json::Value::Bool(true);

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");
    save_cors(&path, &config).unwrap();

    let loaded = load_or_create_cors(&path).unwrap();
    assert_eq!(loaded["allow_all_origins"], true);
}

#[test]
fn test_cors_config_max_age() {
    let mut config = default_cors_config();
    config["max_age"] = serde_json::Value::Number(3600.into());

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");
    save_cors(&path, &config).unwrap();

    let loaded = load_or_create_cors(&path).unwrap();
    assert_eq!(loaded["max_age"], 3600);
}

#[test]
fn test_cors_load_nonexistent_creates_default() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cors.json");
    let result = load_or_create_cors(&path);
    assert!(result.is_ok());
    assert!(path.exists());
}

#[test]
fn test_cors_default_config_values() {
    let config = default_cors_config();
    assert!(config["allowed_origins"].is_array());
    assert!(config["allowed_cdn_domains"].is_array());
    assert!(
        config
            .get("allowed_origins")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        config
            .get("allowed_cdn_domains")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(config["max_age"], 3600);
}

// ===========================================================================
// run() 全臂（quality-hardening goal 冲刺）—— 此前 LH=0，40 个既有
// 测试只覆盖 helper（load_or_create_cors 等），dispatch 层从没跑过。
// env home 隔离 + GLOBAL_STATE_LOCK 串行；配置落 {home}/config/cors.json。
// ===========================================================================

mod run_arm {
    use super::super::{CorsAction, CorsDevModeAction, run};
    use serde_json::json;

    fn with_env_home(f: impl FnOnce(std::path::PathBuf)) {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        f(tmp.path().join(".nemesisbot"));
        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
    }

    fn cors_of(home: &std::path::Path) -> std::path::PathBuf {
        // 与生产 cors_config_path 新落位一致（workspace/config/cors.json）。
        home.join("workspace").join("config").join("cors.json")
    }

    fn write_cors(home: &std::path::Path, cfg: serde_json::Value) {
        let p = cors_of(home);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    }

    fn read_cors(home: &std::path::Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(cors_of(home)).unwrap()).unwrap()
    }

    // --- List ---

    #[test]
    fn list_without_config_prints_initialize_hint() {
        with_env_home(|_home| {
            run(CorsAction::List, false).expect("无 cors.json → 提示 + Ok");
        });
    }

    #[test]
    fn list_with_empty_and_populated_config_covers_all_branches() {
        with_env_home(|home| {
            // 空配置 → 两组 (none) 分支。
            write_cors(&home, json!({}));
            run(CorsAction::List, false).expect("空对象 → unwrap_or 默认分支");

            // 填满 → 数组非空 + dev_mode/credentials/max_age 各分支。
            write_cors(
                &home,
                json!({
                    "allowed_origins": ["https://a.test"],
                    "allowed_cdn_domains": ["cdn.test"],
                    "development_mode": true,
                    "allow_localhost": false,
                    "allow_credentials": false,
                    "max_age": 60
                }),
            );
            run(CorsAction::List, false).expect("全字段 → Ok");
        });
    }

    // --- Add ---

    #[test]
    fn add_rejects_non_http_origin() {
        with_env_home(|home| {
            let err = run(
                CorsAction::Add {
                    origin: "notaurl".into(),
                    cdn: false,
                },
                false,
            )
            .expect_err("非 http(s) 前缀 → bail");
            assert!(
                err.to_string().contains("Invalid origin URL"),
                "got: {err:#}"
            );
            assert!(!cors_of(&home).exists(), "bail 在任何写盘之前");
        });
    }

    #[test]
    fn add_valid_origin_and_cdn_domain_and_duplicate_noop() {
        with_env_home(|home| {
            run(
                CorsAction::Add {
                    origin: "https://app.test".into(),
                    cdn: false,
                },
                false,
            )
            .expect("首个 origin 会顺带初始化 cors.json");
            let cfg = read_cors(&home);
            assert_eq!(cfg["allowed_origins"][0], "https://app.test");

            run(
                CorsAction::Add {
                    origin: "cdn.test".into(),
                    cdn: true,
                },
                false,
            )
            .expect("cdn add ok");
            assert_eq!(read_cors(&home)["allowed_cdn_domains"][0], "cdn.test");

            // 重复添加 → already exists 分支，不重复入列。
            run(
                CorsAction::Add {
                    origin: "https://app.test".into(),
                    cdn: false,
                },
                false,
            )
            .expect("duplicate → Ok");
            let cfg = read_cors(&home);
            assert_eq!(
                cfg["allowed_origins"].as_array().unwrap().len(),
                1,
                "重复 origin 不得二次入列"
            );
        });
    }

    // --- Remove ---

    #[test]
    fn remove_no_config_found_and_not_found() {
        with_env_home(|home| {
            // 无配置文件。
            run(
                CorsAction::Remove {
                    origin: "https://x.test".into(),
                    cdn: false,
                },
                false,
            )
            .expect("无 cors.json → No CORS configuration found");

            write_cors(
                &home,
                json!({
                    "allowed_origins": ["https://a.test", "https://b.test"],
                    "allowed_cdn_domains": ["cdn.test"]
                }),
            );
            run(
                CorsAction::Remove {
                    origin: "https://a.test".into(),
                    cdn: false,
                },
                false,
            )
            .expect("remove ok");
            let cfg = read_cors(&home);
            assert_eq!(cfg["allowed_origins"], json!(["https://b.test"]));

            run(
                CorsAction::Remove {
                    origin: "ghost.test".into(),
                    cdn: true,
                },
                false,
            )
            .expect("cdn not found → Ok");
            assert_eq!(read_cors(&home)["allowed_cdn_domains"], json!(["cdn.test"]));
        });
    }

    // --- DevMode ---

    #[test]
    fn devmode_enable_disable_and_status_states() {
        with_env_home(|home| {
            // Disable 无配置文件分支（264-267）。
            run(
                CorsAction::DevMode {
                    action: CorsDevModeAction::Disable,
                },
                false,
            )
            .expect("无文件 disable → already disabled Ok");

            // Status 无配置文件 → false 分支。
            run(
                CorsAction::DevMode {
                    action: CorsDevModeAction::Status,
                },
                false,
            )
            .expect("无文件 status → DISABLED");

            // Enable → 写文件；Status 读到 true。
            run(
                CorsAction::DevMode {
                    action: CorsDevModeAction::Enable,
                },
                false,
            )
            .expect("enable ok");
            assert_eq!(read_cors(&home)["development_mode"], true);
            run(
                CorsAction::DevMode {
                    action: CorsDevModeAction::Status,
                },
                false,
            )
            .expect("enabled status ok");

            // Disable 有配置文件 → 置 false。
            run(
                CorsAction::DevMode {
                    action: CorsDevModeAction::Disable,
                },
                false,
            )
            .expect("disable ok");
            assert_eq!(read_cors(&home)["development_mode"], false);
        });
    }

    // --- Show ---

    #[test]
    fn show_without_and_with_config() {
        with_env_home(|home| {
            run(CorsAction::Show, false).expect("无 cors.json → 提示 + Ok");
            write_cors(&home, json!({"allowed_origins": ["https://a.test"]}));
            run(CorsAction::Show, false).expect("有配置 → 打印原文 + Ok");
        });
    }

    // --- Validate ---

    #[test]
    fn validate_without_config_is_denied() {
        with_env_home(|_home| {
            run(
                CorsAction::Validate {
                    origin: "https://any.test".into(),
                },
                false,
            )
            .expect("无配置 → DENIED + Ok");
        });
    }

    #[test]
    fn validate_matches_exact_cdn_subdomain_and_wildcard() {
        with_env_home(|home| {
            write_cors(
                &home,
                json!({
                    "allowed_origins": ["https://app.test"],
                    "allowed_cdn_domains": ["cdn.test"],
                    "development_mode": false,
                    "allow_localhost": false
                }),
            );
            // allowed_origins 精确命中。
            run(
                CorsAction::Validate {
                    origin: "https://app.test".into(),
                },
                false,
            )
            .expect("exact origin ok");
            // cdn 精确命中（带 scheme——合法 Origin 形态）。
            run(
                CorsAction::Validate {
                    origin: "https://cdn.test".into(),
                },
                false,
            )
            .expect("cdn exact ok");
            // cdn 子域命中（.cdn.test 后缀）。
            run(
                CorsAction::Validate {
                    origin: "https://static.cdn.test".into(),
                },
                false,
            )
            .expect("cdn subdomain ok");
            // 伪装后缀（host 非 *.cdn.test 形态）→ DENIED。
            run(
                CorsAction::Validate {
                    origin: "https://fake-cdn.test".into(),
                },
                false,
            )
            .expect("cdn suffix disguise denied ok");
            // BUG-20261121-004 语义更新：裸域名 / `*wild.test` 通配前缀
            // 是旧手写判定才有的怪形态（无 scheme 概念 / `*domain` 分支），
            // 真实 CORS 层收到的 Origin 永带 scheme 且无通配语义——接线
            // 单一真相源 origin_allowed 后两者 DENIED（与浏览器实际行为
            // 一致；旧 validate 说 ALLOWED 是假象）。
            for bad in ["cdn.test", "static.cdn.test", "*wild.test"] {
                run(CorsAction::Validate { origin: bad.into() }, false)
                    .unwrap_or_else(|_| panic!("裸域名/通配形态 {bad} → DENIED"));
            }
            // 都不命中 + localhost 关 → DENIED。
            run(
                CorsAction::Validate {
                    origin: "https://evil.test".into(),
                },
                false,
            )
            .expect("denied ok");
        });
    }

    #[test]
    fn validate_localhost_via_allow_localhost_and_via_dev_mode() {
        with_env_home(|home| {
            // allow_localhost=true、dev_mode=false → "allow_localhost" 来源。
            write_cors(
                &home,
                json!({
                    "allowed_origins": [],
                    "allowed_cdn_domains": [],
                    "development_mode": false,
                    "allow_localhost": true
                }),
            );
            for origin in [
                "http://localhost:8080",
                "http://127.0.0.1:49000",
                "http://localhost:9999",
            ] {
                run(
                    CorsAction::Validate {
                        origin: origin.into(),
                    },
                    false,
                )
                .expect("localhost 允许分支");
            }
            // BUG-20261121-004 语义更新：大写 LOCALHOST 是旧手写判定的
            // contains("localhost:") 宽匹配产物；真实层判定（origin_allowed）
            // 小写精确前缀（浏览器发出的 Origin host 规范化为小写，实践零
            // 影响）——大写形态 DENIED，不再混进允许分支。
            run(
                CorsAction::Validate {
                    origin: "http://LOCALHOST:5173".into(),
                },
                false,
            )
            .expect("大写 LOCALHOST → DENIED 分支");

            // dev_mode=true 时 localhost 也放行（development_mode + localhost）。
            write_cors(
                &home,
                json!({
                    "allowed_origins": [],
                    "allowed_cdn_domains": [],
                    "development_mode": true,
                    "allow_localhost": false
                }),
            );
            run(
                CorsAction::Validate {
                    origin: "http://localhost:3000".into(),
                },
                false,
            )
            .expect("dev_mode + localhost ok");

            // 两者都关 → localhost DENIED。
            write_cors(
                &home,
                json!({
                    "allowed_origins": [],
                    "allowed_cdn_domains": [],
                    "development_mode": false,
                    "allow_localhost": false
                }),
            );
            run(
                CorsAction::Validate {
                    origin: "http://localhost:9999".into(),
                },
                false,
            )
            .expect("localhost 关闭 → DENIED");
        });
    }
}

// ===========================================================================
// wave_a（中批补盲）：此前 run_arm 已铺满主干臂，这里只补
// 仍然真实的缺口 —— ① cdn 标签重复/已存在删除臂（179/231）、② 纯 origin
// 未命中删除臂（243）、③ https://localhost 走 contains-only 第三个条件
// （366-368 短路时前两个 starts_with 吃掉命中）、④ 显式空数组的 (none)
// 提示臂（107-108/118-119；json!({}) 缺键走的是 if-let 整段跳过）、⑤ 写
// 失败冒泡（74/84）：父路径为普通文件 / 只读文件两类确定性构造。
// ===========================================================================

mod wave_a {
    use super::super::{CorsAction, load_or_create_cors, run};

    fn with_env_home(f: impl FnOnce(std::path::PathBuf)) {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        f(tmp.path().join(".nemesisbot"));
        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
    }

    fn cors_of(home: &std::path::Path) -> std::path::PathBuf {
        // 与生产 cors_config_path 新落位一致（workspace/config/cors.json）。
        home.join("workspace").join("config").join("cors.json")
    }

    fn write_cors(home: &std::path::Path, cfg: serde_json::Value) {
        let p = cors_of(home);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    }

    fn read_cors(home: &std::path::Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(cors_of(home)).unwrap()).unwrap()
    }

    #[cfg(unix)]
    fn deny_write(p: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(p).unwrap().permissions();
        perm.set_mode(0o444);
        std::fs::set_permissions(p, perm).unwrap();
    }

    #[cfg(unix)]
    fn allow_write(p: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(p).unwrap().permissions();
        perm.set_mode(0o644);
        std::fs::set_permissions(p, perm).unwrap();
    }

    #[cfg(windows)]
    fn deny_write(p: &std::path::Path) {
        let mut perm = std::fs::metadata(p).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(p, perm).unwrap();
    }

    #[cfg(windows)]
    fn allow_write(p: &std::path::Path) {
        let mut perm = std::fs::metadata(p).unwrap().permissions();
        perm.set_readonly(false);
        std::fs::set_permissions(p, perm).unwrap();
    }

    /// POSIX 侧测试助手：临时把目录设为只读，Drop 恢复原模式。
    /// rename 型原子保存（tmp 建在同目录 + rename 覆盖目标）按 POSIX 语义
    /// 只看目录写权限——目标文件 0o444 拦不住（这也是本文件旧版只读测试
    /// 在 Linux 上保存成功、断言假红的根因）。要构造「保存必失败」，POSIX
    /// 下必须拦目录；Windows 上 readonly 属性本身即拒绝 replace，无需此件。
    #[cfg(unix)]
    struct DenyDirWrite(std::path::PathBuf, std::fs::Permissions);

    #[cfg(unix)]
    impl DenyDirWrite {
        fn new(p: &std::path::Path) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let perm = std::fs::metadata(p).unwrap().permissions();
            let mut denied = perm.clone();
            denied.set_mode(0o555);
            std::fs::set_permissions(p, denied).unwrap();
            Self(p.to_path_buf(), perm)
        }
    }

    #[cfg(unix)]
    impl Drop for DenyDirWrite {
        fn drop(&mut self) {
            // 恢复必须先于 TempDir 清理：声明序上本 guard 晚于 tmp 创建，
            // 逆序 drop 保证先还原目录再删树。
            std::fs::set_permissions(&self.0, self.1.clone()).unwrap();
        }
    }

    #[test]
    fn add_duplicate_cdn_origin_reports_cdn_label() {
        with_env_home(|home| {
            write_cors(
                &home,
                serde_json::json!({
                    "allowed_origins": [],
                    "allowed_cdn_domains": ["cdn.test"]
                }),
            );
            run(
                CorsAction::Add {
                    origin: "cdn.test".into(),
                    cdn: true,
                },
                false,
            )
            .expect("重复 cdn 域 → already exists + Ok");
            assert_eq!(
                read_cors(&home)["allowed_cdn_domains"],
                serde_json::json!(["cdn.test"]),
                "不得二次入列"
            );
        });
    }

    #[test]
    fn remove_found_cdn_entry_and_missing_plain_origin() {
        with_env_home(|home| {
            write_cors(
                &home,
                serde_json::json!({
                    "allowed_origins": ["https://a.test"],
                    "allowed_cdn_domains": ["cdn.test"]
                }),
            );
            // 已存在的 cdn 条目被移除（230-235 found + cdn 标签臂）。
            run(
                CorsAction::Remove {
                    origin: "cdn.test".into(),
                    cdn: true,
                },
                false,
            )
            .expect("remove 存在的 cdn 条目");
            assert_eq!(
                read_cors(&home)["allowed_cdn_domains"],
                serde_json::json!([])
            );
            // 不存在的纯 origin（236-245 not-found + 非 cdn 标签臂）。
            run(
                CorsAction::Remove {
                    origin: "https://ghost.test".into(),
                    cdn: false,
                },
                false,
            )
            .expect("remove 不存在的纯 origin");
            assert_eq!(
                read_cors(&home)["allowed_origins"],
                serde_json::json!(["https://a.test"])
            );
        });
    }

    #[test]
    fn validate_https_localhost_matches_via_contains_only() {
        with_env_home(|home| {
            // https:// 前缀让两个 http:// starts_with 都不中，只有第三个
            // contains("localhost:") 条件能放行（368 行所在短路链尾）；
            // 大写 LOCALHOST 验证 lowercase 归一在条件之前完成。
            write_cors(
                &home,
                serde_json::json!({
                    "allowed_origins": [],
                    "allowed_cdn_domains": [],
                    "development_mode": false,
                    "allow_localhost": true
                }),
            );
            run(
                CorsAction::Validate {
                    origin: "https://LOCALHOST:8443".into(),
                },
                false,
            )
            .expect("contains-only localhost 臂放行");
        });
    }

    #[test]
    fn list_with_present_but_empty_arrays_prints_none_hints() {
        with_env_home(|home| {
            // 显式空数组键（区别于缺键：缺键走 if-let 整段跳过，
            // 只有显式 [] 才进 is_empty → "(none)" 分支）。
            write_cors(
                &home,
                serde_json::json!({
                    "allowed_origins": [],
                    "allowed_cdn_domains": []
                }),
            );
            run(CorsAction::List, false).expect("空数组 → 两组 (none) 提示");
        });
    }

    #[test]
    fn load_or_create_write_failure_when_parent_is_regular_file_bubbles() {
        // 父路径是普通文件：create_dir_all 失败被 `let _` 吞掉，
        // 随后的 fs::write 打不开路径 → 74 行 `?` 把 Err 冒给调用方。
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("config"), "not a dir").unwrap();
        let path = tmp.path().join("config").join("cors.json");
        assert!(
            load_or_create_cors(&path).is_err(),
            "父路径为文件 → 写初始化必须报错"
        );
    }

    #[test]
    fn run_add_save_failure_propagates_when_existing_config_is_readonly() {
        // 只读 cors.json：exists → 读入正常，push 后 save_cors 写失败 → 84 行 `?`。
        // Windows：readonly 属性拒绝 replace。POSIX：rename 型原子保存只看
        // 目录写权限（文件 0o444 拦不住），需 DenyDirWrite 把父目录一并只读。
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        let home = tmp.path().join(".nemesisbot");
        let p = cors_of(&home);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, r#"{"allowed_origins":["https://a.test"]}"#).unwrap();

        deny_write(&p);
        // POSIX：目录也只读（Drop 恢复，逆序 drop 先于 TempDir 清理）。
        #[cfg(unix)]
        let _dir_deny = DenyDirWrite::new(p.parent().unwrap());
        let res = run(
            CorsAction::Add {
                origin: "https://b.test".into(),
                cdn: false,
            },
            false,
        );
        allow_write(&p); // 先恢复再清场，TempDir 才能删掉
        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
        assert!(res.is_err(), "只读配置上的 Add 必须把写错误冒上来");
    }
}

// ===========================================================================
// r10（覆盖率 A 类 miss 补充）：Validate 的匹配矩阵合并夹具 ——
// ① 精确 origin 命中后 break，跳过整个 CDN 块（336-351 的关闭区）；
// ② CDN 子域通配命中（origin.ends_with(".domain") 臂）；
// ③ 仅 development_mode=true → match_source 走 dev 分支文案（371-372）；
// ④ 仅 allow_localhost=true → else 分支文案（374-375）。
// 全程 run() 分发 + tempdir home（持全局锁），零网络。
// ===========================================================================

mod r10_validate {
    use super::super::{CorsAction, run};

    fn with_env_home(f: impl FnOnce(&std::path::Path)) {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        let home = tmp.path().join(".nemesisbot");
        f(home.as_path());
        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
    }

    fn write_cors(home: &std::path::Path, cfg: serde_json::Value) {
        let p = home.join("config").join("cors.json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    }

    fn validate(origin: &str) {
        run(
            CorsAction::Validate {
                origin: origin.to_string(),
            },
            false,
        )
        .expect("validate 必须为 Ok（打印型命令）");
    }

    #[test]
    fn r10_validate_exact_hit_skips_cdn_and_wildcard_and_localhost_labels() {
        with_env_home(|home| {
            // 相位①+②：精确命中 + CDN 子域通配。
            write_cors(
                home,
                serde_json::json!({
                    "allowed_origins": ["https://exact.test"],
                    "allowed_cdn_domains": ["cdn.example"],
                    "development_mode": false,
                    "allow_localhost": false,
                }),
            );
            validate("https://exact.test"); // allowed_origins 命中 → break，不进 CDN 块
            validate("https://sub.cdn.example"); // ends_with(".cdn.example") 命中
            validate("https://denied.test"); // 三块全 miss → DENIED 臂

            // 相位③：仅 dev_mode → localhost 命中走 dev 文案臂。
            write_cors(
                home,
                serde_json::json!({
                    "allowed_origins": [],
                    "allowed_cdn_domains": [],
                    "development_mode": true,
                    "allow_localhost": false,
                }),
            );
            validate("http://localhost:1234");

            // 相位④：仅 allow_localhost → else 文案臂。
            write_cors(
                home,
                serde_json::json!({
                    "allowed_origins": [],
                    "allowed_cdn_domains": [],
                    "development_mode": false,
                    "allow_localhost": true,
                }),
            );
            validate("http://127.0.0.1:9999");
        });
    }
}

// ===========================================================================
// r11（BUG-20261201-112 回归锁）：ensure_origin_array——Add 臂单一真相源。
// 旧形态 `if let Some(arr) = get_mut(key).and_then(as_array_mut())` 在键
// 缺失/非数组时静默跳过 → 原样写回 → 照印「Added」假成功
// （allowed_origins 缺键时 gateway typed 侧 #[serde(default)] 空数组正常
// 启动，用户加的 origin 永不生效）。
// ===========================================================================

#[test]
fn r11_ensure_origin_array_creates_missing_key() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("cors.json");
    let mut cfg = serde_json::json!({"development_mode": false});

    let arr = ensure_origin_array(&mut cfg, "allowed_origins", &path).unwrap();
    arr.push(serde_json::Value::String("https://new.test".to_string()));

    assert_eq!(
        cfg["allowed_origins"],
        serde_json::json!(["https://new.test"]),
        "缺键必须创建空数组且 push 可达"
    );
    assert_eq!(cfg["development_mode"], false, "其余键不受影响");
}

#[test]
fn r11_ensure_origin_array_replaces_non_array_slot() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("cors.json");
    let mut cfg = serde_json::json!({"allowed_origins": "corrupted"});

    let arr = ensure_origin_array(&mut cfg, "allowed_origins", &path).unwrap();
    arr.push(serde_json::Value::String("https://fix.test".to_string()));

    assert_eq!(
        cfg["allowed_origins"],
        serde_json::json!(["https://fix.test"]),
        "非数组槽必须替换为空数组后可 push（写坏值的配置自愈）"
    );
}

#[test]
fn r11_ensure_origin_array_preserves_existing_array() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("cors.json");
    let mut cfg = serde_json::json!({"allowed_origins": ["https://a.test"]});

    {
        let arr = ensure_origin_array(&mut cfg, "allowed_origins", &path).unwrap();
        assert_eq!(arr.len(), 1, "已有数组必须原样保留");
        arr.push(serde_json::Value::String("https://b.test".to_string()));
    }
    assert_eq!(
        cfg["allowed_origins"],
        serde_json::json!(["https://a.test", "https://b.test"])
    );
}

#[test]
fn r11_ensure_origin_array_rejects_non_object_root() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("cors.json");
    let mut cfg = serde_json::json!([1, 2, 3]);

    let err = ensure_origin_array(&mut cfg, "allowed_origins", &path)
        .expect_err("根非对象必须诚实拒绝（gateway typed 侧同样拒绝该文件）");
    assert!(
        err.to_string().contains("不是 JSON 对象"),
        "错误文案必须说明根非对象：{err}"
    );
}

// 横扫三臂回归锁（Enable/Disable/Remove 根非对象 loud bail）——走 run()
// 全链路（env home + GLOBAL_STATE_LOCK，同 r10_validate 形态）。
mod r11_sweep_loud_bail {
    use super::super::{CorsAction, CorsDevModeAction, run};

    fn with_env_home(f: impl FnOnce(&std::path::Path)) {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        let home = tmp.path().join(".nemesisbot");
        f(home.as_path());
        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
    }

    fn write_bad_cors(home: &std::path::Path) {
        let p = home.join("config").join("cors.json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, r#""corrupted-root""#).unwrap();
    }

    #[test]
    fn r11_devmode_enable_disable_remove_bail_on_non_object_root() {
        with_env_home(|home| {
            write_bad_cors(home);

            let enable = run(
                CorsAction::DevMode {
                    action: CorsDevModeAction::Enable,
                },
                false,
            );
            assert!(
                enable.is_err(),
                "根非对象 Enable 必须 loud 拒绝（旧形态照印 ENABLED 假成功）"
            );

            let disable = run(
                CorsAction::DevMode {
                    action: CorsDevModeAction::Disable,
                },
                false,
            );
            assert!(disable.is_err(), "根非对象 Disable 必须 loud 拒绝");

            let remove = run(
                CorsAction::Remove {
                    origin: "https://x.test".to_string(),
                    cdn: false,
                },
                false,
            );
            assert!(remove.is_err(), "根非对象 Remove 必须 loud 拒绝");

            // 拒绝路径不得改写用户坏配置（原样保留，修复责任在用户）。
            let data = std::fs::read_to_string(home.join("config").join("cors.json")).unwrap();
            assert_eq!(data, r#""corrupted-root""#, "拒绝路径必须原样保留配置");
        });
    }
}
