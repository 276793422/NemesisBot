use super::*;

// ── 死代码恢复区（用户指令：代码不得随便删，注释保留待讨论）
// CFG-04 曾删以下 14 个 CLI-local 死 helper（default_forge_config /
// load_forge_config / save_forge_config，写死 <forge>/forge.json 假姿态）
// 的测试。helper 本体在 forge.rs 注释恢复区。待用户裁决。
// -------------------------------------------------------------------------
// #[test]
// fn test_default_forge_config() {
//     let cfg = default_forge_config();
//     assert_eq!(
//         cfg.get("collect_interval_sec").and_then(|v| v.as_u64()),
//         Some(300)
//     );
//     assert_eq!(
//         cfg.get("reflect_interval_sec").and_then(|v| v.as_u64()),
//         Some(3600)
//     );
//     assert_eq!(cfg.get("min_experiences").and_then(|v| v.as_u64()), Some(5));
//     assert_eq!(
//         cfg.get("learning_enabled").and_then(|v| v.as_bool()),
//         Some(false)
//     );
// }
//
// #[test]
// fn test_load_forge_config_missing() {
//     let tmp = tempfile::TempDir:new().unwrap();
//     let cfg = load_forge_config(tmp.path());
//     assert_eq!(
//         cfg.get("collect_interval_sec").and_then(|v| v.as_u64()),
//         Some(300)
//     );
// }
//
// #[test]
// fn test_save_and_load_forge_config() {
//     let tmp = tempfile::TempDir:new().unwrap();
//     let mut cfg = default_forge_config();
//     if let Some(obj) = cfg.as_object_mut() {
//         obj.insert(
//             "learning_enabled".to_string(),
//             serde_json::Value:Bool(true),
//         );
//     }
//     save_forge_config(tmp.path(), &cfg).unwrap();
//     let loaded = load_forge_config(tmp.path());
//     assert_eq!(
//         loaded.get("learning_enabled").and_then(|v| v.as_bool()),
//         Some(true)
//     );
// }
//
// // -------------------------------------------------------------------------
// // default_forge_config comprehensive tests
// // -------------------------------------------------------------------------
//
// #[test]
// fn test_default_forge_config_collect_interval() {
//     let cfg = default_forge_config();
//     assert_eq!(
//         cfg.get("collect_interval_sec").and_then(|v| v.as_u64()),
//         Some(300)
//     );
// }
//
// #[test]
// fn test_default_forge_config_reflect_interval() {
//     let cfg = default_forge_config();
//     assert_eq!(
//         cfg.get("reflect_interval_sec").and_then(|v| v.as_u64()),
//         Some(3600)
//     );
// }
//
// #[test]
// fn test_default_forge_config_min_experiences() {
//     let cfg = default_forge_config();
//     assert_eq!(cfg.get("min_experiences").and_then(|v| v.as_u64()), Some(5));
// }
//
// #[test]
// fn test_default_forge_config_llm_semantic_analysis() {
//     let cfg = default_forge_config();
//     assert_eq!(
//         cfg.get("llm_semantic_analysis").and_then(|v| v.as_bool()),
//         Some(true)
//     );
// }
//
// #[test]
// fn test_default_forge_config_default_artifact_status() {
//     let cfg = default_forge_config();
//     assert_eq!(
//         cfg.get("default_artifact_status").and_then(|v| v.as_str()),
//         Some("draft")
//     );
// }
//
// #[test]
// fn test_default_forge_config_trace_collection() {
//     let cfg = default_forge_config();
//     assert_eq!(
//         cfg.get("trace_collection").and_then(|v| v.as_bool()),
//         Some(true)
//     );
// }
//
// #[test]
// fn test_default_forge_config_learning_enabled_false() {
//     let cfg = default_forge_config();
//     assert_eq!(
//         cfg.get("learning_enabled").and_then(|v| v.as_bool()),
//         Some(false)
//     );
// }
//
// #[test]
// fn test_default_forge_config_learning_subsection() {
//     let cfg = default_forge_config();
//     let learning = cfg.get("learning").unwrap();
//     assert_eq!(
//         learning
//             .get("min_pattern_frequency")
//             .and_then(|v| v.as_u64()),
//         Some(3)
//     );
//     assert_eq!(
//         learning
//             .get("high_confidence_threshold")
//             .and_then(|v| v.as_f64()),
//         Some(0.8)
//     );
//     assert_eq!(
//         learning.get("max_auto_creates").and_then(|v| v.as_u64()),
//         Some(3)
//     );
//     assert_eq!(
//         learning.get("max_refine_rounds").and_then(|v| v.as_u64()),
//         Some(3)
//     );
//     assert_eq!(
//         learning.get("min_outcome_samples").and_then(|v| v.as_u64()),
//         Some(5)
//     );
//     assert_eq!(
//         learning.get("monitor_window_days").and_then(|v| v.as_u64()),
//         Some(7)
//     );
//     assert_eq!(
//         learning.get("degrade_threshold").and_then(|v| v.as_f64()),
//         Some(-0.2)
//     );
//     assert_eq!(
//         learning
//             .get("degrade_cooldown_days")
//             .and_then(|v| v.as_u64()),
//         Some(7)
//     );
//     assert_eq!(
//         learning.get("llm_budget_tokens").and_then(|v| v.as_u64()),
//         Some(8000)
//     );
// }
//
// // -------------------------------------------------------------------------
// // load_forge_config edge cases
// // -------------------------------------------------------------------------
//
// #[test]
// fn test_load_forge_config_invalid_json() {
//     let tmp = tempfile::TempDir:new().unwrap();
//     let forge_dir = tmp.path().join("forge");
//     std::fs:create_dir_all(&forge_dir).unwrap();
//     // Write invalid JSON
//     std::fs::write(forge_dir.join("forge.json"), "not valid json {{{").unwrap();
//     let cfg = load_forge_config(&forge_dir);
//     // Should fall back to defaults
//     assert_eq!(
//         cfg.get("collect_interval_sec").and_then(|v| v.as_u64()),
//         Some(300)
//     );
// }
//
// // -------------------------------------------------------------------------
// // save_forge_config edge cases
// // -------------------------------------------------------------------------
//
// #[test]
// fn test_save_forge_config_creates_directory() {
//     let tmp = tempfile::TempDir:new().unwrap();
//     let new_dir = tmp.path().join("new_forge_dir");
//     assert!(!new_dir.exists());
//     save_forge_config(&new_dir, &default_forge_config()).unwrap();
//     assert!(new_dir.exists());
//     assert!(new_dir.join("forge.json").exists());
// }
//
// #[test]
// fn test_save_forge_config_overwrites() {
//     let tmp = tempfile::TempDir:new().unwrap();
//     save_forge_config(tmp.path(), &default_forge_config()).unwrap();
//
//     let mut custom = default_forge_config();
//     if let Some(obj) = custom.as_object_mut() {
//         obj.insert(
//             "collect_interval_sec".to_string(),
//             serde_json::Value:Number(600.into()),
//         );
//     }
//     save_forge_config(tmp.path(), &custom).unwrap();
//
//     let loaded = load_forge_config(tmp.path());
//     assert_eq!(
//         loaded.get("collect_interval_sec").and_then(|v| v.as_u64()),
//         Some(600)
//     );
// }
// ── 死代码恢复区结束 ────────────────────────────────────────────────────

#[test]
fn test_runtime_forge_config_path_derives_workspace_config() {
    // CFG-04：CLI 与 gateway 同一权威定义——<workspace>/config/config.forge.json。
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("workspace").join("forge");
    let path = runtime_forge_config_path(&forge_dir);
    assert_eq!(
        path,
        tmp.path()
            .join("workspace")
            .join("config")
            .join("config.forge.json")
    );
}

#[test]
fn test_load_registry_empty() {
    let tmp = tempfile::TempDir::new().unwrap();
    let reg = load_registry(tmp.path());
    assert!(reg.is_empty());
}

#[test]
fn test_load_registry_with_data() {
    let tmp = tempfile::TempDir::new().unwrap();
    let registry_path = tmp.path().join("registry.json");
    // 真实 registry.json 形态（Artifact serde：kind PascalCase）——
    // 本测试钉 load_registry 原样透传，fixture 不撒谎
    std::fs::write(
        &registry_path,
        r#"[{"id":"test-1","kind":"Skill","name":"test","status":"Draft"}]"#,
    )
    .unwrap();
    let reg = load_registry(tmp.path());
    assert_eq!(reg.len(), 1);
    assert_eq!(reg[0].get("id").and_then(|v| v.as_str()), Some("test-1"));
}

// -------------------------------------------------------------------------
// CFG-04：CLI 旧 default_forge_config / load_forge_config /
// save_forge_config（raw Value 写死 <forge>/forge.json，gateway 从不读取）
// 已删除，改用 nemesis_forge::config 的 typed load/save。typed 默认值、
// 解析失败回退、嵌套目录创建由 crates/nemesis-forge/src/config/tests.rs
// 钉死，不在 CLI 侧重复。
// -------------------------------------------------------------------------

#[test]
fn test_runtime_forge_config_path_fallback_without_parent() {
    // 无 parent（根路径）时回退自身，不 panic。
    let path = runtime_forge_config_path(std::path::Path::new("/"));
    assert!(path.ends_with("config.forge.json"));
}

// -------------------------------------------------------------------------
// load_registry edge cases
// -------------------------------------------------------------------------

#[test]
fn test_load_registry_invalid_json() {
    let tmp = tempfile::TempDir::new().unwrap();
    let registry_path = tmp.path().join("registry.json");
    std::fs::write(&registry_path, "invalid json").unwrap();
    let reg = load_registry(tmp.path());
    assert!(reg.is_empty());
}

#[test]
fn test_load_registry_empty_array() {
    let tmp = tempfile::TempDir::new().unwrap();
    let registry_path = tmp.path().join("registry.json");
    std::fs::write(&registry_path, "[]").unwrap();
    let reg = load_registry(tmp.path());
    assert!(reg.is_empty());
}

#[test]
fn test_load_registry_multiple_artifacts() {
    let tmp = tempfile::TempDir::new().unwrap();
    let registry_path = tmp.path().join("registry.json");
    // 真实 registry.json 形态（Artifact serde：kind PascalCase）
    let data = serde_json::json!([
        {"id": "a1", "kind": "Skill", "name": "skill1", "status": "Active", "version": "1.0"},
        {"id": "a2", "kind": "Script", "name": "script1", "status": "Draft", "version": "0.1"},
        {"id": "a3", "kind": "Mcp", "name": "mcp1", "status": "Active", "version": "2.0"}
    ]);
    std::fs::write(&registry_path, serde_json::to_string(&data).unwrap()).unwrap();
    let reg = load_registry(tmp.path());
    assert_eq!(reg.len(), 3);
    assert_eq!(reg[0].get("kind").and_then(|v| v.as_str()), Some("Skill"));
    assert_eq!(reg[1].get("kind").and_then(|v| v.as_str()), Some("Script"));
    assert_eq!(reg[2].get("kind").and_then(|v| v.as_str()), Some("Mcp"));
}

// -------------------------------------------------------------------------
// cmd_status (requires config file)
// -------------------------------------------------------------------------

#[test]
fn test_cmd_status_no_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    // Don't create config file, should report disabled
    cmd_status(&home, &cfg_path, &forge_dir).unwrap();
}

#[test]
fn test_cmd_status_with_forge_enabled() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({"forge": {"enabled": true}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();
    cmd_status(&home, &cfg_path, &forge_dir).unwrap();
}

#[test]
fn test_cmd_status_with_forge_disabled() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({"forge": {"enabled": false}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();
    cmd_status(&home, &cfg_path, &forge_dir).unwrap();
}

// -------------------------------------------------------------------------
// cmd_list tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_list_empty_registry() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    cmd_list(&forge_dir, "all").unwrap();
}

#[test]
fn test_cmd_list_with_registry_artifacts() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    // 真实 registry.json 形态：Artifact serde 序列化键 kind（值 PascalCase）
    let registry = serde_json::json!([
        {"id": "a1", "kind": "Skill", "name": "Test Skill", "version": "1.0", "status": "Active"},
        {"id": "a2", "kind": "Script", "name": "Test Script", "version": "0.5", "status": "Draft"}
    ]);
    std::fs::write(
        forge_dir.join("registry.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();
    cmd_list(&forge_dir, "all").unwrap();
}

#[test]
fn test_cmd_list_filter_by_type() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    let registry = serde_json::json!([
        {"id": "a1", "kind": "Skill", "name": "Test Skill", "version": "1.0", "status": "Active"},
        {"id": "a2", "kind": "Script", "name": "Test Script", "version": "0.5", "status": "Draft"}
    ]);
    std::fs::write(
        forge_dir.join("registry.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();
    // Filter by type "skill" - should only show skill artifacts
    // （修复 F 后：kind=Skill 与 --type skill 大小写不敏感命中，此前读
    // "type" 键恒失配恒「no artifacts matching」）
    cmd_list(&forge_dir, "skill").unwrap();
}

#[test]
fn test_cmd_list_filter_no_match() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    let registry = serde_json::json!([
        {"id": "a1", "kind": "Skill", "name": "Test Skill", "version": "1.0", "status": "Active"}
    ]);
    std::fs::write(
        forge_dir.join("registry.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();
    // Filter by non-existent type
    cmd_list(&forge_dir, "nonexistent").unwrap();
}

// kind_matches_filter（修复 F 回归钉）：--type 过滤与 serde kind 值
// （Skill/Script/Mcp）大小写不敏感匹配
#[test]
fn test_kind_matches_filter_arms() {
    assert!(kind_matches_filter(Some("Skill"), "all"));
    assert!(kind_matches_filter(Some("Script"), "all"));
    // all 短路同样大小写不敏感（修复 H：--type ALL 与 --type all 语义一致）
    assert!(kind_matches_filter(Some("Skill"), "ALL"));
    assert!(kind_matches_filter(None, "All"));
    assert!(!kind_matches_filter(Some("Skill"), "script"));
    // 小写参数命中 PascalCase serde 值
    assert!(kind_matches_filter(Some("Skill"), "skill"));
    assert!(kind_matches_filter(Some("Mcp"), "mcp"));
    // 大小写变体互认
    assert!(kind_matches_filter(Some("SKILL"), "Skill"));
    assert!(kind_matches_filter(Some("Skill"), "SKILL"));
    // 不同 kind 不命中
    assert!(!kind_matches_filter(Some("Skill"), "script"));
    // kind 缺失（畸形条目）除 all 外恒不命中
    assert!(!kind_matches_filter(None, "skill"));
    assert!(kind_matches_filter(None, "all"));
}

// -------------------------------------------------------------------------
// cmd_evaluate tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_evaluate_found() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    let registry = serde_json::json!([
        {"id": "art-1", "kind": "Skill", "name": "Test Skill", "version": "1.0", "status": "Active", "success_rate": 0.95, "usage_count": 42}
    ]);
    std::fs::write(
        forge_dir.join("registry.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();
    cmd_evaluate(&forge_dir, "art-1").unwrap();
}

#[test]
fn test_cmd_evaluate_not_found() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    let registry = serde_json::json!([
        {"id": "art-1", "kind": "Skill", "name": "Test Skill"}
    ]);
    std::fs::write(
        forge_dir.join("registry.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();
    cmd_evaluate(&forge_dir, "nonexistent-id").unwrap();
}

// -------------------------------------------------------------------------
// cmd_learning_status tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_learning_status_defaults() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    cmd_learning_status(&forge_dir).unwrap();
}

#[test]
fn test_cmd_learning_status_custom_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("workspace").join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    // CFG-04：typed 权威定义——自定义 learning.enabled 写 config.forge.json。
    let mut cfg = nemesis_forge::config::ForgeConfig::default();
    cfg.learning.enabled = true;
    nemesis_forge::config::save_forge_config(&runtime_forge_config_path(&forge_dir), &cfg).unwrap();
    cmd_learning_status(&forge_dir).unwrap();
}

// -------------------------------------------------------------------------
// cmd_enable tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_enable_creates_directories() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    cmd_enable(&cfg_path, &forge_dir).unwrap();

    // Check all 7 + prompts directories were created
    for d in &[
        "experiences",
        "reflections",
        "skills",
        "scripts",
        "mcp",
        "traces",
        "learning",
    ] {
        assert!(forge_dir.join(d).exists(), "Directory '{}' should exist", d);
    }
    assert!(forge_dir.join("prompts").exists());
    // CFG-04：runtime 真相源 config.forge.json（gateway 同源）。
    assert!(runtime_forge_config_path(&forge_dir).exists());
    assert!(forge_dir.join("registry.json").exists());
}

#[test]
fn test_cmd_enable_preserves_existing_forge_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({"forge": {"some_field": "preserved"}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    cmd_enable(&cfg_path, &forge_dir).unwrap();

    let loaded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        loaded
            .get("forge")
            .and_then(|f| f.get("enabled"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        loaded
            .get("forge")
            .and_then(|f| f.get("some_field"))
            .and_then(|v| v.as_str()),
        Some("preserved")
    );
}

// -------------------------------------------------------------------------
// cmd_disable tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_disable_sets_false() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("workspace").join("forge");
    let cfg_path = tmp.path().join("config.json");
    let cfg = serde_json::json!({"forge": {"enabled": true, "some_field": "kept"}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    cmd_disable(&cfg_path, &forge_dir).unwrap();

    let loaded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        loaded
            .get("forge")
            .and_then(|f| f.get("enabled"))
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        loaded
            .get("forge")
            .and_then(|f| f.get("some_field"))
            .and_then(|v| v.as_str()),
        Some("kept")
    );
}

// BUG-20261228-089 探针：主 config.json 的 forge 段非对象时 cmd_enable /
// cmd_disable 此前静默跳过主写并照常打印「enabled/disabled」——总闸假成功
// （enable 后 `forge status` / `forge reflect` 仍读到未启用，提示用户再跑
// enable = 死循环）。null 升格写入；标量/数组/顶层非对象 loud 拒且无任何
// 副作用（主写被拒不得只翻 side-file、不得继续建档）。

#[test]
fn test_cmd_enable_disable_null_forge_section_upgrades() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(&cfg_path, r#"{"agents": {"max_turns": 3}, "forge": null}"#).unwrap();

    cmd_enable(&cfg_path, &forge_dir).unwrap();
    let loaded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(loaded["forge"]["enabled"], true, "null 段必须升格落键");
    assert_eq!(loaded["agents"]["max_turns"], 3, "顶层 sibling 保留");

    cmd_disable(&cfg_path, &forge_dir).unwrap();
    let loaded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(loaded["forge"]["enabled"], false, "关门方向同样落盘");
    assert_eq!(loaded["agents"]["max_turns"], 3, "顶层 sibling 保留");
}

#[test]
fn test_cmd_enable_disable_non_object_shapes_loud_reject_no_side_effects() {
    // (config.json 原文, enable?, 错误自述必须包含的片段)
    let cases: [(&str, bool, &str); 4] = [
        (r#"{"forge": false}"#, true, "forge 段"),
        (r#"{"forge": []}"#, true, "forge 段"),
        (r#"{"forge": true}"#, false, "forge 段"),
        (r#"[1]"#, true, "顶层"),
    ];
    for (original, enable, needle) in cases {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().join(".nemesisbot");
        let cfg_path = home.join("config.json");
        let forge_dir = home.join("workspace").join("forge");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(&cfg_path, original).unwrap();

        let err = if enable {
            cmd_enable(&cfg_path, &forge_dir)
        } else {
            cmd_disable(&cfg_path, &forge_dir)
        }
        .expect_err("非对象形状必须 Err 而非静默假成功");
        assert!(
            format!("{err:#}").contains(needle),
            "自述拒绝原因（enable={enable}，原文 {original}）: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            original,
            "拒绝不改写"
        );
        assert!(
            !runtime_forge_config_path(&forge_dir).exists(),
            "主写被拒不得只翻 side-file"
        );
        assert!(
            !forge_dir.join("experiences").exists(),
            "主写被拒不得继续建档"
        );
    }
}

/// 真实生产者链：typed load+save 对缺段工作区落盘即 `"forge": null`，此后
/// `forge enable` 不得假成功（打印 enabled 而读侧仍判未启用）。
#[test]
fn test_cmd_enable_after_typed_save_of_config_lacking_forge_section() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        &cfg_path,
        r#"{"agents": {"defaults": {"max_tool_iterations": 77}}}"#,
    )
    .unwrap();
    let mut cfg = nemesis_config::load_config(&cfg_path).unwrap();
    assert!(cfg.forge.is_none(), "前置：存量工作区无 forge 段");
    nemesis_config::save_config(&cfg_path, &mut cfg).unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(
        raw.get("forge").is_some_and(|f| f.is_null()),
        "前置：typed save 对缺段配置写出 forge:null（实际: {}）",
        raw["forge"]
    );
    assert_eq!(
        raw["agents"]["defaults"]["max_tool_iterations"], 77,
        "前置：typed 字段兄弟键经 typed save 在位"
    );

    cmd_enable(&cfg_path, &forge_dir).unwrap();
    let loaded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(loaded["forge"]["enabled"], true, "null 段必须升格落键");
    assert_eq!(
        loaded["agents"]["defaults"]["max_tool_iterations"], 77,
        "顶层 sibling 保留"
    );
    // 读侧（`forge status` / `forge reflect` 同源判定）必须看到已启用。
    let readable = nemesis_utils::fsutil::read_config_string(&cfg_path)
        .ok()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok());
    assert!(
        nemesis_config::resolve_forge_enabled_raw(readable.as_ref()),
        "读侧仍判未启用 = enable 假成功死循环"
    );
}

// BUG-20261205-021：enable/disable 必须同步 config.forge.json 的 `enabled`
// 键（WSAPI forge.config_save 同契约）——此前 CLI 只写 config.json，enable
// 新建的 side-file 还是 default 的 enabled=false，forge.config_get / 最小
// 装配路径读到假关态。

#[test]
fn test_cmd_enable_syncs_side_file_enabled_true() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    // side-file 缺席 → enable 建档且 enabled=true（修复前 = default false）。
    cmd_enable(&cfg_path, &forge_dir).unwrap();

    let side = nemesis_forge::config::load_forge_config(&runtime_forge_config_path(&forge_dir));
    assert!(
        side.enabled,
        "enable 新建的 side-file 必须是 enabled=true（修复前 default false）"
    );
}

#[test]
fn test_cmd_enable_preserves_side_file_fields_sets_true() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    // side-file 已在（enabled=false + 自定义 learning 键）→ enable 只翻转
    // enabled，其余字段保留。
    let mut existing = nemesis_forge::config::ForgeConfig::default();
    existing.enabled = false;
    existing.learning.enabled = true;
    let side_path = runtime_forge_config_path(&forge_dir);
    nemesis_forge::config::save_forge_config(&side_path, &existing).unwrap();

    cmd_enable(&cfg_path, &forge_dir).unwrap();

    let side = nemesis_forge::config::load_forge_config(&side_path);
    assert!(side.enabled, "enable 翻转 side-file enabled");
    assert!(
        side.learning.enabled,
        "side-file 其余字段（learning.enabled）保留不被重置"
    );
}

#[test]
fn test_cmd_disable_syncs_side_file_enabled_false() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({"forge": {"enabled": true}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    // side-file 已在且 enabled=true → disable 同步翻转 false。
    let mut existing = nemesis_forge::config::ForgeConfig::default();
    existing.enabled = true;
    let side_path = runtime_forge_config_path(&forge_dir);
    nemesis_forge::config::save_forge_config(&side_path, &existing).unwrap();

    cmd_disable(&cfg_path, &forge_dir).unwrap();

    let side = nemesis_forge::config::load_forge_config(&side_path);
    assert!(!side.enabled, "disable 同步翻转 side-file enabled=false");
    // config.json 总闸同样翻转
    let loaded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        loaded
            .get("forge")
            .and_then(|f| f.get("enabled"))
            .and_then(|v| v.as_bool()),
        Some(false)
    );
}

// -------------------------------------------------------------------------
// cmd_learning_enable / cmd_learning_disable tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_learning_enable() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("workspace").join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();

    cmd_learning_enable(&forge_dir).unwrap();

    let loaded = nemesis_forge::config::load_forge_config(&runtime_forge_config_path(&forge_dir));
    assert!(loaded.learning.enabled);
    // Should also auto-enable trace collection
    assert!(loaded.trace.enabled);
}

#[test]
fn test_cmd_learning_disable() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("workspace").join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    let mut cfg = nemesis_forge::config::ForgeConfig::default();
    cfg.learning.enabled = true;
    nemesis_forge::config::save_forge_config(&runtime_forge_config_path(&forge_dir), &cfg).unwrap();

    cmd_learning_disable(&forge_dir).unwrap();

    let loaded = nemesis_forge::config::load_forge_config(&runtime_forge_config_path(&forge_dir));
    assert!(!loaded.learning.enabled);
}

// -------------------------------------------------------------------------
// cmd_learning_history tests
// -------------------------------------------------------------------------

/// 播种一条 LearningCycle 到 CycleStore 真相源布局
///（learning/YYYYMM/YYYYMMDD.jsonl，同 pipeline append 形态）。
fn seed_cycle(forge_dir: &std::path::Path, started_at: &str, patterns: u32, actions: u32) {
    let date = started_at[..10].replace('-', "");
    let path = forge_dir
        .join("learning")
        .join(&date[..6])
        .join(format!("{date}.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let line = serde_json::json!({
        "id": format!("cycle-{}", started_at),
        "started_at": started_at,
        "completed_at": started_at,
        "patterns_found": patterns,
        "actions_taken": actions,
        "status": "Completed",
    });
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(f, "{line}").unwrap();
}

#[test]
fn test_cmd_learning_history_no_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    cmd_learning_history(&forge_dir, 10).unwrap();
}

#[test]
fn test_cmd_learning_history_with_entries() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    // 播种顺序故意乱序（02 文件先写、01 文件后写）——真相源读取必须
    // 按 started_at 升序返回（幻影路径根修 + 排序纪律）。
    seed_cycle(&forge_dir, "2026-01-02T00:00:00Z", 8, 6);
    seed_cycle(&forge_dir, "2026-01-01T00:00:00Z", 5, 3);

    cmd_learning_history(&forge_dir, 10).unwrap();

    // 断言读取面（旧实现读幻影 learning_cycles.jsonl → 这里必空 → 红）。
    let cycles = learning_history_cycles(&forge_dir).unwrap();
    assert_eq!(cycles.len(), 2);
    assert_eq!(cycles[0].started_at, "2026-01-01T00:00:00Z");
    assert_eq!(cycles[1].started_at, "2026-01-02T00:00:00Z");
    assert_eq!(cycles[0].patterns_found, 5);
    assert_eq!(cycles[1].actions_taken, 6);
}

#[test]
fn test_cmd_learning_history_cross_offset_ordering() {
    // BUG-20261118-167 回归锁：started_at 产自 `to_rfc3339()`（带本地
    // offset），跨 DST 切换 / 系统时区变更后同批数据混存不同 offset 形态
    // ——裸字符串字典序按钟面数字排与真实时刻序不一致，CLI learning
    // history 列表乱序（同族先例 BUG-20261118-140 cycle_store
    // load_latest_cycle）。构造字面序与时刻序分歧的输入：
    // A = "2026-01-02T09:00:00+09:00" = 00:00Z（真实较早）
    // B = "2026-01-02T08:30:00+08:00" = 00:30Z（真实较晚）
    // 字面序 08:30 < 09:00 会把 B 排前；解析后按 UTC 时刻 A 必须在前。
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    seed_cycle(&forge_dir, "2026-01-02T09:00:00+09:00", 1, 1);
    seed_cycle(&forge_dir, "2026-01-02T08:30:00+08:00", 2, 2);

    let cycles = learning_history_cycles(&forge_dir).unwrap();
    assert_eq!(cycles.len(), 2);
    assert_eq!(
        cycles[0].started_at, "2026-01-02T09:00:00+09:00",
        "00:00Z 早于 00:30Z——解析序必须压过字面序"
    );
    assert_eq!(cycles[0].patterns_found, 1);
    assert_eq!(cycles[1].started_at, "2026-01-02T08:30:00+08:00");
    assert_eq!(cycles[1].patterns_found, 2);
}

// -------------------------------------------------------------------------
// cmd_reflect edge cases (non-runtime parts)
// -------------------------------------------------------------------------

#[test]
fn test_cmd_reflect_forge_not_enabled() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({"forge": {"enabled": false}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    // Should print "not enabled" and return Ok
    // This doesn't need tokio runtime since it returns early
    cmd_reflect(&home, &cfg_path, &forge_dir).unwrap();
}

#[test]
fn test_cmd_reflect_forge_dir_not_exists() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({"forge": {"enabled": true}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();
    // forge_dir doesn't exist - must bail（BUG-20261205-059：自称 Error 却
    // Ok 假成功，改 bail 后退码非零）
    let err = cmd_reflect(&home, &cfg_path, &forge_dir).unwrap_err();
    assert!(err.to_string().contains("not initialized"), "{err}");
}

// -------------------------------------------------------------------------
// Additional forge tests for coverage
// -------------------------------------------------------------------------

#[test]
fn test_cmd_enable_no_existing_config_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    // Don't create config file - cmd_enable only writes if config exists
    std::fs::create_dir_all(&home).unwrap();

    cmd_enable(&cfg_path, &forge_dir).unwrap();

    // Directories should still be created
    assert!(forge_dir.join("experiences").exists());
    // CFG-04：runtime 真相源 config.forge.json。
    assert!(runtime_forge_config_path(&forge_dir).exists());
    assert!(forge_dir.join("registry.json").exists());
}

#[test]
fn test_cmd_disable_no_config_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let forge_dir = tmp.path().join("workspace").join("forge");
    // Don't create config file - config.json 臂是 no-op；side-file 同步照走
    // （BUG-20261205-021：建 default+false 档）。
    cmd_disable(&cfg_path, &forge_dir).unwrap();
}

#[test]
fn test_cmd_status_with_forge_directories() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({"forge": {"enabled": true}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    // Create some forge directories with content
    std::fs::create_dir_all(forge_dir.join("experiences")).unwrap();
    std::fs::write(forge_dir.join("experiences").join("exp1.json"), "{}").unwrap();
    std::fs::create_dir_all(forge_dir.join("reflections")).unwrap();

    cmd_status(&home, &cfg_path, &forge_dir).unwrap();
}

#[test]
fn test_cmd_status_with_registry_artifacts_and_types() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    let forge_dir = home.join("workspace").join("forge");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&forge_dir).unwrap();
    let cfg = serde_json::json!({"forge": {"enabled": true}});
    std::fs::write(&cfg_path, serde_json::to_string(&cfg).unwrap()).unwrap();

    // Create registry with various types and statuses（真实 serde 形态：
    // kind PascalCase + status PascalCase）
    let registry = serde_json::json!([
        {"id": "a1", "kind": "Skill", "status": "Active"},
        {"id": "a2", "kind": "Skill", "status": "Draft"},
        {"id": "a3", "kind": "Script", "status": "Active"},
        {"id": "a4", "kind": "Mcp", "status": "Deprecated"}
    ]);
    std::fs::write(
        forge_dir.join("registry.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();

    cmd_status(&home, &cfg_path, &forge_dir).unwrap();
}

#[test]
fn test_cmd_evaluate_with_score_and_usage() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();
    let registry = serde_json::json!([
        {"id": "eval-1", "kind": "Skill", "name": "Scored Skill", "version": "2.0", "status": "Active", "success_rate": 0.85, "usage_count": 150}
    ]);
    std::fs::write(
        forge_dir.join("registry.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();
    cmd_evaluate(&forge_dir, "eval-1").unwrap();
}

#[test]
fn test_cmd_list_fallback_directory_scan() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    // Don't create registry.json - should fall back to directory scan
    std::fs::create_dir_all(forge_dir.join("skills")).unwrap();
    std::fs::write(forge_dir.join("skills").join("skill1.json"), "{}").unwrap();
    std::fs::create_dir_all(forge_dir.join("scripts")).unwrap();
    // scripts dir is empty

    cmd_list(&forge_dir, "all").unwrap();
}

#[test]
fn test_cmd_list_fallback_specific_type() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    // No registry, scan specific type directory
    std::fs::create_dir_all(forge_dir.join("mcp")).unwrap();
    std::fs::write(forge_dir.join("mcp").join("server1.json"), "{}").unwrap();

    cmd_list(&forge_dir, "mcp").unwrap();
}

#[test]
fn test_cmd_learning_history_with_limit() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();

    // 5 条（跨两日两文件），limit=2 取最新 2 条。
    for i in 0..5 {
        seed_cycle(
            &forge_dir,
            &format!("2026-01-0{}T00:00:00Z", i + 1),
            i,
            i * 2,
        );
    }

    cmd_learning_history(&forge_dir, 2).unwrap();

    let cycles = learning_history_cycles(&forge_dir).unwrap();
    assert_eq!(cycles.len(), 5);
    // limit 语义 = 升序全量取尾：最新两条是 01-05、01-04。
    assert_eq!(cycles.last().unwrap().started_at, "2026-01-05T00:00:00Z");
    assert_eq!(cycles[cycles.len() - 2].started_at, "2026-01-04T00:00:00Z");
}

#[test]
fn test_cmd_learning_history_invalid_jsonl_line() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();

    // 合法行（走 seed_cycle）+ 追加一条非法行：非法行被读取面静默跳过，
    // 合法行照常返回（与 cycle_store read_cycles 容错语义一致）。
    seed_cycle(&forge_dir, "2026-01-01T00:00:00Z", 1, 1);
    seed_cycle(&forge_dir, "2026-01-02T00:00:00Z", 2, 2);
    {
        use std::io::Write as _;
        let date = "20260102";
        let path = forge_dir
            .join("learning")
            .join("202601")
            .join(format!("{date}.jsonl"));
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        writeln!(f, "not-json-line").unwrap();
    }

    cmd_learning_history(&forge_dir, 10).unwrap();

    let cycles = learning_history_cycles(&forge_dir).unwrap();
    assert_eq!(cycles.len(), 2, "invalid line must be skipped, valid kept");
}

#[test]
fn test_learning_enable_creates_directories() {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(&forge_dir).unwrap();

    cmd_learning_enable(&forge_dir).unwrap();

    assert!(forge_dir.join("learning").exists());
    assert!(forge_dir.join("traces").exists());
}

#[test]
fn test_forge_config_round_trip_preserves_custom_values() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mut cfg = nemesis_forge::config::ForgeConfig::default();
    cfg.learning.enabled = true;
    cfg.collection.max_experiences = 7777;
    let cfg_path = tmp.path().join("config.forge.json");
    nemesis_forge::config::save_forge_config(&cfg_path, &cfg).unwrap();

    let loaded = nemesis_forge::config::load_forge_config(&cfg_path);
    assert!(loaded.learning.enabled);
    assert_eq!(loaded.collection.max_experiences, 7777);
}

// ===========================================================================
// （coverage-95 goal）：cmd_* 命令体 + run() dispatch 全链路。
// 全部经 env home（NEMESISBOT_HOME → tempdir）走 run()，覆盖 dispatch
// （909-935）与各命令的成功/错误臂；cmd_reflect/cmd_export 内部用
// block_in_place，必须显式 multi_thread flavor（plain #[tokio::test] 是
// current_thread，block_in_place 直接 panic "can call blocking only when
// running on the multi-threaded runtime"，tokio 1.52.1 探针实证）。
// ===========================================================================

// 整 mod Windows 形态（10/10 测试 + 专属 helper 全走 Windows CLI 进程边界）。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod r7_cmd_paths {
    use super::*;

    fn env_home() -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".nemesisbot");
        std::fs::create_dir_all(&home).unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        (tmp, home)
    }

    fn clear_env() {
        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
    }

    fn write_config(home: &std::path::Path, forge_enabled: Option<bool>) {
        let mut cfg = serde_json::json!({"version": "1.0", "default_model": "m"});
        if let Some(b) = forge_enabled {
            cfg["forge"] = serde_json::json!({"enabled": b, "collect_interval_sec": 60});
        }
        std::fs::write(
            home.join("config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
    }

    fn seed_experiences(forge_dir: &std::path::Path) {
        // cmd_reflect 读 canonical flat store（
        // experiences/experiences.jsonl，与 Collector 持久化/网关反思循环
        // 同源）；旧聚合月度文件不再是 CLI 反思输入。
        let rows = [
            serde_json::json!({
                "experience": {
                    "id": "r7e1", "tool_name": "read_file",
                    "input_summary": "read config.json", "output_summary": "ok",
                    "success": true, "duration_ms": 12,
                    "timestamp": "2026-08-27T00:00:00+08:00",
                    "session_key": "r7:session"
                },
                "dedup_hash": "r7hash1"
            }),
            serde_json::json!({
                "experience": {
                    "id": "r7e2", "tool_name": "exec",
                    "input_summary": "run build", "output_summary": "failed",
                    "success": false, "duration_ms": 340,
                    "timestamp": "2026-08-27T01:00:00+08:00",
                    "session_key": "r7:session"
                },
                "dedup_hash": "r7hash2"
            }),
        ];
        let dir = forge_dir.join("experiences");
        std::fs::create_dir_all(&dir).unwrap();
        let body: String = rows
            .iter()
            .map(|r| serde_json::to_string(r).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.join("experiences.jsonl"), body + "\n").unwrap();
    }

    fn seed_registry(forge_dir: &std::path::Path) {
        std::fs::create_dir_all(forge_dir).unwrap();
        // status 必须 PascalCase：ArtifactStatus 无 rename_all，serde 反序列化
        // 只认 `Draft`/`Active`/…（首版小写 "active" 被 registry.load 拒收）。
        // Artifact 无 serde(default)：id/name/kind/version/status/content/
        // tool_signature/created_at/updated_at/usage_count/last_degraded_at/
        // consecutive_observing_rounds 全必填（success_rate 除外）。
        let artifacts = serde_json::json!([
            {"id": "r7a1", "type": "tool", "name": "读文件优化", "kind": "Skill",
             "version": "1", "status": "Active", "content": "# skill",
             "tool_signature": [], "created_at": "2026-08-27T00:00:00Z",
             "updated_at": "2026-08-27T00:00:00Z", "usage_count": 3,
             "success_rate": 0.9, "last_degraded_at": null,
             "consecutive_observing_rounds": 0},
            {"id": "r7a2", "type": "skill", "name": "技能甲", "kind": "Skill",
             "version": "2", "status": "Draft", "content": "# draft",
             "tool_signature": [], "created_at": "2026-08-27T00:00:00Z",
             "updated_at": "2026-08-27T00:00:00Z", "usage_count": 1,
             "success_rate": 0.0, "last_degraded_at": null,
             "consecutive_observing_rounds": 0}
        ]);
        std::fs::write(
            forge_dir.join("registry.json"),
            serde_json::to_string(&artifacts).unwrap(),
        )
        .unwrap();
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn run_status_without_config_prints_disabled() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_tmp, home) = env_home();
        let r = run(ForgeAction::Status, false);
        clear_env();
        r.expect("status on fresh home ok");
        assert!(
            !home.join("config.json").exists(),
            "status must not create config"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn run_status_enabled_with_registry_prints_type_counts() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_tmp, home) = env_home();
        write_config(&home, Some(true));
        let forge_dir = home.join("workspace").join("forge");
        std::fs::create_dir_all(forge_dir.join("experiences")).unwrap();
        seed_registry(&forge_dir);
        // runtime config 存在 → “Config: <path>” 臂；experiences 目录有 1 个
        // 非目录 entry（202608 子目录）→ count>0。
        std::fs::create_dir_all(&forge_dir).unwrap();
        nemesis_forge::config::save_forge_config(
            &runtime_forge_config_path(&forge_dir),
            &nemesis_forge::config::ForgeConfig::default(),
        )
        .unwrap();
        let r = run(ForgeAction::Status, false);
        clear_env();
        r.expect("status with registry ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn run_enable_creates_dirs_and_config_then_disable_flips_flag() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_tmp, home) = env_home();
        // 无 forge 键 → 插入 {"forge":{"enabled":true}} 臂。
        write_config(&home, None);
        run(ForgeAction::Enable, false).expect("enable ok");
        let forge_dir = home.join("workspace").join("forge");
        for d in [
            "experiences",
            "reflections",
            "skills",
            "scripts",
            "mcp",
            "traces",
            "learning",
            "prompts",
        ] {
            assert!(forge_dir.join(d).is_dir(), "enable must create {d}");
        }
        // CFG-04：runtime 真相源 config.forge.json。
        assert!(runtime_forge_config_path(&forge_dir).exists());
        assert!(forge_dir.join("registry.json").exists());
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg["forge"]["enabled"], true);

        // 已有 forge 对象 → 只改 enabled=false。注意：本测试的 config 是
        // Enable 时从「无 forge 键」臂新建的（只含 enabled），sibling 保留
        // 语义由下一个测试（已有 forge 对象）钉住。
        run(ForgeAction::Disable, false).expect("disable ok");
        let cfg2: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg2["forge"]["enabled"], false);
        clear_env();
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn run_enable_on_existing_forge_object_preserves_fields() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_tmp, home) = env_home();
        write_config(&home, Some(false));
        run(ForgeAction::Enable, false).expect("enable with existing forge obj ok");
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg["forge"]["enabled"], true);
        assert_eq!(cfg["forge"]["collect_interval_sec"], 60);

        // disable 同样保留 sibling 字段（337-343 臂）。
        run(ForgeAction::Disable, false).expect("disable with existing forge obj ok");
        let cfg2: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg2["forge"]["enabled"], false);
        assert_eq!(
            cfg2["forge"]["collect_interval_sec"], 60,
            "disable must preserve sibling fields"
        );
        clear_env();
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_reflect_guard_arms_disabled_and_uninitialized_and_empty() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 臂 1：config 存在但 forge.enabled=false → 提示先 enable。
        let (_t1, h1) = env_home();
        write_config(&h1, Some(false));
        let r1 = run(ForgeAction::Reflect, false);
        clear_env();

        // 臂 2：enabled=true 但 forge 目录不存在。
        let (_t2, h2) = env_home();
        write_config(&h2, Some(true));
        let r2 = run(ForgeAction::Reflect, false);
        clear_env();

        // 臂 3：目录在但 experiences 空（0 文件）。
        let (_t3, h3) = env_home();
        write_config(&h3, Some(true));
        let forge_dir = h3.join("workspace").join("forge");
        std::fs::create_dir_all(forge_dir.join("experiences")).unwrap();
        let r3 = run(ForgeAction::Reflect, false);
        clear_env();

        r1.expect("reflect disabled-guard returns Ok");
        // BUG-20261205-059：uninitialized 守卫臂自称 Error，改 bail 后必须 Err。
        let e2 = r2.expect_err("reflect uninitialized-guard must bail");
        assert!(e2.to_string().contains("not initialized"), "{e2}");
        r3.expect("reflect empty-experiences returns Ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_reflect_full_path_produces_report() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_tmp, home) = env_home();
        write_config(&home, Some(true));
        let forge_dir = home.join("workspace").join("forge");
        seed_experiences(&forge_dir);
        let r = run(ForgeAction::Reflect, false);
        clear_env();
        r.expect("reflect with seeded experiences ok");
        // 报告写入 reflections 目录（write_report 成功臂）。
        let reflect_dir = forge_dir.join("reflections");
        let has_report = std::fs::read_dir(&reflect_dir)
            .map(|rd| rd.filter_map(|e| e.ok()).count() > 0)
            .unwrap_or(false);
        assert!(
            has_report,
            "reflection report must be written to {:?}",
            reflect_dir
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn run_list_registry_filter_and_fallback_scan_arms() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_tmp, home) = env_home();
        let forge_dir = home.join("workspace").join("forge");
        seed_registry(&forge_dir);
        // registry 非空 + all → 明细打印臂。
        let r1 = run(
            ForgeAction::List {
                r#type: "all".into(),
            },
            false,
        );
        // registry 非空 + 类型过滤命中。
        let r2 = run(
            ForgeAction::List {
                r#type: "skill".into(),
            },
            false,
        );
        // registry 非空 + 类型过滤无命中 → “(no artifacts matching type)” 臂。
        let r3 = run(
            ForgeAction::List {
                r#type: "mcp".into(),
            },
            false,
        );
        clear_env();
        r1.expect("list all ok");
        r2.expect("list skill ok");
        r3.expect("list no-match type ok");

        // registry 为空 → 目录扫描 fallback 臂。
        let (_t2, h2) = env_home();
        let fd2 = h2.join("workspace").join("forge");
        std::fs::create_dir_all(fd2.join("skills")).unwrap();
        std::fs::write(fd2.join("skills").join("s.md"), "x").unwrap();
        let r4 = run(
            ForgeAction::List {
                r#type: "all".into(),
            },
            false,
        );
        let r5 = run(
            ForgeAction::List {
                r#type: "scripts".into(),
            },
            false,
        );
        clear_env();
        r4.expect("list fallback scan all ok");
        r5.expect("list fallback scan single missing dir ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn run_evaluate_found_and_not_found() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_tmp, home) = env_home();
        let forge_dir = home.join("workspace").join("forge");
        seed_registry(&forge_dir);
        let ok = run(ForgeAction::Evaluate { id: "r7a1".into() }, false);
        let missing = run(ForgeAction::Evaluate { id: "zzz".into() }, false);
        clear_env();
        ok.expect("evaluate found ok");
        missing.expect("evaluate not-found still Ok (prints message)");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_export_guard_and_specific_artifact() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 守卫臂：forge 目录不存在。
        let (_t1, _h1) = env_home();
        let r1 = run(
            ForgeAction::Export {
                id: None,
                output: None,
                all: false,
            },
            false,
        );
        clear_env();

        // 空 registry 臂。
        let (_t2, h2) = env_home();
        let fd2 = h2.join("workspace").join("forge");
        std::fs::create_dir_all(&fd2).unwrap();
        std::fs::write(fd2.join("registry.json"), "[]").unwrap();
        let r2 = run(
            ForgeAction::Export {
                id: None,
                output: None,
                all: false,
            },
            false,
        );
        clear_env();

        // 指定 id 找不到 → 提示 not found。
        let (_t3, h3) = env_home();
        let fd3 = h3.join("workspace").join("forge");
        seed_registry(&fd3);
        let r3 = run(
            ForgeAction::Export {
                id: Some("zzz".into()),
                output: None,
                all: false,
            },
            false,
        );
        clear_env();

        // 指定 id 命中 → 真导出到 exports/。
        let (_t4, h4) = env_home();
        let fd4 = h4.join("workspace").join("forge");
        seed_registry(&fd4);
        let r4 = run(
            ForgeAction::Export {
                id: Some("r7a1".into()),
                output: None,
                all: false,
            },
            false,
        );
        clear_env();

        r1.expect("export uninitialized returns Ok");
        r2.expect("export empty registry returns Ok");
        r3.expect("export unknown id returns Ok");
        r4.expect("export specific artifact ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn run_learning_lifecycle_and_history() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_tmp, home) = env_home();
        let forge_dir = home.join("workspace").join("forge");
        // status：默认配置（无 config.forge.json）→ typed load 回默认值展示。
        run(ForgeAction::Learning { action: None }, false).expect("learning status (bare) ok");
        run(
            ForgeAction::Learning {
                action: Some(LearningAction::Status),
            },
            false,
        )
        .expect("learning status ok");

        // enable → config.forge.json 落盘 learning.enabled=true + 目录创建。
        run(
            ForgeAction::Learning {
                action: Some(LearningAction::Enable),
            },
            false,
        )
        .expect("learning enable ok");
        let cfg: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(runtime_forge_config_path(&forge_dir)).unwrap(),
        )
        .unwrap();
        assert_eq!(cfg["learning"]["enabled"], true);
        assert_eq!(
            cfg["trace"]["enabled"], true,
            "auto-enable trace collection"
        );
        assert!(forge_dir.join("learning").is_dir());

        // history：无 cycles 文件 → “No learning history”。
        run(
            ForgeAction::Learning {
                action: Some(LearningAction::History { limit: 5 }),
            },
            false,
        )
        .expect("learning history (no file) ok");

        // 播种 cycles（真相源月目录形态；含合法行 + 追加坏行 + 空行）→
        // 读取解析打印臂（幻影 learning_cycles.jsonl 路径退役）。
        seed_cycle(&forge_dir, "2026-08-27T01:00:00+08:00", 2, 1);
        {
            use std::io::Write as _;
            let path = forge_dir
                .join("learning")
                .join("202608")
                .join("20260827.jsonl");
            let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            writeln!(f, "\nnot-json-line").unwrap();
        }
        assert_eq!(
            learning_history_cycles(&forge_dir).unwrap().len(),
            1,
            "invalid lines skipped"
        );
        run(
            ForgeAction::Learning {
                action: Some(LearningAction::History { limit: 10 }),
            },
            false,
        )
        .expect("learning history with cycles ok");

        // disable → learning_enabled=false。
        run(
            ForgeAction::Learning {
                action: Some(LearningAction::Disable),
            },
            false,
        )
        .expect("learning disable ok");
        let cfg2: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(runtime_forge_config_path(&forge_dir)).unwrap(),
        )
        .unwrap();
        assert_eq!(cfg2["learning"]["enabled"], false);
        clear_env();
    }
}

// ===========================================================================
// wave_b（coverage 补测）：miss 行清零补洞。与 r7_cmd_paths 平级，
// 看不到其私有 helper，下列 env/config/registry 工具为本模块复制版（语义一致
// 并加 prev-value 恢复）。涉及 cmd_reflect/cmd_export（内部 block_in_place）
// 的用例一律 multi_thread flavor，理由见上方 r7 头注释（current_thread 直接
// panic）。
//
// 目标行（forge.rs）与本模块的对应关系：
//  - 106-110 save_forge_config 的 fs::write ?——把 forge.json 预建成【目录】
//    （load_forge_config 读目录失败静默回默认值，save 时 write 打不开目录 =>
//    Err 冒泡）→ wave_b_learning_enable_fails_when_forge_json_unwritable；
//  - 341-343 cmd_disable 的「config 无 forge 键」插入臂（r7 两测都走已有的
//    forge 对象臂）→ wave_b_disable_inserts_forge_key_when_missing；
//  - 384-386 experiences 子目录缺席 => exp_count=0 早退提示 →
//    wave_b_reflect_without_experiences_subdir_returns_hint；
//  - 434-437 read_aggregated Err 臂——该路径退役（cmd_reflect
//    只读 flat store）；对应用例已改钉现行为
//    wave_b_reflect_monthly_layout_junk_does_not_block_flat_store；
//  - 440-443 Ok 但空聚合早退臂——月目录存在且无任何.jsonl →
//    wave_b_reflect_empty_aggregation_stops_early；
//  - 459-461 write_report Err 警告臂——把 reflections 预建成普通【文件】逼
//    create_dir_all 失败（Reflector 继续打印统计，仅告警）→
//    wave_b_reflect_warns_when_report_target_is_a_file；
//  - 489-500 low_success 打印臂——threshold 反映的是【记录条数】口径：
//    Reflector 按 experience 条目计数（reflector.rs:582-583 entry.0 +=
// 1/记录）而非聚合行的 count 字段，故需 3 条独立记录全败才触发（这解释了
//    r7 两条聚合行不达标为何此块漏测）→
//    wave_b_reflect_reports_low_success_patterns；
//  - 695-718 导出全量双态：Draft-only => count=0 + 「--all」提示（706-710）；
//    Active => count>0 + Exported 行（711-717）；all:false/all:true 两种头
//    都打一遍（695-699）→ wave_b_export_draft_only_hints_all_flag /
//    wave_b_export_active_artifacts_report_count；
//  - 794-801 learning 明细块关闭沿——forge.json 无 learning 键整块跳过 →
//    wave_b_learning_status_skips_details_without_learning_key；
//  - 869-871 history 文件存在但只有空白行 => 内层 No-history 臂 →
//    wave_b_history_blank_cycles_file_prints_no_history；
//  - 867/898 cycles 路径是【目录】 => read_to_string Err 被外层 if-let 静默
//    吞掉返回 Ok → wave_b_history_cycles_as_directory_skips_silently。
//
// ALREADY（既有测试名证据，不重复覆盖）：95/97（load_forge_config 合法解析
// 返回体）＝run_learning_lifecycle_and_history 反复读合法 forge.json；
// 118-123（load_registry 合法返回体）＝run_list_registry_filter_and_
// fallback_scan_arms / run_evaluate_found_and_not_found；294-295/316/322
// （enable 的写盘 ? 与 forge.json/registry.json 首建 ?）＝run_enable_creates_
// dirs_and_config_then_disable_flips_flag + run_enable_on_existing_forge_
// object_preserves_fields；347-348（disable 写盘尾部）＝同上两例；368-370
// （reflect 守卫直落沿）＝run_reflect_full_path_produces_report；487
// （top_patterns 块尾沿）＝同上报告产出自证。
//
// EXEMPT：本文件全部命令均为本地 FS/打印路径，无 probe/下载/freshclam 类
// 真外部交互臂，无结构性豁免条目。
//
// 生产可疑点（记录不改码）：cmd_export(695-698) 的 `--all` 只切换提示文案，
// 实际导出恒为 exporter.export_all 的「Active 过滤」结果——`--all` 承诺的
// 「包含非 Active 制品」并未生效（与 709 行提示语自相矛盾）。
// ===========================================================================

// 整 mod Windows 形态（12/12 测试 + 专属 helper 全走 Windows CLI 进程边界）。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod wave_b {
    use super::*;

    /// NEMESISBOT_HOME → tempdir 守卫（RAII，Drop 按进入前快照恢复/移除）。
    /// 所有用例必须持 crate::GLOBAL_STATE_LOCK。
    struct WbEnvGuard {
        _tmp: tempfile::TempDir,
        home: std::path::PathBuf,
        prev: Option<std::ffi::OsString>,
    }

    impl WbEnvGuard {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join(".nemesisbot");
            std::fs::create_dir_all(&home).unwrap();
            let prev = std::env::var_os("NEMESISBOT_HOME");
            unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
            Self {
                _tmp: tmp,
                home,
                prev,
            }
        }

        fn forge_dir(&self) -> std::path::PathBuf {
            self.home.join("workspace").join("forge")
        }
    }

    impl Drop for WbEnvGuard {
        fn drop(&mut self) {
            unsafe {
                match self.prev.take() {
                    Some(v) => std::env::set_var("NEMESISBOT_HOME", v),
                    None => std::env::remove_var("NEMESISBOT_HOME"),
                }
            }
        }
    }

    fn wb_write_config(home: &std::path::Path, forge_enabled: bool) {
        std::fs::write(
            home.join("config.json"),
            serde_json::json!({"version": "1.0", "forge": {"enabled": forge_enabled}}).to_string(),
        )
        .unwrap();
    }

    /// 当前月的 experiences/<yyyymm>/wb.jsonl 播种（时间取运行时刻，
    /// 不依赖固定日期，避免跨月漂移失效）。
    fn wb_seed_experience_rows(forge_dir: &std::path::Path, rows: &[serde_json::Value]) {
        // CLI 反思读 canonical flat store（experiences/experiences.jsonl）。
        let dir = forge_dir.join("experiences");
        std::fs::create_dir_all(&dir).unwrap();
        let body: String = rows
            .iter()
            .map(|r| serde_json::to_string(r).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.join("experiences.jsonl"), body + "\n").unwrap();
    }

    /// 原始经验行（CollectedExperience flat 形态；success 口径布尔非聚合率）。
    fn wb_row(id: &str, tool: &str, success: bool, ms: i64) -> serde_json::Value {
        serde_json::json!({
            "experience": {
                "id": id, "tool_name": tool,
                "input_summary": "wb input", "output_summary": "wb output",
                "success": success, "duration_ms": ms,
                "timestamp": chrono::Local::now().to_rfc3339(),
                "session_key": "wb:session"
            },
            "dedup_hash": format!("wb-{id}")
        })
    }

    /// Artifact 全必填字段样例（ArtifactStatus 仅认 PascalCase，见 r7 注释）。
    fn wb_artifact(id: &str, status: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id, "type": "tool", "name": format!("wb-{id}"), "kind": "Skill",
            "version": "1", "status": status, "content": "# wb",
            "tool_signature": [], "created_at": "2026-08-27T00:00:00Z",
            "updated_at": "2026-08-27T00:00:00Z", "usage_count": 1,
            "success_rate": 0.9, "last_degraded_at": null,
            "consecutive_observing_rounds": 0
        })
    }

    fn wb_write_registry(forge_dir: &std::path::Path, artifacts: &[serde_json::Value]) {
        std::fs::create_dir_all(forge_dir).unwrap();
        std::fs::write(
            forge_dir.join("registry.json"),
            serde_json::to_string(&artifacts).unwrap(),
        )
        .unwrap();
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn wave_b_learning_enable_fails_when_config_unwritable() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        // runtime config 预建成目录：load 静默回默认，save 的 fs::write 必然失败。
        let cfg_path = runtime_forge_config_path(&g.forge_dir());
        std::fs::create_dir_all(&cfg_path).unwrap();
        let r = run(
            ForgeAction::Learning {
                action: Some(LearningAction::Enable),
            },
            false,
        );
        let err = r.expect_err("unwritable config.forge.json must propagate the IO error");
        assert!(!err.to_string().is_empty());
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn wave_b_disable_inserts_forge_key_when_missing() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        // 存量配置带无关 sibling 字段、没有 forge 键 → Disable 走插入臂。
        std::fs::write(
            g.home.join("config.json"),
            serde_json::json!({"version": "1.0", "default_model": "m"}).to_string(),
        )
        .unwrap();

        run(ForgeAction::Disable, false).expect("disable without forge key ok");

        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(g.home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(
            cfg["forge"]["enabled"], false,
            "插入的 forge 对象应为 disabled"
        );
        assert_eq!(cfg["default_model"], "m", "存量 sibling 字段必须保留");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wave_b_reflect_without_experiences_subdir_returns_hint() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        wb_write_config(&g.home, true);
        // forge 目录本身存在（过 uninitialized 守卫），但没有 experiences 子目录
        // → exp_count 走 else 0 值臂 → 提示采集为空后返回。
        std::fs::create_dir_all(g.forge_dir()).unwrap();
        run(ForgeAction::Reflect, false).expect("reflect without experiences ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wave_b_reflect_monthly_layout_junk_does_not_block_flat_store() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        wb_write_config(&g.home, true);
        // cmd_reflect 只读 canonical flat store
        //（experiences/experiences.jsonl，store.read_recent），月度聚合布局
        // 不再是输入——旧 read_aggregated 路径已退役。旧版此用例钉「月目录
        // 下 jsonl 名为目录 → read_aggregated Err 提示臂」；该路径删除后
        // 改钉现行为：月目录残留垃圾（连 jsonl 名字的目录）不得影响
        // flat-store 反思全链路（报告照常落盘=没走空仓早退）。
        let month = chrono::Local::now().format("%Y%m").to_string();
        std::fs::create_dir_all(
            g.forge_dir()
                .join("experiences")
                .join(month)
                .join("x.jsonl"),
        )
        .unwrap();
        wb_seed_experience_rows(&g.forge_dir(), &[wb_row("wbj1", "exec", true, 10)]);
        run(ForgeAction::Reflect, false).expect("reflect succeeds despite monthly-layout junk");
        assert!(
            g.forge_dir()
                .join("reflections")
                .read_dir()
                .map(|d| d.count())
                .unwrap_or(0)
                > 0,
            "reflection report must be written from the flat store (junk must not divert to early-return)"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wave_b_reflect_empty_raw_store_stops_early() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        wb_write_config(&g.home, true);
        // experiences/ 目录在但 canonical flat store（experiences.jsonl）缺席
        // → read_recent 返回 Ok(vec![]) → “No experiences loaded.” 早退臂
        //（区别于 store 层 Err）。keep.txt 保证目录非空、能过第一道存在性闸。
        std::fs::create_dir_all(g.forge_dir().join("experiences")).unwrap();
        std::fs::write(g.forge_dir().join("experiences").join("keep.txt"), "-").unwrap();
        run(ForgeAction::Reflect, false).expect("empty raw store early-return ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wave_b_reflect_reports_low_success_patterns() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        wb_write_config(&g.home, true);
        // 三条独立记录同一工具全败：low_success 的口径是聚合后记录条数
        //（>=3）且成功率均值 <0.7 → 触发打印臂；外加一条健康记录扰动。
        wb_seed_experience_rows(
            &g.forge_dir(),
            &[
                wb_row("wbh1", "exec", false, 10),
                wb_row("wbh2", "exec", false, 20),
                wb_row("wbh3", "exec", false, 30),
                wb_row("wbh4", "read_file", true, 5),
            ],
        );
        run(ForgeAction::Reflect, false).expect("reflect with failing tool ok");
        // 报告仍应正常落盘（write_report 成功臂并行自证）。
        assert!(
            g.forge_dir()
                .join("reflections")
                .read_dir()
                .map(|d| d.count())
                .unwrap_or(0)
                > 0,
            "reflection report must be written"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wave_b_reflect_warns_when_report_target_is_a_file() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        wb_write_config(&g.home, true);
        wb_seed_experience_rows(&g.forge_dir(), &[wb_row("wbh1", "exec", true, 15)]);
        // reflections 被一个普通文件占位 → Reflector 的 create_dir_all 失败
        // → write_report Err → 只告警，统计照常打印，整体 Ok。
        std::fs::create_dir_all(g.forge_dir()).unwrap();
        std::fs::write(g.forge_dir().join("reflections"), "not a dir").unwrap();
        run(ForgeAction::Reflect, false).expect("report failure must degrade to warning");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wave_b_export_draft_only_hints_all_flag() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        wb_write_config(&g.home, true);
        wb_write_registry(g.forge_dir().as_path(), &[wb_artifact("wbd1", "Draft")]);

        run(
            ForgeAction::Export {
                id: None,
                output: None,
                all: false,
            },
            false,
        )
        .expect("draft-only export ok");

        // count=0 分支：目录已被建立但没有任何产物。
        let exports = g.forge_dir().join("exports");
        assert!(exports.is_dir(), "export_all 先建目标目录再过滤");
        assert_eq!(
            exports.read_dir().map(|d| d.count()).unwrap_or(usize::MAX),
            0,
            "Draft-only 不应产生导出物"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wave_b_export_active_artifacts_report_count() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        wb_write_config(&g.home, true);
        wb_write_registry(
            g.forge_dir().as_path(),
            &[wb_artifact("wba1", "Active"), wb_artifact("wbd2", "Draft")],
        );

        // 默认（active 文案头）与 --all（all 文案头）两种头部臂各跑一次。
        run(
            ForgeAction::Export {
                id: None,
                output: None,
                all: false,
            },
            false,
        )
        .expect("active export (default header) ok");
        run(
            ForgeAction::Export {
                id: None,
                output: None,
                all: true,
            },
            false,
        )
        .expect("active export (--all header) ok");

        let exports = g.forge_dir().join("exports");
        assert!(
            exports.read_dir().map(|d| d.count()).unwrap_or(0) > 0,
            "Active 制品应真正导出到 exports/"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn wave_b_learning_status_defaults_when_config_empty() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        // CFG-04：config.forge.json 为空对象 `{}` → typed load 全默认，
        // learning 段必有 → 明细恒展示（原「无 learning 键整块跳过」分支
        // 随 raw Value 读取一起退役）。
        std::fs::create_dir_all(g.forge_dir()).unwrap();
        let cfg_path = runtime_forge_config_path(&g.forge_dir());
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(&cfg_path, "{}").unwrap();
        run(
            ForgeAction::Learning {
                action: Some(LearningAction::Status),
            },
            false,
        )
        .expect("status with empty config ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn wave_b_history_blank_cycles_file_prints_no_history() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        // cycles 文件存在但内容全是空白行 → 读取面过滤后为空 →
        // “No learning history found.” 臂（真相源月目录形态）。
        let path = g
            .forge_dir()
            .join("learning")
            .join("202601")
            .join("20260101.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "\n \n\t\n").unwrap();
        run(
            ForgeAction::Learning {
                action: Some(LearningAction::History { limit: 5 }),
            },
            false,
        )
        .expect("blank cycles history ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn wave_b_history_non_month_junk_tolerated() {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = WbEnvGuard::new();
        // 读取面容错语义钉死（重写）：learning/ 下的旧幻影路径目录
        //（learning_cycles.jsonl/，非月目录形态）与非 jsonl 文件都不阻塞
        // 读取——合法月目录 cycles 照常返回，函数 Ok 不报错。
        std::fs::create_dir_all(g.forge_dir().join("learning").join("learning_cycles.jsonl"))
            .unwrap();
        std::fs::write(g.forge_dir().join("learning").join("README.txt"), "junk").unwrap();
        super::seed_cycle(&g.forge_dir(), "2026-01-01T00:00:00Z", 3, 2);
        run(
            ForgeAction::Learning {
                action: Some(LearningAction::History { limit: 5 }),
            },
            false,
        )
        .expect("non-month junk in learning/ is tolerated, not an error");
        assert_eq!(
            super::learning_history_cycles(&g.forge_dir())
                .unwrap()
                .len(),
            1
        );
    }
}

// ===========================================================================
// r10（覆盖率 A 类 miss 补充）：fresh enable 的产物做「内容级」断言 +
// enable→disable 往返。既有批次只断言文件存在性；这里钉：
// - 全新安装写入的 forge.json == 完整默认配置 + enabled=true（313-316）；
// - registry.json 恰为空数组文本 "[]"（319-322）；
// - disable 在 config.json 上只翻 forge.enabled、其余键原样（331-352
//   含 347-348 写回臂）。
// 全部直调 cmd_* 函数：不触 env / 端口 / 网络，无需全局锁。
// ===========================================================================

#[test]
fn r10_fresh_enable_writes_default_config_empty_registry_then_disable_roundtrip() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(&cfg_path, r#"{"agents":{"defaults":{"llm":"r10-x"}}}"#).unwrap();
    let forge_dir = home.join("workspace").join("forge");

    cmd_enable(&cfg_path, &forge_dir).unwrap();

    // runtime config 内容必须等于完整 typed 默认配置 + enabled=true
    // （CFG-04；BUG-20261205-021：修复前落 default enabled=false 违背 enable
    // 意图——side-file 是 is_enabled 无 master_switch_path 时的回落真相源）。
    let forged: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(runtime_forge_config_path(&forge_dir)).unwrap(),
    )
    .unwrap();
    let mut expected = serde_json::to_value(nemesis_forge::config::ForgeConfig::default()).unwrap();
    expected["enabled"] = serde_json::Value::Bool(true);
    assert_eq!(
        forged, expected,
        "全新 enable 必须落一份完整默认 config.forge.json（enabled=true）"
    );
    // registry.json 恰为空数组文本（不是缺失、不是对象）。
    let reg = std::fs::read_to_string(forge_dir.join("registry.json")).unwrap();
    assert_eq!(
        reg.trim(),
        "[]",
        "全新 enable 的 registry.json 必须恰为 \"[]\""
    );

    // 二次 enable 不重写既有 runtime config/registry.json（幂等保用户数据）。
    let forged_before = std::fs::read_to_string(runtime_forge_config_path(&forge_dir)).unwrap();
    cmd_enable(&cfg_path, &forge_dir).unwrap();
    assert_eq!(
        std::fs::read_to_string(runtime_forge_config_path(&forge_dir)).unwrap(),
        forged_before,
        "再次 enable 不得覆盖已有 config.forge.json"
    );

    // disable 写回：enabled=false（config.json + side-file 双写），config.json
    // 其它键原样保留。
    cmd_disable(&cfg_path, &forge_dir).unwrap();
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(cfg["forge"]["enabled"], false);
    assert_eq!(
        cfg["agents"]["defaults"]["llm"], "r10-x",
        "非 forge 键不得被 disable 触碰"
    );
}

// -------------------------------------------------------------------------
// forge enable/disable 改写主 config.json 必须走
// 原子写入——旧形态裸 fs::write + to_string_pretty().unwrap_or_default()
//（序列化失败被翻译成「写空串清空整个 config」）。原子写证据 = 无.tmp-*
// 残留 + 文件全程可解析；helper 失败路径 = 诚实报错（rename 标签）非静默。
// -------------------------------------------------------------------------

#[test]
fn enable_disable_config_write_is_atomic_and_lossless() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        &cfg_path,
        r#"{"agents":{"defaults":{"llm":"bug257"}},"model_list":[{"model":"m1"}]}"#,
    )
    .unwrap();
    let forge_dir = home.join("workspace").join("forge");

    cmd_enable(&cfg_path, &forge_dir).unwrap();
    cmd_disable(&cfg_path, &forge_dir).unwrap();

    let no_tmp_residue = |dir: &std::path::Path| {
        let residue: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
            .collect();
        assert!(
            residue.is_empty(),
            "原子写不得残留 .tmp-* 文件: {residue:?}"
        );
    };
    no_tmp_residue(&home);

    let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap())
        .expect("enable/disable 后 config.json 必须完整可解析");
    assert_eq!(cfg["forge"]["enabled"], false);
    assert_eq!(cfg["agents"]["defaults"]["llm"], "bug257");
    assert_eq!(cfg["model_list"][0]["model"], "m1");

    // helper 失败路径：rename 失败（目标被目录占位）→ 诚实报错非静默。
    let blocked = tmp.path().join("blocked.json");
    std::fs::create_dir(&blocked).unwrap();
    let err = write_config_atomic(&blocked, &serde_json::json!({ "a": 1 }))
        .expect_err("rename 到目录占位必须失败");
    assert!(err.to_string().contains("rename"), "err: {err}");
}

// -------------------------------------------------------------------------
// 围栏接线钉：cmd_test / Optimize 的 name 必须过 valid_skill_dir_name
//（穿越 + 盘符相对形态在触碰文件系统前 loud 拒绝）。
// -------------------------------------------------------------------------

#[tokio::test]
async fn cmd_test_rejects_traversal_name_before_fs_access() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    for bad in ["../evil", "..\\evil", "C:evil", "a/b", "", ".", ".."] {
        let err = cmd_test(&home, bad, None)
            .await
            .expect_err("fence must reject");
        assert!(
            err.to_string().contains("invalid skill name"),
            "{bad}: {err}"
        );
    }
}

// ===========================================================================
// cov-f：吃剩的离线可达臂——enable/disable 幂等重写收口、experiences
// 读取失败的 hint 臂、Replay 全臂（空 WAL 提取 / 空区 list / confirm /
// 空 confirmed 重跑）、Optimize 的围栏与坏操作符拒绝臂 + 无测试技能的
// 候选落盘臂、cmd_test 的缺技能/无测试臂、run() 分发的 block_on_async
// 有 runtime 臂。LLM 依赖面（reflector/ judge / run_case 执行）维持豁免。
// ===========================================================================
#[cfg(windows)] // Windows-form CLI tests (Linux nightly: excluded, sweep)
mod cov_f {
    use super::*;

    struct CovEnv {
        _tmp: tempfile::TempDir,
        home: std::path::PathBuf,
        prev: Option<std::ffi::OsString>,
    }

    impl CovEnv {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join(".nemesisbot");
            std::fs::create_dir_all(&home).unwrap();
            let prev = std::env::var_os("NEMESISBOT_HOME");
            unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
            Self {
                _tmp: tmp,
                home,
                prev,
            }
        }

        fn workspace(&self) -> std::path::PathBuf {
            crate::common::workspace_path(&self.home)
        }
    }

    impl Drop for CovEnv {
        fn drop(&mut self) {
            unsafe {
                match self.prev.take() {
                    Some(v) => std::env::set_var("NEMESISBOT_HOME", v),
                    None => std::env::remove_var("NEMESISBOT_HOME"),
                }
            }
        }
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// enable 两次：第二次已启用 → 幂等收口；disable 同理（写臂只在
    /// 状态翻转时走）。
    #[test]
    fn cov_f_enable_disable_idempotent_second_call() {
        let _guard = lock();
        let env = CovEnv::new();
        std::fs::write(
            env.home.join("config.json"),
            serde_json::json!({"version": "1.0"}).to_string(),
        )
        .unwrap();
        run(ForgeAction::Enable, false).unwrap();
        run(ForgeAction::Enable, false).unwrap();
        run(ForgeAction::Disable, false).unwrap();
        run(ForgeAction::Disable, false).unwrap();
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(env.home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg["forge"]["enabled"], false);
    }

    /// Reflect：experiences 数据路径落成文件 → 读取失败 → hint 后 Ok 收口。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cov_f_reflect_experiences_read_failure_hints() {
        let _guard = lock();
        let env = CovEnv::new();
        std::fs::write(
            env.home.join("config.json"),
            serde_json::json!({"version": "1.0", "forge": {"enabled": true}}).to_string(),
        )
        .unwrap();
        // canonical flat store 路径落成文件 → 读取失败臂。
        let exp = env
            .home
            .join("workspace")
            .join("forge")
            .join("experiences")
            .join("experiences.jsonl");
        std::fs::create_dir_all(exp.parent().unwrap()).unwrap();
        std::fs::write(&exp, "not-a-directory-guard").unwrap();
        // experiences.jsonl 是文件本身合法——改把其父目录之一变成文件：
        // 直接把 experiences 目录换成文件（create_dir_all 失败被读侧容错）。
        std::fs::remove_file(&exp).unwrap();
        std::fs::remove_dir(exp.parent().unwrap()).unwrap();
        std::fs::write(exp.parent().unwrap(), "dir hijacked").unwrap();

        run(ForgeAction::Reflect, false).unwrap();
    }

    /// Replay 四臂（空库形态）：extract（无 WAL = 0 条）、list（空区）、
    /// confirm（无 pending = 0）、run（无 confirmed = 0/0 passed）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cov_f_replay_empty_library_all_arms() {
        let _guard = lock();
        let env = CovEnv::new();
        std::fs::write(
            env.home.join("config.json"),
            serde_json::json!({"version": "1.0"}).to_string(),
        )
        .unwrap();
        run(ForgeAction::ReplayExtract, false).unwrap();
        run(ForgeAction::ReplayList, false).unwrap();
        run(
            ForgeAction::ReplayConfirm {
                name: Some("no-such-case".into()),
            },
            false,
        )
        .unwrap();
        run(ForgeAction::ReplayConfirm { name: None }, false).unwrap();
        run(ForgeAction::ReplayRun, false).unwrap();
    }

    /// Optimize 错误臂：技能缺席（读失败）与未知操作符。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cov_f_optimize_error_arms() {
        let _guard = lock();
        let env = CovEnv::new();
        std::fs::write(
            env.home.join("config.json"),
            serde_json::json!({"version": "1.0"}).to_string(),
        )
        .unwrap();
        // 技能缺席 → read Err。
        let res = run(
            ForgeAction::Optimize {
                name: "no-such-skill".into(),
                op: "reorder_constraints".into(),
                param: None,
            },
            false,
        );
        assert!(res.is_err(), "技能缺席必须 Err");
        // 技能在但操作符未知 → loud 拒绝。
        let skill_dir = env.workspace().join("skills").join("cov-opt");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: cov-opt\n---\n\n## 约束\n- 先读后写\n",
        )
        .unwrap();
        let res = run(
            ForgeAction::Optimize {
                name: "cov-opt".into(),
                op: "definitely-not-an-operator".into(),
                param: None,
            },
            false,
        );
        assert!(res.is_err(), "未知操作符必须 Err");
    }

    /// Optimize 主臂：无测试技能 → 候选直接落盘（回归闸以无测试收口）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cov_f_optimize_writes_candidate_for_untested_skill() {
        let _guard = lock();
        let env = CovEnv::new();
        std::fs::write(
            env.home.join("config.json"),
            serde_json::json!({"version": "1.0"}).to_string(),
        )
        .unwrap();
        let skill_dir = env.workspace().join("skills").join("cov-opt2");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: cov-opt2\n---\n\n## 步骤
- 执行任务

## 约束\n- 先读后写\n- 不越 workspace 边界\n",
        )
        .unwrap();
        run(
            ForgeAction::Optimize {
                name: "cov-opt2".into(),
                op: "reorder_constraints".into(),
                param: None,
            },
            false,
        )
        .unwrap();
        // 候选文件落盘：<out_dir>/cov-opt2-reorder_constraints.md（缺省 out
        // 目录 = workspace/forge/optimize）。
        let opt_dir = env.workspace().join("forge").join("optimize");
        let hit = std::fs::read_dir(&opt_dir)
            .map(|rd| {
                rd.flatten()
                    .any(|e| e.file_name().to_string_lossy().contains("cov-opt2"))
            })
            .unwrap_or(false);
        assert!(hit, "候选必须落盘于 {:?}", opt_dir);
    }

    /// Test 错误臂：技能缺席 loud bail。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cov_f_test_missing_skill_bails() {
        let _guard = lock();
        let env = CovEnv::new();
        std::fs::write(
            env.home.join("config.json"),
            serde_json::json!({"version": "1.0"}).to_string(),
        )
        .unwrap();
        let res = run(
            ForgeAction::Test {
                name: "no-such-skill".into(),
                test: None,
            },
            false,
        );
        assert!(res.is_err(), "技能缺席必须 Err");
    }
}

// BUG-20261206-085：master_switch_allows 生效值矩阵（env 钉住 > 文件键；
// 文件缺席/损坏时 env 仍是部署意志——显式钉关即拦，与 gateway Forge::is_enabled
// 同源，显示面不得与运行态矛盾）。
#[test]
fn master_switch_allows_env_pin_matrix() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            // SAFETY: env 写窗口由 GLOBAL_STATE_LOCK 串行化。
            unsafe {
                std::env::remove_var("NEMESISBOT_FORGE_ENABLED");
            }
        }
    }
    let _reset = Reset;
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.json");
    // 文件开 + env 钉关 → 拦。
    std::fs::write(&cfg, r#"{"forge":{"enabled":true}}"#).unwrap();
    // SAFETY: 同上。
    unsafe {
        std::env::set_var("NEMESISBOT_FORGE_ENABLED", "false");
    }
    assert!(!master_switch_allows(&cfg), "env 钉关必须压过文件开");
    // 文件关 + env 钉开 → 放。
    std::fs::write(&cfg, r#"{"forge":{"enabled":false}}"#).unwrap();
    // SAFETY: 同上。
    unsafe {
        std::env::set_var("NEMESISBOT_FORGE_ENABLED", "true");
    }
    assert!(master_switch_allows(&cfg), "env 钉开必须压过文件关");
    // 文件缺席 + env 钉关 → 拦（不依赖文件可读）。
    std::fs::remove_file(&cfg).unwrap();
    // SAFETY: 同上。
    unsafe {
        std::env::set_var("NEMESISBOT_FORGE_ENABLED", "false");
    }
    assert!(!master_switch_allows(&cfg), "文件缺席时 env 钉关仍须拦");
    // 文件缺席 + env 钉开 → 放。
    // SAFETY: 同上。
    unsafe {
        std::env::set_var("NEMESISBOT_FORGE_ENABLED", "true");
    }
    assert!(master_switch_allows(&cfg));
    // 撤 env 回旧形态：文件缺席 = 不设闸。
    // SAFETY: 同上。
    unsafe {
        std::env::remove_var("NEMESISBOT_FORGE_ENABLED");
    }
    assert!(master_switch_allows(&cfg), "无 env 无文件 = 旧形态不设闸");
    // 文件损坏（解析失败 = None 臂）+ 无 env → 旧形态不设闸。
    std::fs::write(&cfg, "{broken").unwrap();
    assert!(master_switch_allows(&cfg));
    // 文件损坏 + env 钉关 → 拦。
    // SAFETY: 同上。
    unsafe {
        std::env::set_var("NEMESISBOT_FORGE_ENABLED", "false");
    }
    assert!(!master_switch_allows(&cfg), "文件不可读时 env 钉关仍须拦");
}

// ── BUG-20261228-091: sync_forge_side_file_enabled 形状闸 ───────────────
// side file = <forge_dir>/../config/config.forge.json。

fn side_file_091_setup() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::TempDir::new().unwrap();
    let forge_dir = tmp.path().join("forge");
    std::fs::create_dir_all(forge_dir.parent().unwrap().join("config")).unwrap();
    (tmp, forge_dir)
}

fn side_file_091_path(tmp: &std::path::Path) -> std::path::PathBuf {
    tmp.join("config").join("config.forge.json")
}

#[test]
fn test_side_file_scalar_root_rejected_and_untouched() {
    let (tmp, forge_dir) = side_file_091_setup();
    let path = side_file_091_path(tmp.path());
    std::fs::write(&path, "\"scalar\"").unwrap();
    let err = super::sync_forge_side_file_enabled(&forge_dir, true).unwrap_err();
    assert!(err.to_string().contains("顶层不是 JSON 对象"), "got: {err}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "\"scalar\"",
        "标量顶层拒绝后文件必须原样（此前原样写回返回 Ok=假成功）"
    );
}

#[test]
fn test_side_file_null_root_upgraded_and_enabled_written() {
    let (tmp, forge_dir) = side_file_091_setup();
    let path = side_file_091_path(tmp.path());
    std::fs::write(&path, "null").unwrap();
    super::sync_forge_side_file_enabled(&forge_dir, true).unwrap();
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        cfg["enabled"],
        serde_json::json!(true),
        "null 顶层升格后 enabled 必须真写（044 口径）"
    );
}

#[test]
fn test_side_file_flip_preserves_sibling_fields() {
    let (tmp, forge_dir) = side_file_091_setup();
    let path = side_file_091_path(tmp.path());
    std::fs::write(&path, r#"{"enabled": false, "collect_interval_sec": 300}"#).unwrap();
    super::sync_forge_side_file_enabled(&forge_dir, true).unwrap();
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(cfg["enabled"], serde_json::json!(true));
    assert_eq!(
        cfg["collect_interval_sec"],
        serde_json::json!(300),
        "翻转只动 enabled，兄弟字段必须保留"
    );
}
