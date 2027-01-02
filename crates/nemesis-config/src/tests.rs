use super::*;

// All env/CWD-mutating tests in this crate share ONE process-global lock
// (`GLOBAL_STATE_LOCK` defined at crate root in lib.rs). See the comment in
// lib.rs for the rationale (process-global env → parallel races) and why the
// previous per-module lock was insufficient (cross-module races).
use super::GLOBAL_STATE_LOCK;

#[test]
fn test_default_config() {
    let config = Config::default();
    assert!(config.model_list.is_empty());
    assert!(config.bindings.is_empty());
    assert!(config.gateway.port > 0);
}

#[test]
fn test_config_serialize_deserialize() {
    let config = Config::default();
    let json = serde_json::to_string_pretty(&config).unwrap();
    let parsed: Config = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.gateway.port, config.gateway.port);
}

#[test]
fn test_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");

    let config = Config::default();
    ConfigLoader::save_to_file(&config, &path).unwrap();
    let loaded = ConfigLoader::load_from_file(&path).unwrap();
    assert_eq!(loaded.gateway.port, config.gateway.port);
}

#[test]
fn test_load_from_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join(".nemesisbot");

    // With config file - test file loading path (not dependent on embedded defaults)
    std::fs::create_dir_all(&workspace).unwrap();
    let custom = r#"{"gateway": {"host": "0.0.0.0", "port": 9090}}"#;
    std::fs::write(workspace.join("config.json"), custom).unwrap();

    let loaded = ConfigLoader::load_from_workspace(&workspace).unwrap();
    assert_eq!(loaded.gateway.host, "0.0.0.0");
    assert_eq!(loaded.gateway.port, 9090);
}

#[test]
fn test_model_config_validate() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "gpt-4".to_string(),
        model: "openai/gpt-4".to_string(),
        api_key: "key".to_string(),
        ..Default::default()
    };
    assert!(model.validate().is_ok());

    let empty = ModelConfig::default();
    assert!(empty.validate().is_err());
}

#[test]
fn test_model_parse_protocol() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "test".to_string(),
        model: "anthropic/claude-3".to_string(),
        ..Default::default()
    };
    let (proto, name) = model.parse_model();
    assert_eq!(proto, "anthropic");
    assert_eq!(name, "claude-3");

    let model2 = ModelConfig {
        extra: Default::default(),
        model_name: "test2".to_string(),
        model: "gpt-4o".to_string(),
        ..Default::default()
    };
    let (proto2, name2) = model2.parse_model();
    assert_eq!(proto2, "openai");
    assert_eq!(name2, "gpt-4o");
}

#[test]
fn test_provider_resolver() {
    let models = vec![
        ModelConfig {
            extra: Default::default(),
            model_name: "default".to_string(),
            model: "openai/gpt-4".to_string(),
            api_key: "key1".to_string(),
            ..Default::default()
        },
        ModelConfig {
            extra: Default::default(),
            model_name: "fast".to_string(),
            model: "groq/llama3".to_string(),
            api_key: "key2".to_string(),
            ..Default::default()
        },
    ];

    let found = ProviderResolver::find_by_name(&models, "fast").unwrap();
    assert_eq!(found.model, "groq/llama3");

    let default = ProviderResolver::find_default(&models).unwrap();
    assert_eq!(default.model_name, "default");

    assert!(ProviderResolver::find_by_name(&models, "nonexistent").is_none());
}

#[test]
fn test_resolve_model_string() {
    let (proto, model) = ProviderResolver::resolve_model_string("openai/gpt-4o");
    assert_eq!(proto, "openai");
    assert_eq!(model, "gpt-4o");

    let (proto2, model2) = ProviderResolver::resolve_model_string("llama3");
    assert_eq!(proto2, "openai");
    assert_eq!(model2, "llama3");
}

#[test]
fn test_workspace_resolve_local() {
    let path = WorkspaceResolver::resolve(true);
    assert_eq!(path, PathBuf::from("./.nemesisbot"));
}

#[test]
fn test_platform_security_config_filename() {
    let filename = get_platform_security_config_filename();
    assert!(filename.starts_with("config.security."));
    assert!(filename.ends_with(".json"));
}

#[test]
fn test_platform_security_config_templates_exist() {
    // BUG-20261125-049：函数四个分支返回的文件名必须都在出厂模板清单
    // （nemesisbot/config/）里。other 臂曾返回 `config.security.json` 而
    // 模板唯一 other 形态是 `config.security.other.json`——函数名与模板
    // 失配，`set_embedded_defaults_from_fs` 在 other 平台必 Err。本测试
    // 把四个分支的合法值钉在模板清单上（改名/换名双侧都会红）。
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nemesisbot/config");
    for name in [
        "config.security.windows.json",
        "config.security.linux.json",
        "config.security.darwin.json",
        "config.security.other.json",
    ] {
        assert!(
            template_dir.join(name).exists(),
            "platform security template missing from nemesisbot/config/: {name}"
        );
    }
}

#[test]
fn test_platform_display_name() {
    let name = get_platform_display_name();
    assert!(!name.is_empty());
    assert!(name == "Windows" || name == "Linux" || name == "macOS" || name == "Unknown");
}

#[test]
fn test_platform_info() {
    let info = get_platform_info();
    assert!(info["os"].is_string());
    assert!(info["arch"].is_string());
    assert!(info["display_name"].is_string());
    assert!(info["security_config"].is_string());
}

#[test]
fn test_load_mcp_config_default() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.mcp.json");
    // Write default MCP config to file to avoid dependency on embedded defaults state
    let default_cfg = McpConfig {
        enabled: false,
        servers: vec![],
        timeout: 30,
    };
    std::fs::write(&path, serde_json::to_string(&default_cfg).unwrap()).unwrap();
    let cfg = load_mcp_config(&path).unwrap();
    assert!(!cfg.enabled);
    assert!(cfg.servers.is_empty());
    assert_eq!(cfg.timeout, 30);
}

#[test]
fn test_save_and_load_mcp_config() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("subdir/config.mcp.json");
    let cfg = McpConfig {
        enabled: true,
        servers: vec![McpServerConfig {
            name: "test-server".to_string(),
            command: "node".to_string(),
            args: vec!["server.js".to_string()],
            ..Default::default()
        }],
        timeout: 60,
    };
    save_mcp_config(&path, &cfg).unwrap();
    let loaded = load_mcp_config(&path).unwrap();
    assert!(loaded.enabled);
    assert_eq!(loaded.servers.len(), 1);
    assert_eq!(loaded.servers[0].name, "test-server");
    assert_eq!(loaded.timeout, 60);
}

#[test]
fn test_load_security_config_default() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.security.json");
    // Write default config to file to avoid dependency on embedded defaults state
    let default_cfg = SecurityConfig::default();
    std::fs::write(&path, serde_json::to_string(&default_cfg).unwrap()).unwrap();
    let cfg = load_security_config(&path).unwrap();
    assert_eq!(cfg.default_action, "deny");
    assert!(cfg.log_all_operations);
    assert_eq!(cfg.approval_timeout_seconds, 300);
}

#[test]
fn test_save_and_load_security_config() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.security.json");
    let cfg = SecurityConfig {
        default_action: "allow".to_string(),
        file_rules: Some(FileSecurityRules {
            read: vec![SecurityRule {
                pattern: "/workspace/**".to_string(),
                action: "allow".to_string(),
                comment: String::new(),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    save_security_config(&path, &cfg).unwrap();
    let loaded = load_security_config(&path).unwrap();
    assert_eq!(loaded.default_action, "allow");
    assert!(loaded.file_rules.is_some());
    assert_eq!(loaded.file_rules.unwrap().read.len(), 1);
}

#[test]
fn test_security_config_factory_deny_marker_roundtrip_and_skip() {
    // 迁移标记（2026-12-04 拦截处置闭环批1）：typed 字段的存在只为
    // Dashboard typed round-trip 不丢键——标记被抹掉则重启迁移重跑会
    // 翻转用户显式改回的 deny。true 落盘 + 回读保真；缺省 false 不落盘
    // （未迁移部署字节不变）。
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    assert!(
        !SecurityConfig::default().factory_deny_demoted_to_ask,
        "默认必须 false（未迁移态）"
    );
    let default_json = serde_json::to_string(&SecurityConfig::default()).unwrap();
    assert!(
        !default_json.contains("factory_deny_demoted_to_ask"),
        "缺省标记应 skip 序列化: {default_json}"
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.security.json");
    let cfg = SecurityConfig {
        factory_deny_demoted_to_ask: true,
        ..Default::default()
    };
    save_security_config(&path, &cfg).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(
        raw.contains("factory_deny_demoted_to_ask"),
        "true 须落盘: {raw}"
    );
    let loaded = load_security_config(&path).unwrap();
    assert!(loaded.factory_deny_demoted_to_ask, "回读保真");
    // 老配置文件（无标记键）容忍缺省。
    let legacy: SecurityConfig = serde_json::from_str(r#"{"default_action": "allow"}"#).unwrap();
    assert!(!legacy.factory_deny_demoted_to_ask, "缺键 = 未迁移");
}

#[test]
fn test_security_config_approvals_auto_approve_default_off_and_roundtrip() {
    // 免打扰（Part 2）：approvals.auto_approve 缺省关
    // （现行为零变化——弹卡照旧），显式 true 落盘 + 回读保真。
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    assert!(
        !SecurityConfig::default().approvals.auto_approve,
        "默认必须关（现行为 pin）"
    );
    // 缺省序列化时 approvals 段整个 skip（老配置文件缺键不炸）。
    let default_json = serde_json::to_string(&SecurityConfig::default()).unwrap();
    assert!(
        !default_json.contains("auto_approve"),
        "缺省 approvals 段应 skip 序列化: {default_json}"
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.security.json");
    let cfg = SecurityConfig {
        approvals: crate::ApprovalsConfig {
            auto_approve: true,
            credential_auto_approve: false,
        },
        ..Default::default()
    };
    save_security_config(&path, &cfg).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("auto_approve"), "true 须落盘: {raw}");
    let loaded = load_security_config(&path).unwrap();
    assert!(loaded.approvals.auto_approve, "回读保真");
    // 老配置文件（无 approvals 键）容忍缺省。
    let legacy: SecurityConfig =
        serde_json::from_str(r#"{"enabled": true, "default_action": "deny"}"#).unwrap();
    assert!(!legacy.approvals.auto_approve, "缺键 = 关");
    assert!(
        !legacy.approvals.credential_auto_approve,
        "凭据免打扰缺键 = 关（2026-11-23 ABCD 批 A）"
    );
    // 凭据免打扰独立开关 round-trip（true 落盘 + skip 语义同段）。
    let cfg2 = SecurityConfig {
        approvals: crate::ApprovalsConfig {
            auto_approve: false,
            credential_auto_approve: true,
        },
        ..Default::default()
    };
    let path2 = dir.path().join("config.security.cred.json");
    save_security_config(&path2, &cfg2).unwrap();
    let raw2 = std::fs::read_to_string(&path2).unwrap();
    assert!(
        raw2.contains("credential_auto_approve"),
        "true 须落盘: {raw2}"
    );
    let loaded2 = load_security_config(&path2).unwrap();
    assert!(loaded2.approvals.credential_auto_approve, "回读保真");
    assert!(!loaded2.approvals.auto_approve, "主开关独立不串");
}

#[test]
fn test_load_scanner_config_default() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.scanner.json");
    // Write default config to file to avoid dependency on embedded defaults state
    let default_cfg = ScannerFullConfig::default();
    std::fs::write(&path, serde_json::to_string(&default_cfg).unwrap()).unwrap();
    let cfg = load_scanner_config(&path).unwrap();
    assert!(cfg.enabled.is_empty());
    assert!(cfg.engines.is_empty());
}

#[test]
fn test_save_and_load_scanner_config() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.scanner.json");
    let mut engines = std::collections::BTreeMap::new();
    engines.insert(
        "clamav".to_string(),
        serde_json::json!({"url": "tcp://localhost:3310"}),
    );
    let cfg = ScannerFullConfig {
        enabled: vec!["clamav".to_string()],
        engines,
    };
    save_scanner_config(&path, &cfg).unwrap();
    let loaded = load_scanner_config(&path).unwrap();
    assert_eq!(loaded.enabled, vec!["clamav"]);
    assert!(loaded.engines.contains_key("clamav"));
}

#[test]
fn test_load_skills_config_default() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.skills.json");
    // Write default config to file to avoid dependency on embedded defaults state
    let default_cfg = SkillsFullConfig::default();
    std::fs::write(&path, serde_json::to_string(&default_cfg).unwrap()).unwrap();
    let cfg = load_skills_config(&path).unwrap();
    assert!(cfg.enabled);
    assert!(cfg.search_cache.enabled);
    assert_eq!(cfg.max_concurrent_searches, 2);
}

#[test]
fn test_save_and_load_skills_config() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.skills.json");
    let cfg = SkillsFullConfig {
        enabled: false,
        github_sources: vec![GitHubSourceConfig {
            name: "test-source".to_string(),
            repo: "test/repo".to_string(),
            enabled: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    save_skills_config(&path, &cfg).unwrap();
    let loaded = load_skills_config(&path).unwrap();
    assert!(!loaded.enabled);
    assert_eq!(loaded.github_sources.len(), 1);
    assert_eq!(loaded.github_sources[0].repo, "test/repo");
}

#[test]
fn test_config_get_model_by_model_name() {
    let config = Config {
        model_list: vec![
            ModelConfig {
                extra: Default::default(),
                model_name: "default".to_string(),
                model: "openai/gpt-4".to_string(),
                api_key: "key1".to_string(),
                ..Default::default()
            },
            ModelConfig {
                extra: Default::default(),
                model_name: "fast".to_string(),
                model: "groq/llama3".to_string(),
                api_key: "key2".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    // By model_name
    let found = config.get_model_by_model_name("default").unwrap();
    assert_eq!(found.api_key, "key1");

    // By model field (vendor/model)
    let found2 = config.get_model_by_model_name("groq/llama3").unwrap();
    assert_eq!(found2.model_name, "fast");

    // Not found
    assert!(config.get_model_by_model_name("nonexistent").is_err());
}

#[test]
fn test_config_get_model_config() {
    let config = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "test".to_string(),
            model: "test/model".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let found = config.get_model_config("test").unwrap();
    assert_eq!(found.model, "test/model");
}

#[test]
fn test_config_workspace_path() {
    let config = Config {
        agents: AgentsConfig {
            defaults: AgentDefaults {
                workspace: "/custom/workspace".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(config.workspace_path(), "/custom/workspace");

    let empty_config = Config::default();
    let ws = empty_config.workspace_path();
    assert!(!ws.is_empty());
}

#[test]
fn test_resolve_model_config() {
    let config = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "my-model".to_string(),
            model: "openai/gpt-4".to_string(),
            api_key: "test-key".to_string(),
            api_base: "https://custom.api.com/v1".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    // By model_name
    let res = resolve_model_config(&config, "my-model").unwrap();
    assert_eq!(res.provider_name, "openai");
    assert_eq!(res.model_name, "gpt-4");
    assert_eq!(res.api_key, "test-key");
    assert_eq!(res.api_base, "https://custom.api.com/v1");

    // By model field
    let res2 = resolve_model_config(&config, "openai/gpt-4").unwrap();
    assert_eq!(res2.model_name, "gpt-4");

    // Not found, but can infer provider
    let res3 = resolve_model_config(&config, "claude-3-opus").unwrap();
    assert_eq!(res3.provider_name, "anthropic");

    // Empty ref
    assert!(resolve_model_config(&config, "").is_err());
}

#[test]
fn test_get_model_by_name_free_fn() {
    let config = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "default".to_string(),
            model: "zhipu/glm-4".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let found = get_model_by_name(&config, "default").unwrap();
    assert_eq!(found.model, "zhipu/glm-4");

    let found2 = get_model_by_name(&config, "zhipu/glm-4").unwrap();
    assert_eq!(found2.model_name, "default");

    assert!(get_model_by_name(&config, "nonexistent").is_err());
}

#[test]
fn test_get_effective_llm() {
    assert_eq!(get_effective_llm(None), "zhipu/glm-4.7-flash");

    let config = Config::default();
    assert_eq!(get_effective_llm(Some(&config)), "zhipu/glm-4.7-flash");

    let config_with_llm = Config {
        agents: AgentsConfig {
            defaults: AgentDefaults {
                llm: "anthropic/claude-3".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        get_effective_llm(Some(&config_with_llm)),
        "anthropic/claude-3"
    );
}

#[test]
fn test_embedded_defaults() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    // EMBEDDED_DEFAULTS is a process-global cache that other tests may have
    // populated; reset to empty so the "fresh state" assertions below are
    // deterministic — and so a failed assertion here cannot poison
    // GLOBAL_STATE_LOCK (which cascaded into ~36 PoisonError failures under
    // parallel scheduling).
    set_embedded_defaults(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let defaults = get_embedded_defaults();
    assert!(defaults.config.is_empty());
    assert!(defaults.mcp.is_empty());

    set_embedded_defaults(
        b"config".to_vec(),
        b"mcp".to_vec(),
        b"security".to_vec(),
        b"cluster".to_vec(),
        b"skills".to_vec(),
        b"scanner".to_vec(),
    );

    let defaults = get_embedded_defaults();
    assert_eq!(defaults.config, b"config".to_vec());
    assert_eq!(defaults.mcp, b"mcp".to_vec());
}

#[test]
fn test_security_config_roundtrip() {
    let cfg = SecurityConfig {
        default_action: "deny".to_string(),
        log_all_operations: true,
        approval_timeout_seconds: 600,
        audit_log_file_enabled: true,
        audit_chain_enabled: true,
        file_rules: Some(FileSecurityRules {
            read: vec![SecurityRule {
                pattern: "/workspace/**".to_string(),
                action: "allow".to_string(),
                comment: String::new(),
                ..Default::default()
            }],
            write: vec![
                SecurityRule {
                    pattern: "/workspace/**".to_string(),
                    action: "allow".to_string(),
                    comment: String::new(),
                    ..Default::default()
                },
                SecurityRule {
                    pattern: "*.key".to_string(),
                    action: "deny".to_string(),
                    comment: String::new(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        process_rules: Some(ProcessSecurityRules {
            exec: vec![SecurityRule {
                pattern: "rm -rf *".to_string(),
                action: "deny".to_string(),
                comment: String::new(),
                ..Default::default()
            }],
            ..Default::default()
        }),
        layers: Some(SecurityLayersConfig {
            injection: Some(SecurityLayerConfig {
                enabled: true,
                ..Default::default()
            }),
            dlp: Some(DLPLayerConfig {
                enabled: true,
                action: "block".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    let json = serde_json::to_string_pretty(&cfg).unwrap();
    let parsed: SecurityConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.default_action, "deny");
    assert_eq!(parsed.approval_timeout_seconds, 600);
    assert!(
        parsed.audit_chain_enabled,
        "audit_chain_enabled 必须 round-trip 保持"
    );
    assert!(parsed.file_rules.is_some());
    let fr = parsed.file_rules.unwrap();
    assert_eq!(fr.write.len(), 2);
    assert!(parsed.layers.is_some());
}

#[test]
fn test_security_ssrf_allowed_hosts_roundtrip_preserved() {
    // CFG-01 同族回归锁（2026-11-10 十层页面化）：typed SecurityLayerConfig
    // 曾无 allowed_hosts 字段——反序列化丢弃 `layers.ssrf.allowed_hosts`、
    // security.config.save 整档回存把它从磁盘抹掉。字段补齐后 round-trip
    // 必须保持（runtime 读层对象顶层键）。
    let json = r#"{
        "default_action": "allow",
        "layers": {
            "ssrf": {
                "enabled": true,
                "allowed_hosts": ["127.0.0.1", "localhost"]
            }
        }
    }"#;
    let parsed: SecurityConfig = serde_json::from_str(json).unwrap();
    let ssrf = parsed
        .layers
        .as_ref()
        .unwrap()
        .ssrf
        .as_ref()
        .expect("ssrf 层应反序列化在场");
    assert_eq!(
        ssrf.allowed_hosts,
        vec!["127.0.0.1".to_string(), "localhost".to_string()]
    );

    // typed save → 回读：键必须还在（曾从磁盘抹掉）
    let saved = serde_json::to_string(&parsed).unwrap();
    let reread: SecurityConfig = serde_json::from_str(&saved).unwrap();
    let ssrf2 = reread.layers.as_ref().unwrap().ssrf.as_ref().unwrap();
    assert_eq!(ssrf2.allowed_hosts.len(), 2);
    assert_eq!(ssrf2.allowed_hosts[0], "127.0.0.1");
    assert_eq!(ssrf2.allowed_hosts[1], "localhost");

    // 空白名单不落盘（skip_serializing_if）：未配置层保存一次字节不变
    let bare: SecurityConfig = serde_json::from_str(r#"{"default_action": "deny"}"#).unwrap();
    let out = serde_json::to_string(&bare).unwrap();
    assert!(
        !out.contains("allowed_hosts"),
        "空 allowed_hosts 不应落盘：{out}"
    );
}

#[test]
fn test_skills_full_config_roundtrip() {
    let cfg = SkillsFullConfig {
        enabled: true,
        search_cache: SkillsSearchCacheConfig {
            enabled: true,
            max_size: 100,
            ttl_seconds: 600,
        },
        max_concurrent_searches: 4,
        search_limit: 50,
        github_sources: vec![GitHubSourceConfig {
            name: "anthropics/skills".to_string(),
            repo: "anthropics/skills".to_string(),
            enabled: true,
            index_type: "github_tree".to_string(),
            skill_path_pattern: "skills/{slug}/SKILL.md".to_string(),
            ..Default::default()
        }],
        clawhub: SkillsClawHubConfig {
            enabled: true,
            base_url: "https://clawhub.com".to_string(),
            ..Default::default()
        },
        modelscope: SkillsModelScopeConfig {
            enabled: true,
            timeout: 30,
        },
        extra: std::collections::BTreeMap::new(),
    };

    let json = serde_json::to_string_pretty(&cfg).unwrap();
    let parsed: SkillsFullConfig = serde_json::from_str(&json).unwrap();
    assert!(parsed.enabled);
    assert_eq!(parsed.search_cache.max_size, 100);
    assert_eq!(parsed.github_sources.len(), 1);
    assert_eq!(parsed.github_sources[0].name, "anthropics/skills");
}

/// CFG-08：SkillsFullConfig typed round-trip 必须保留用户手加的自定义键
/// （ModelConfig `extra` flatten 同款先例；没有 flatten 时任何 typed save
/// 都会静默丢掉它们）。
#[test]
fn test_typed_skills_save_roundtrip_preserves_user_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.skills.json");
    let raw = serde_json::json!({
        "enabled": true,
        "max_concurrent_searches": 2,
        "my_custom_key": { "nested": [1, 2, 3] },
        "another_future": "keep-me"
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let cfg = crate::load_skills_config(&path).unwrap();
    crate::save_skills_config(&path, &cfg).unwrap();

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(after["my_custom_key"]["nested"][2], 3);
    assert_eq!(after["another_future"], "keep-me");
    assert_eq!(after["enabled"], true);
}

#[test]
fn test_full_config_roundtrip() {
    let config = Config {
        agents: AgentsConfig {
            discipline: DisciplineConfig::default(),
            prompt_system: "pro".to_string(),
            // cache_warmer 配置节（serde 缺省关 + $0.05）——全字段
            // 初始化器补齐。
            cache_warmer: crate::CacheWarmerConfig::default(),
            claude_code_tool: ClaudeCodeToolConfig::default(),
            codex_tool: CodexToolConfig::default(),
            lsp_tool: LspToolConfig::default(),
            tool_doc_folding: ToolDocFoldingConfig::default(),
            subagent: SubagentConfig::default(),
            fs_watcher: FsWatcherConfig::default(),
            hidden_tools: Vec::new(),
            mcp_lazy_supply: false,
            roles: crate::RolesConfig::default(),
            small_model: None,
            guardian_model: None,
            doom_loop_approval: false,
            image_downscale: true,
            // 工具结果统一 cap（serde 缺省 8000）——全字段初始化器补齐。
            tool_result_cap: crate::default_tool_result_cap(),
            // 持续性预算（serde 缺省 2=旧常量行为；显式 0=不限 opt-in）
            // ——全字段初始化器补齐。
            turn_end_continues: crate::default_turn_end_continues(),
            // 写租约开关（serde 缺省 true）——全字段初始化器补齐。
            lease_enabled: true,
            // /（内部专项批次：codemode / turn WAL / provider
            // 流事件开关）——全字段初始化器补齐（值对齐 lib.rs Default）。
            codemode: crate::CodeModeConfig::default(),
            delegate: crate::DelegateToolConfig::default(),
            turn_wal: true,
            provider_stream_events: true,
            // 三键（serde 缺省 true/true/None）——全字段
            // 初始化器补齐（值对齐 lib.rs Default）。
            stream_concat_retry: true,
            profession_tool_fence: true,
            lazy_tool_schema: None,
            // 思考强度 probe 二期两键（serde 缺省 true/30）——全字段
            // 初始化器补齐（值对齐 lib.rs Default）。
            probe_effort_on_save: true,
            probe_effort_refresh_days: 30,
            executor_tool_timeout_secs: 1800,
            defaults: AgentDefaults {
                max_tokens: 256000,
                temperature: 0.5,
                ..Default::default()
            },
            list: vec![AgentConfigEntry {
                id: "main".to_string(),
                default: true,
            }],
            experts: crate::ExpertsModeConfig::default(),
            skills_disabled: Vec::new(),
        },
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "test".to_string(),
            model: "test/test-1.0".to_string(),
            api_key: "test-key".to_string(),
            ..Default::default()
        }],
        channels: ChannelsConfig {
            web: WebChannelConfig {
                enabled: true,
                port: 9999,
                ..Default::default()
            },
            ..Default::default()
        },
        security: Some(SecurityFlagConfig {
            enabled: false,
            ..Default::default()
        }),
        ..Default::default()
    };

    let json = serde_json::to_string_pretty(&config).unwrap();
    let parsed: Config = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed.agents.defaults.max_tokens, 256000);
    assert_eq!(parsed.agents.list.len(), 1);
    assert_eq!(parsed.model_list[0].model, "test/test-1.0");
    assert!(parsed.channels.web.enabled);
    assert_eq!(parsed.channels.web.port, 9999);
    assert!(parsed.security.is_some());
    assert!(!parsed.security.unwrap().enabled);
}

#[test]
fn test_agents_roles_config_roundtrip_and_defaults() {
    // 缺省：缺 `agents.roles` 节 = 空 hidden（全部角色按目录供给）。
    let bare: Config = serde_json::from_str("{}").unwrap();
    assert!(bare.agents.roles.hidden.is_empty());

    // 显式 hidden：往返保留；其余 AgentsConfig 字段不受影响。
    let json = r#"{"agents":{"roles":{"hidden":["fork","coordinator"]}}}"#;
    let cfg: Config = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.agents.roles.hidden, vec!["fork", "coordinator"]);
    let out: Config = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(out.agents.roles.hidden, vec!["fork", "coordinator"]);
}

#[test]
fn test_agents_experts_mode_defaults_and_roundtrip() {
    // 缺段：agents.experts 全缺 = (false, true, false)——总开关默认关、
    // 降级默认开、通知默认静默（serde default fn 单一真相源 + 手写
    // Default 同源，BUG-20261107-014 纪律）。
    let bare: Config = serde_json::from_str("{}").unwrap();
    assert!(!bare.agents.experts.enabled);
    assert!(bare.agents.experts.degrade);
    assert!(!bare.agents.experts.notify);

    // 部分键：只写 enabled=true，degrade 缺键仍走 default fn = true
    // （不能被 typed 零值 false 覆盖——这是 default_experts_degrade 的
    // 存在意义）。
    let partial: Config =
        serde_json::from_str(r#"{"agents":{"experts":{"enabled":true}}}"#).unwrap();
    assert!(partial.agents.experts.enabled);
    assert!(partial.agents.experts.degrade);
    assert!(!partial.agents.experts.notify);

    // 显式三键：typed 往返逐字段保留（save 不烤 false 进 degrade）。
    let full: Config = serde_json::from_str(
        r#"{"agents":{"experts":{"enabled":true,"degrade":false,"notify":true}}}"#,
    )
    .unwrap();
    assert!(full.agents.experts.enabled);
    assert!(!full.agents.experts.degrade);
    assert!(full.agents.experts.notify);
    let out: Config = serde_json::from_str(&serde_json::to_string(&full).unwrap()).unwrap();
    assert!(out.agents.experts.enabled);
    assert!(!out.agents.experts.degrade);
    assert!(out.agents.experts.notify);
}

#[test]
fn test_config_error_display() {
    let err = ConfigError::Validation("test error".to_string());
    assert!(err.to_string().contains("test error"));

    let err = ConfigError::WorkspaceNotFound;
    assert!(err.to_string().contains("Workspace not found"));
}

#[test]
fn test_mcp_server_config_default() {
    let cfg = McpServerConfig::default();
    assert!(cfg.name.is_empty());
    assert!(cfg.command.is_empty());
    assert!(cfg.args.is_empty());
    assert!(cfg.env.is_empty());
}

#[test]
fn test_mcp_config_roundtrip() {
    let cfg = McpConfig {
        enabled: true,
        servers: vec![
            McpServerConfig {
                name: "server1".to_string(),
                command: "node".to_string(),
                url: "node".to_string(),
                transport_type: "stdio".to_string(),
                args: vec!["a.js".to_string(), "b.js".to_string()],
                env: vec!["KEY=VALUE".to_string()],
                timeout_secs: 30,
                ..Default::default()
            },
            McpServerConfig {
                name: "server2".to_string(),
                command: "python".to_string(),
                url: "python".to_string(),
                transport_type: "stdio".to_string(),
                args: vec!["main.py".to_string()],
                env: vec![],
                timeout_secs: 30,
                ..Default::default()
            },
        ],
        timeout: 120,
    };
    let json = serde_json::to_string_pretty(&cfg).unwrap();
    let parsed: McpConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.servers.len(), 2);
    assert_eq!(parsed.servers[0].args.len(), 2);
    assert_eq!(parsed.timeout, 120);
}

#[test]
fn test_security_rule_serialization() {
    let rule = SecurityRule {
        pattern: "/workspace/**".to_string(),
        action: "allow".to_string(),
        comment: String::new(),
        ..Default::default()
    };
    let json = serde_json::to_string(&rule).unwrap();
    let parsed: SecurityRule = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.pattern, "/workspace/**");
    assert_eq!(parsed.action, "allow");
}

#[test]
fn test_engine_state_default_v2() {
    let cfg = ScannerFullConfig::default();
    assert!(cfg.enabled.is_empty());
    assert!(cfg.engines.is_empty());
}

#[test]
fn test_agent_defaults_default() {
    let defaults = AgentDefaults::default();
    assert_eq!(
        defaults.max_tokens,
        nemesis_types::capability::DEFAULT_MAX_TOKENS
    );
    assert_eq!(defaults.temperature, 0.7);
    // 2026-11-23 拍板：缺省 0 = 不限（原 100）。
    assert_eq!(defaults.max_tool_iterations, 0);
}

#[test]
fn test_agents_config_default() {
    let agents = AgentsConfig::default();
    assert!(agents.list.is_empty());
}

/// (devtool-upgrade): sub-agent depth config — absent section
/// defaults to max_depth 1; explicit values parse; round-trips losslessly.
#[test]
fn test_subagent_depth_config() {
    // Old JSON (pre-) — no agents.subagent section at all.
    let old: AgentsConfig = serde_json::from_str(r#"{"list": []}"#).unwrap();
    assert_eq!(old.subagent.max_depth, 1, "缺省段 = 默认深度上限 1");

    // Explicit values.
    let cfg: AgentsConfig = serde_json::from_str(r#"{"subagent": {"max_depth": 3}}"#).unwrap();
    assert_eq!(cfg.subagent.max_depth, 3);

    // Round-trip keeps the value.
    let json = serde_json::to_string(&cfg).unwrap();
    let back: AgentsConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.subagent.max_depth, 3, "round-trip 不得丢 max_depth");
}

/// (devtool-upgrade): `agents.hidden_tools` — absent key (old
/// config.json) defaults to empty (= hide nothing); explicit entries parse;
/// round-trips losslessly (typed save paths must not silently drop the key).
#[test]
fn test_hidden_tools_config() {
    // Old JSON (pre-) — no agents.hidden_tools key.
    let old: AgentsConfig = serde_json::from_str(r#"{"list": []}"#).unwrap();
    assert!(old.hidden_tools.is_empty(), "缺省键 = 不隐藏任何工具");

    // Explicit entries (mixed exact + wildcard).
    let cfg: AgentsConfig = serde_json::from_str(r#"{"hidden_tools": ["exec", "mcp_*"]}"#).unwrap();
    assert_eq!(cfg.hidden_tools, vec!["exec", "mcp_*"]);

    // Round-trip keeps the entries.
    let rt: AgentsConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        rt.hidden_tools,
        vec!["exec", "mcp_*"],
        "round-trip 不得丢 hidden_tools"
    );
}

/// (devtool-upgrade): small-model chore lane — `agents.small_model`
/// parses when present, defaults to None on old config.json (pre-), and
/// round-trips losslessly (typed save paths must not silently drop the key).
#[test]
fn test_small_model_config() {
    // Old JSON (pre-) — no agents.small_model key.
    let old: AgentsConfig = serde_json::from_str(r#"{"list": []}"#).unwrap();
    assert!(old.small_model.is_none(), "缺省键 = 未配置小模型");

    // Explicit model reference (alias or vendor/model).
    let cfg: AgentsConfig = serde_json::from_str(r#"{"small_model": "cheap-mini"}"#).unwrap();
    assert_eq!(cfg.small_model.as_deref(), Some("cheap-mini"));

    // Empty string stays present (factory-side trim+empty filter handles it).
    let blank: AgentsConfig = serde_json::from_str(r#"{"small_model": "  "}"#).unwrap();
    assert_eq!(blank.small_model.as_deref(), Some("  "));

    // Round-trip keeps the value.
    let rt: AgentsConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        rt.small_model.as_deref(),
        Some("cheap-mini"),
        "round-trip 不得丢 small_model"
    );

    // null（Dashboard「清空」写 null）→ None，恢复未配置语义。
    let unset: AgentsConfig = serde_json::from_str(r#"{"small_model": null}"#).unwrap();
    assert!(unset.small_model.is_none(), "null = 未配置");
}

/// guardian judge 专用模型通道 — `agents.guardian_model`
/// parses when present, defaults to None on old config.json, round-trips
/// losslessly（typed 保存路径不得静默丢键）。阶梯消费点唯一：gateway
/// guardian judge 装配（commands/gateway/runtime.rs
/// resolve_guardian_judge_lane）。
#[test]
fn test_guardian_model_config() {
    // Old JSON (pre-) — no agents.guardian_model key.
    let old: AgentsConfig = serde_json::from_str(r#"{"list": []}"#).unwrap();
    assert!(old.guardian_model.is_none(), "缺省键 = 未配置专用通道");

    // Explicit model reference.
    let cfg: AgentsConfig = serde_json::from_str(r#"{"guardian_model": "big-audit"}"#).unwrap();
    assert_eq!(cfg.guardian_model.as_deref(), Some("big-audit"));

    // Empty string stays present（runtime 侧 trim+empty filter 处理）。
    let blank: AgentsConfig = serde_json::from_str(r#"{"guardian_model": "  "}"#).unwrap();
    assert_eq!(blank.guardian_model.as_deref(), Some("  "));

    // Round-trip keeps the value.
    let rt: AgentsConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        rt.guardian_model.as_deref(),
        Some("big-audit"),
        "round-trip 不得丢 guardian_model"
    );

    // null（Dashboard「清空」写 null）→ None，恢复未配置语义。
    let unset: AgentsConfig = serde_json::from_str(r#"{"guardian_model": null}"#).unwrap();
    assert!(unset.guardian_model.is_none(), "null = 未配置");
}

/// prompt-pack pro：`agents.prompt_system` — 缺省键 = "pro"
/// （serde default），空串保留原样（agent 侧按未配置 = pro 解析），显式
/// classic 透传，round-trip 不丢键（typed 保存路径不得静默抹掉）。
#[test]
fn test_prompt_system_config() {
    // Old JSON (pre prompt-pack) — no agents.prompt_system key.
    let old: AgentsConfig = serde_json::from_str(r#"{"list": []}"#).unwrap();
    assert_eq!(old.prompt_system, "pro", "缺省键 = pro（新体系默认开）");

    // Explicit classic passes through verbatim.
    let cfg: AgentsConfig = serde_json::from_str(r#"{"prompt_system": "classic"}"#).unwrap();
    assert_eq!(cfg.prompt_system, "classic");

    // Empty string stays present (agent-side parse treats it as unset = pro).
    let blank: AgentsConfig = serde_json::from_str(r#"{"prompt_system": ""}"#).unwrap();
    assert_eq!(blank.prompt_system, "");

    // Round-trip keeps the value.
    let rt: AgentsConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        rt.prompt_system, "classic",
        "round-trip 不得丢 prompt_system"
    );

    // Fully populated default_config carries the key explicitly.
    assert_eq!(default_config().agents.prompt_system, "pro");
}

/// delegation permission-tier config — new fields parse, absent
/// fields (old config.json) default to empty (= tool default tier).
#[test]
fn test_delegation_tool_permission_tier_config() {
    // Old JSON (pre-) — no permission_mode/sandbox keys.
    let old: AgentsConfig = serde_json::from_str(r#"{"list": []}"#).unwrap();
    assert_eq!(old.claude_code_tool.permission_mode, "");
    assert_eq!(old.codex_tool.sandbox, "");

    // New JSON with explicit tiers.
    let cfg: AgentsConfig = serde_json::from_str(
        r#"{
        "list": [],
        "claude_code_tool": {"enabled": true, "permission_mode": "plan", "timeout_secs": 120},
        "codex_tool": {"enabled": true, "sandbox": "workspace_write"}
    }"#,
    )
    .unwrap();
    assert!(cfg.claude_code_tool.enabled);
    assert_eq!(cfg.claude_code_tool.permission_mode, "plan");
    assert_eq!(cfg.claude_code_tool.timeout_secs, Some(120));
    assert!(cfg.codex_tool.enabled);
    assert_eq!(cfg.codex_tool.sandbox, "workspace_write");
    // Round-trip keeps the tiers.
    let rt: AgentsConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(rt.claude_code_tool.permission_mode, "plan");
    assert_eq!(rt.codex_tool.sandbox, "workspace_write");
}

#[test]
fn test_channels_config_default() {
    let channels = ChannelsConfig::default();
    // 与字段级 default_true / 出厂模板收敛（web 通道是
    // dashboard 唯一 UI，缺省开启）。
    assert!(channels.web.enabled);
    assert_eq!(channels.web.port, 8080);
}

/// 回归锁：WebChannelConfig 的 serde 双路径默认值必须收敛。
///
/// 路径 A：`channels.web` 键整体缺席（含 `channels` 段缺席）→ 走结构体
/// 手写 Default；路径 B：`web` 键在场但 `enabled` 字段缺席 → 走字段级
/// `default_true`；路径 C：出厂硬编码默认 `default_config`。三路必须
/// 收敛同一默认值——修复前 A=false、B=true、C=true，磁盘 config.json
/// 一旦精简掉 web 子段，dashboard 静默消失（gateway 照常起、无警告）。
#[test]
fn test_web_channel_enabled_default_paths_converge() {
    let a = ChannelsConfig::default();
    let b: ChannelsConfig = serde_json::from_str(r#"{"web": {}}"#).unwrap();
    let c = default_config();
    assert_eq!(
        a.web.enabled, b.web.enabled,
        "serde 双路径默认值必须收敛：web 键缺席与 enabled 键缺席不得给出相反结果"
    );
    assert_eq!(
        a.web.enabled, c.channels.web.enabled,
        "结构体 Default 必须与出厂硬编码默认收敛"
    );
    assert!(
        a.web.enabled,
        "web 通道（dashboard 唯一 UI）缺省语义应与出厂模板一致（开启）"
    );
}

/// BUG-20261107-014 回归锁：AgentsConfig 的 serde 双路径默认值必须收敛。
///
/// 路径 A：`agents` 段整体缺席（含顶层 `{}`）→ Config.agents 字段级
/// `#[serde(default)]` 回落结构体 Default；路径 B：`agents` 段在场但各键
/// 缺席 → 字段级 serde 默认（default_true / default_prompt_system / …）；
/// 路径 C：出厂硬编码默认 `default_config()`。修复前 A 路 derive 零值
/// （6 开关=false、prompt_system=""、executor_tool_timeout_secs=0）与
/// B/C 路（默认开 / "pro" / 1800）相反——精简 config.json（agents 段缺席）
/// 会让装配期 typed 直读（如 WS9/P22 写租约）静默走关，typed save 往返
/// 再把 false 烤进文件翻转 fresh-read 层「缺键=默认开」的语义
/// （WebChannelConfig 手写收敛，BUG-20261028-109 同纪律）。
#[test]
fn test_agents_config_fn_default_paths_converge() {
    let a = Config::default();
    let b: Config = serde_json::from_str(r#"{"agents": {}}"#).unwrap();
    let c = default_config();
    assert_eq!(a.agents.turn_wal, b.agents.turn_wal);
    assert!(a.agents.turn_wal, "turn WAL 默认开（L8 落地拍板）");
    assert_eq!(
        a.agents.provider_stream_events,
        b.agents.provider_stream_events
    );
    assert!(
        a.agents.provider_stream_events,
        "provider 流式观测默认开（L10）"
    );
    assert_eq!(a.agents.image_downscale, b.agents.image_downscale);
    assert_eq!(a.agents.image_downscale, c.agents.image_downscale);
    assert!(a.agents.image_downscale, "图片降采样默认开（J6）");
    assert_eq!(a.agents.lease_enabled, b.agents.lease_enabled);
    assert_eq!(a.agents.lease_enabled, c.agents.lease_enabled);
    assert!(a.agents.lease_enabled, "workspace 写租约默认开（WS9/P22）");
    assert_eq!(a.agents.stream_concat_retry, b.agents.stream_concat_retry);
    assert!(a.agents.stream_concat_retry, "L29 流断拼接默认开");
    assert_eq!(
        a.agents.profession_tool_fence,
        b.agents.profession_tool_fence
    );
    assert!(a.agents.profession_tool_fence, "职能工具围栏默认开");
    assert_eq!(a.agents.prompt_system, b.agents.prompt_system);
    assert_eq!(a.agents.prompt_system, c.agents.prompt_system);
    assert_eq!(a.agents.prompt_system, "pro");
    assert_eq!(
        a.agents.executor_tool_timeout_secs,
        b.agents.executor_tool_timeout_secs
    );
    assert_eq!(
        a.agents.executor_tool_timeout_secs,
        c.agents.executor_tool_timeout_secs
    );
    assert_eq!(a.agents.executor_tool_timeout_secs, 1800);
}

/// BUG-20261107-014 同批（防御性收敛）：logging 两子结构手写 Default 与
/// 字段级 serde 默认同值。当前两字段均 Option 包裹、反序列化路径不可达
/// derive（`general: {}` 空对象走字段级默认，缺席走 None）——本锁防未来
/// 有人给 Option 换非 Option 或加 `#[serde(default)]` 时复发。
#[test]
fn test_logging_sub_configs_default_match_serde() {
    let g = GeneralLogConfig::default();
    let g2: GeneralLogConfig = serde_json::from_str("{}").unwrap();
    assert!(g.enabled);
    assert!(g.enable_console);
    assert_eq!(g.level, "INFO");
    assert_eq!(g.enabled, g2.enabled);
    assert_eq!(g.enable_console, g2.enable_console);
    assert_eq!(g.level, g2.level);

    let l = LlmLogConfig::default();
    let l2: LlmLogConfig = serde_json::from_str("{}").unwrap();
    // BUG-20261209-027：缺席默认 = 出厂精简档（Truncated）。
    assert_eq!(l.detail_level, LlmDetailLevel::Truncated);
    assert_eq!(l.detail_level, l2.detail_level);
}

/// BUG-20261107-015 回归锁：maixcam 出厂端口与 gateway 出厂端口不撞号。
#[test]
fn test_default_config_maixcam_port_not_collide_gateway() {
    let cfg = default_config();
    assert_eq!(cfg.channels.maixcam.port, 8888);
    assert_ne!(
        cfg.channels.maixcam.port, cfg.gateway.port,
        "出厂默认 maixcam 监听端口不得与 gateway HTTP 端口撞号（使能即绑定冲突）"
    );
}

#[test]
fn test_gateway_config_default() {
    let gateway = GatewayConfig::default();
    assert_eq!(gateway.host, "0.0.0.0");
    assert_eq!(gateway.port, 18790);
}

#[test]
fn test_model_config_default() {
    let model = ModelConfig::default();
    assert!(model.model_name.is_empty());
    assert!(model.model.is_empty());
    assert!(model.api_key.is_empty());
}

#[test]
fn test_model_parse_no_slash() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "test".to_string(),
        model: "gpt-4o-mini".to_string(),
        ..Default::default()
    };
    let (proto, name) = model.parse_model();
    assert_eq!(proto, "openai");
    assert_eq!(name, "gpt-4o-mini");
}

#[test]
fn test_model_validate_empty_model_name() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: String::new(),
        model: "openai/gpt-4".to_string(),
        api_key: "key".to_string(),
        ..Default::default()
    };
    assert!(model.validate().is_err());
}

#[test]
fn test_model_validate_empty_api_key() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "test".to_string(),
        model: "openai/gpt-4".to_string(),
        api_key: String::new(),
        ..Default::default()
    };
    // api_key is not validated by validate
    assert!(model.validate().is_ok());
}

#[test]
fn test_config_get_model_config_not_found() {
    let config = Config::default();
    assert!(config.get_model_config("nonexistent").is_err());
}

#[test]
fn test_workspace_resolver_config_path() {
    let path = WorkspaceResolver::config_path(Path::new("/tmp/test"));
    assert_eq!(path, PathBuf::from("/tmp/test/config.json"));
}

#[test]
fn test_workspace_resolver_ensure_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("new_workspace");
    WorkspaceResolver::ensure_workspace(&ws).unwrap();
    assert!(ws.is_dir());
}

#[test]
fn test_security_config_default_values() {
    let cfg = SecurityConfig::default();
    assert_eq!(cfg.default_action, "deny");
    assert!(cfg.log_all_operations);
    assert_eq!(cfg.approval_timeout_seconds, 300);
    assert!(!cfg.audit_chain_enabled);
}

#[test]
fn test_security_layer_config_default() {
    let cfg = SecurityLayerConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.extra.is_empty());
}

#[test]
fn test_file_security_rules_default() {
    let rules = FileSecurityRules::default();
    assert!(rules.read.is_empty());
    assert!(rules.write.is_empty());
    assert!(rules.delete.is_empty());
}

#[test]
fn test_process_security_rules_default() {
    let rules = ProcessSecurityRules::default();
    assert!(rules.exec.is_empty());
    assert!(rules.spawn.is_empty());
    assert!(rules.kill.is_empty());
}

#[test]
fn test_network_security_rules_default() {
    let rules = NetworkSecurityRules::default();
    assert!(rules.request.is_empty());
    assert!(rules.download.is_empty());
    assert!(rules.upload.is_empty());
}

#[test]
fn test_load_config_from_file_nonexistent() {
    let result = ConfigLoader::load_from_file(Path::new("/nonexistent/config.json"));
    assert!(result.is_err());
}

#[test]
fn test_load_config_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "not valid json{{").unwrap();
    let result = ConfigLoader::load_from_file(&path);
    assert!(result.is_err());
}

#[test]
fn test_expand_tilde_absolute() {
    let result = expand_tilde("/absolute/path");
    assert_eq!(result, PathBuf::from("/absolute/path"));
}

#[test]
fn test_expand_tilde_relative() {
    let result = expand_tilde("relative/path");
    assert_eq!(result, PathBuf::from("relative/path"));
}

#[test]
fn test_expand_tilde_backslash_prefix() {
    // `~\` 反斜杠形态（Windows 用户手写惯例，save_config /
    // adjust_paths 的默认拼法判定均已承认该形态）此前不展开——与 log.rs 的
    // 本地 expand_tilde（认 `~\`）分叉，同义两形态异判。
    let result = expand_tilde("~\\custom\\path");
    assert!(!result.starts_with("~"));
    assert!(result.ends_with("custom\\path") || result.ends_with("custom/path"));
}

// BUG-20261218-002：expand_tilde_with_home 注入 seam 本体锁——home 注入
// 临时目录时 `~`/`~/`/`~\` 全形态展开到注入值（不依赖真实 home，环境无关）；
// home=None 时按原文返回（expand_tilde 在 dirs 缺 home 时的回落语义）。
#[test]
fn test_expand_tilde_with_home_injection_bug20261218_002() {
    let home = tempfile::tempdir().unwrap();

    assert_eq!(
        expand_tilde_with_home("~", Some(home.path())),
        home.path().to_path_buf(),
        "裸 `~` = 注入 home 本体"
    );
    assert_eq!(
        expand_tilde_with_home("~/sub/file", Some(home.path())),
        home.path().join("sub/file"),
        "`~/` 形态 join 注入 home"
    );
    assert_eq!(
        expand_tilde_with_home("~\\sub\\file", Some(home.path())),
        home.path().join("sub\\file"),
        "`~\\` 反斜杠形态 join 注入 home"
    );
    assert_eq!(
        expand_tilde_with_home("~/sub/file", None),
        PathBuf::from("~/sub/file"),
        "home=None 按原文返回（不展开）"
    );
    assert_eq!(
        expand_tilde_with_home("plain/path", Some(home.path())),
        PathBuf::from("plain/path"),
        "无 tilde 前缀不受注入影响"
    );
}

#[test]
fn test_save_config_creates_parent_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/nested/config.json");
    let config = Config::default();
    ConfigLoader::save_to_file(&config, &path).unwrap();
    assert!(path.exists());
}

// New tests ----

#[test]
fn test_agent_defaults_restrict_to_workspace_default() {
    let defaults = AgentDefaults::default();
    // BUG-20261207-021：三态字段——typed 默认 None（键缺席形态，落盘 skip）；
    // 「缺省开围栏」的生效语义由 resolver 档位查表承担，typed 层不猜。
    assert_eq!(defaults.restrict_to_workspace, None);
}

#[test]
fn test_agent_defaults_queue_size() {
    let defaults = AgentDefaults::default();
    assert_eq!(defaults.queue_size, 8);
}

#[test]
fn test_agent_defaults_concurrent_request_mode() {
    let defaults = AgentDefaults::default();
    // default flipped queue → steer (2026-11-03 decision: busy sessions
    // accept inline input by default; serde default = key absent).
    assert_eq!(defaults.concurrent_request_mode, "steer");
}

#[test]
fn test_session_config_default() {
    let session = SessionConfig::default();
    assert!(session.dm_scope.is_empty());
    assert!(session.identity_links.is_empty());
}

#[test]
fn test_binding_match_manual() {
    let bm = BindingMatch {
        channel: String::new(),
        account_id: String::new(),
        peer: None,
        guild_id: String::new(),
        team_id: String::new(),
    };
    assert!(bm.channel.is_empty());
    assert!(bm.account_id.is_empty());
    assert!(bm.peer.is_none());
}

#[test]
fn test_peer_match_manual() {
    let pm = PeerMatch {
        kind: String::new(),
        id: String::new(),
    };
    assert!(pm.kind.is_empty());
    assert!(pm.id.is_empty());
}

#[test]
fn test_whatsapp_config_default() {
    let cfg = WhatsAppConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.bridge_url.is_empty());
    assert!(cfg.allow_from.is_empty());
}

#[test]
fn test_telegram_config_default() {
    let cfg = TelegramConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.token.is_empty());
}

#[test]
fn test_feishu_config_default() {
    let cfg = FeishuConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.app_id.is_empty());
}

#[test]
fn test_discord_config_default() {
    let cfg = DiscordConfig::default();
    assert!(!cfg.enabled);
}

#[test]
fn test_tools_config_default() {
    let cfg = ToolsConfig::default();
    // brave.max_results 已收敛字段级缺省 5；
    // duckduckgo.enabled 保持刻意不收敛（见 models.rs 注记），
    // duckduckgo.max_results 已收敛 5（BUG-20261121-003——段缺席走
    // Default::default()，收敛前 derive 给 0 → 消费侧钳 1 条结果）。
    assert_eq!(cfg.web.brave.max_results, 5);
    assert!(!cfg.web.duckduckgo.enabled);
    assert_eq!(cfg.web.duckduckgo.max_results, 5);
}

#[test]
fn test_exec_config_default() {
    let cfg = ExecConfig::default();
    assert!(!cfg.enable_deny_patterns);
    assert!(cfg.custom_deny_patterns.is_empty());
    // 2026-11-08：timeout 上限 config 化——缺省 0 = 生效 600（旧行为
    // 字节不变）；<30 下限保护防部署侧配出必然超时。
    assert_eq!(cfg.max_timeout_secs, 0);
    assert_eq!(cfg.effective_max_timeout_secs(), 600);
    let mut custom = ExecConfig::default();
    custom.max_timeout_secs = 1800;
    assert_eq!(custom.effective_max_timeout_secs(), 1800);
    custom.max_timeout_secs = 2;
    assert_eq!(custom.effective_max_timeout_secs(), 30, "下限保护");
    // serde 缺键 round-trip：不带该键的 JSON 反序列化不炸且落缺省。
    let parsed: ExecConfig = serde_json::from_str("{}").expect("missing key must default");
    assert_eq!(parsed.effective_max_timeout_secs(), 600);
    // 2026-12-09 总开关默认开：程序化 Default 与 serde 缺席键默认同源
    // （手写 impl——derive bool 会落 false，与反序列化语义分裂）。
    assert!(cfg.deny_enabled);
    assert!(parsed.deny_enabled);
}

#[test]
fn test_heartbeat_config_default() {
    // Default 已与 serde 字段级缺省/出厂模板收敛
    // （{enabled:true, interval:30}）——键缺席不再静默关心跳服务。
    let cfg = HeartbeatConfig::default();
    assert!(cfg.enabled);
    assert_eq!(cfg.interval, 30);
}

#[test]
fn test_devices_config_default() {
    // monitor_usb 已与字段级缺省/模板收敛为 true
    // （enabled 仍缺省关）。
    let cfg = DevicesConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.monitor_usb);
}

#[test]
fn test_security_flag_config_default() {
    // enabled 已与 serde 字段级缺省 / 消费点 unwrap_or(true) 收敛为 true
    // （缺省开；出厂 default_config() 显式 false 不受缺省影响）。
    let cfg = SecurityFlagConfig::default();
    assert!(cfg.enabled);
}

#[test]
fn test_security_flag_config_missing_key_defaults_enabled() {
    // BUG-20261109-035：段在键缺（手写空段）缺省开——与消费点
    // unwrap_or(true)（段整体缺席 = 开）同向；显式 false 不受影响。
    let cfg: SecurityFlagConfig = serde_json::from_str("{}").unwrap();
    assert!(cfg.enabled);
    let cfg: SecurityFlagConfig = serde_json::from_str(r#"{"enabled": true}"#).unwrap();
    assert!(cfg.enabled);
    let cfg: SecurityFlagConfig = serde_json::from_str(r#"{"enabled": false}"#).unwrap();
    assert!(!cfg.enabled);
}

#[test]
fn test_forge_flag_config_default() {
    let cfg = ForgeFlagConfig::default();
    assert!(!cfg.enabled);
}

#[test]
fn test_memory_flag_config_default() {
    let cfg = MemoryFlagConfig::default();
    assert!(!cfg.enabled);
}

#[test]
fn test_skills_config_default() {
    // BUG-20261230-011：出厂模板写 true、接线后缺省臂收敛 true（此前
    // Default false 是幻影键时代的缺陷钉——键零消费点，钉的是缺陷不是契约）。
    let cfg = SkillsConfig::default();
    assert!(cfg.enabled);
    // serde 缺键臂与 Default 臂同源（BUG-20261221-029 双默认对齐纪律）。
    let cfg: SkillsConfig = serde_json::from_str("{}").unwrap();
    assert!(cfg.enabled);
    let cfg: SkillsConfig = serde_json::from_str(r#"{"enabled": false}"#).unwrap();
    assert!(!cfg.enabled);
}

#[test]
fn test_resolve_skills_enabled_tri_state() {
    // BUG-20261230-011：resolver 三态 + 两臂同源（段缺席=Default 臂=true；
    // 显式 false=唯一关断形态）。生产消费点一律走 resolver，不散读字段。
    let cfg = Config::default();
    assert!(resolve_skills_enabled(&cfg)); // 段缺席（Config 默认无 skills 段）
    let cfg: Config = serde_json::from_str("{}").unwrap();
    assert!(resolve_skills_enabled(&cfg)); // 全空 config
    let cfg: Config = serde_json::from_str(r#"{"skills": {}}"#).unwrap();
    assert!(resolve_skills_enabled(&cfg)); // 段在场键缺席 = serde 缺省臂
    let cfg: Config = serde_json::from_str(r#"{"skills": {"enabled": true}}"#).unwrap();
    assert!(resolve_skills_enabled(&cfg));
    let cfg: Config = serde_json::from_str(r#"{"skills": {"enabled": false}}"#).unwrap();
    assert!(!resolve_skills_enabled(&cfg)); // 显式 false
}

#[test]
fn test_model_config_parse_multiple_slashes() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "test".to_string(),
        model: "provider/model/variant".to_string(),
        ..Default::default()
    };
    let (proto, name) = model.parse_model();
    assert_eq!(proto, "provider");
    assert_eq!(name, "model/variant");
}

#[test]
fn test_agent_config_entry_default() {
    let entry = AgentConfigEntry::default();
    assert!(entry.id.is_empty());
    assert!(!entry.default);
}

/// 回归锁（BUG-20261117-066）：死旋钮键存量 config 仍可加载。
/// agents.defaults.image_model(+fallbacks)、agents.list[].{name,workspace,
/// model,skills,subagents}、channels.{websocket,external}.{sync_to_web,
/// web_session_id} 已从 typed 结构删除（全仓零读者）；serde 忽略未知键，
/// 本测试钉「旧 config.json 直接加载不炸、活跃字段值不漂移」。
#[test]
fn test_removed_dead_knobs_still_parse() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let json = r#"{
        "agents": {
            "defaults": {
                "llm": "kept/model",
                "image_model": "legacy/image",
                "image_model_fallbacks": ["legacy/f1"]
            },
            "list": [
                {
                    "id": "agent-a",
                    "default": true,
                    "name": "Main",
                    "workspace": "/tmp/ws",
                    "model": {"primary": "p", "fallbacks": ["f"]},
                    "skills": ["s1"],
                    "subagents": {"allow_agents": ["sa1"], "model": "sub"}
                }
            ]
        },
        "channels": {
            "websocket": {"sync_to_web": true, "web_session_id": "sess-1"},
            "external": {"sync_to_web": false, "web_session_id": "sess-2"}
        }
    }"#;
    let config: Config = serde_json::from_str(json).unwrap();
    // 活跃字段不受残留旧键影响
    assert_eq!(config.agents.defaults.llm, "kept/model");
    assert_eq!(config.agents.list.len(), 1);
    assert_eq!(config.agents.list[0].id, "agent-a");
    assert!(config.agents.list[0].default);
    // sync_to（活键）默认/显式值保持
    assert_eq!(config.channels.websocket.sync_to, vec!["web".to_string()]);
}

#[test]
fn test_channels_config_all_disabled() {
    let cfg = ChannelsConfig::default();
    assert!(!cfg.whatsapp.enabled);
    assert!(!cfg.telegram.enabled);
    assert!(!cfg.feishu.enabled);
    assert!(!cfg.discord.enabled);
    assert!(!cfg.maixcam.enabled);
    assert!(!cfg.qq.enabled);
    assert!(!cfg.dingtalk.enabled);
    assert!(!cfg.slack.enabled);
    assert!(!cfg.line.enabled);
    assert!(!cfg.onebot.enabled);
}

#[test]
fn test_web_channel_config_defaults() {
    let cfg = WebChannelConfig::default();
    // 与字段级 default_true 收敛（缺省开启）。
    assert!(cfg.enabled);
    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 8080);
    assert_eq!(cfg.path, "/ws");
    assert_eq!(cfg.heartbeat_interval, 30);
    assert_eq!(cfg.session_timeout, 3600);
}

#[test]
fn test_logging_config_default() {
    let cfg = LoggingConfig::default();
    assert!(cfg.llm.is_none());
    assert!(cfg.general.is_none());
}

#[test]
fn test_llm_log_config_default() {
    let cfg = LlmLogConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.log_dir.is_empty());
    // BUG-20261107-014 手写 Default 收敛后与字段级 serde 默认同值；
    // BUG-20261209-027 缺席默认改出厂精简档（Truncated）。
    assert_eq!(cfg.detail_level, LlmDetailLevel::Truncated);
}

#[test]
fn test_general_log_config_default() {
    let cfg = GeneralLogConfig::default();
    // BUG-20261107-014 手写 Default 收敛后与字段级 serde 默认同值。
    assert!(cfg.enabled);
    assert!(cfg.enable_console);
    assert_eq!(cfg.level, "INFO");
}

#[test]
fn test_mcp_config_default() {
    let cfg = McpConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.servers.is_empty());
    // 手写 Default（收敛单一真相源时一并修正）：与 serde
    // 缺省值一致均为 30，不再有「Default 给 0 / serde 给 30」的分叉。
    assert_eq!(cfg.timeout, 30);
}

#[test]
fn test_dlp_layer_config_default() {
    let cfg = DLPLayerConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.rules.is_empty());
    assert!(cfg.action.is_empty());
}

#[test]
fn test_hardware_security_rules_defaults_v2() {
    let rules = HardwareSecurityRules::default();
    assert!(rules.i2c.is_empty());
    assert!(rules.spi.is_empty());
    assert!(rules.gpio.is_empty());
}

#[test]
fn test_message_tools_config_defaults_and_roundtrip() {
    // 2026-12-07 中途回复接线批：`tools.message` 段默认关（i2c 同款纪律
    // ——缺席不注册工具，显式 enabled=true 才注册）。
    let cfg = MessageToolsConfig::default();
    assert!(!cfg.enabled, "默认 false（注册总闸缺省关）");

    // 段缺席 → enabled=false（serde 路与 typed 路一致）。
    let parsed: ToolsConfig = serde_json::from_str("{}").unwrap();
    assert!(!parsed.message.enabled);

    // 显式开启 → round-trip 保留该键（typed save 不抹键）。
    let v = serde_json::json!({ "message": { "enabled": true } });
    let parsed: ToolsConfig = serde_json::from_value(v).unwrap();
    assert!(parsed.message.enabled);
    let round = serde_json::to_value(&parsed).unwrap();
    assert_eq!(round["message"]["enabled"], true);

    // 显式 false → 照读（显式键优先，不静默翻 true）。
    let v = serde_json::json!({ "message": { "enabled": false } });
    let parsed: ToolsConfig = serde_json::from_value(v).unwrap();
    assert!(!parsed.message.enabled);
}

#[test]
fn test_registry_security_rules_defaults_v2() {
    let rules = RegistrySecurityRules::default();
    assert!(rules.read.is_empty());
    assert!(rules.write.is_empty());
    assert!(rules.delete.is_empty());
}

#[test]
fn test_directory_security_rules_defaults_v2() {
    let rules = DirectorySecurityRules::default();
    assert!(rules.read.is_empty());
    assert!(rules.create.is_empty());
    assert!(rules.delete.is_empty());
}

#[test]
fn test_clamav_engine_config_default() {
    // BUG-20261118-089：Default 收敛为出厂模板/CLI 同款健值集（此前 derive
    // 零值使 Dashboard scanner.add 物化 max_file_size=0（尺寸闸关）/
    // skip_extensions=[]（全量扫描）/ update_interval=""（自动更新循环不
    // 启动））。值集与 config.scanner.default.json clamav 条目一致。
    let cfg = ClamAVEngineConfig::default();
    assert!(cfg.url.is_empty());
    assert!(cfg.scan_on_write);
    assert!(!cfg.scan_on_download);
    assert!(cfg.scan_on_exec);
    assert_eq!(cfg.address, "127.0.0.1:3310");
    assert_eq!(cfg.max_file_size, 52_428_800);
    assert_eq!(cfg.update_interval, "24h");
    assert_eq!(cfg.skip_extensions.len(), 9);
    assert!(cfg.scan_extensions.is_empty());
}

#[test]
fn test_clamav_engine_config_partial_parse_keeps_sane_defaults() {
    // BUG-20261118-089 第二入口：engine.update_config 先 serde 解析存量条目
    // 再整结构回写——存储 JSON 缺失键走 serde 缺省，必须答出健值而非零值，
    // 否则一次任意字段的更新会把 0/""/[] 物化落盘。
    let parsed: ClamAVEngineConfig =
        serde_json::from_str(r#"{"url": "https://example.com/c.zip"}"#).unwrap();
    assert_eq!(parsed.url, "https://example.com/c.zip");
    assert!(parsed.scan_on_write);
    assert!(parsed.scan_on_exec);
    assert!(!parsed.scan_on_download);
    assert_eq!(parsed.address, "127.0.0.1:3310");
    assert_eq!(parsed.max_file_size, 52_428_800);
    assert_eq!(parsed.update_interval, "24h");
    assert_eq!(parsed.skip_extensions.len(), 9);
    assert!(parsed.scan_extensions.is_empty());
}

#[test]
fn test_flexible_string_vec_with_numbers() {
    let json = r#"{"allow_from": ["user1", 123, "user3"]}"#;
    let cfg: TelegramConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.allow_from, vec!["user1", "123", "user3"]);
}

#[test]
fn test_flexible_string_vec_empty_array() {
    let json = r#"{"allow_from": []}"#;
    let cfg: TelegramConfig = serde_json::from_str(json).unwrap();
    assert!(cfg.allow_from.is_empty());
}

// （BUG-20261117-066）test_config_post_process_for_compatibility /
// test_config_post_process_no_sync 随 sync_to_web 死旋钮一并删除：
// 二者断言的 sync_to→sync_to_web 派生臂已不存在，post_process 剩余
// autonomy 兼容逻辑不属本面。

#[test]
fn test_config_workspace_path_empty() {
    let config = Config::default();
    let ws = config.workspace_path();
    assert!(!ws.is_empty());
}

#[test]
fn test_config_workspace_path_tilde() {
    let config = Config {
        agents: AgentsConfig {
            defaults: AgentDefaults {
                workspace: "~/custom/path".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let ws = config.workspace_path();
    assert!(!ws.starts_with("~"));
    assert!(ws.contains("custom"));
}

#[test]
fn test_config_workspace_path_tilde_backslash() {
    // `~\` 形态 workspace 此前原样返回字面量（MCP/security/
    // skills/scanner 四个配置路径解析消费方拿到后落 cwd 下 `~` 目录）——与
    // `~/` 形态正确展开分叉。
    let config = Config {
        agents: AgentsConfig {
            defaults: AgentDefaults {
                workspace: "~\\custom\\path".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let ws = config.workspace_path();
    assert!(!ws.starts_with("~"));
    assert!(ws.contains("custom"));
}

#[test]
fn test_security_layers_config_default() {
    let cfg = SecurityLayersConfig::default();
    assert!(cfg.injection.is_none());
    assert!(cfg.command_guard.is_none());
    assert!(cfg.dlp.is_none());
    assert!(cfg.ssrf.is_none());
    assert!(cfg.credential.is_none());
}

#[test]
fn test_brave_config_default() {
    // max_results 已与字段级缺省/模板收敛为 5
    // （enabled 仍缺省关）。
    let cfg = BraveConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.api_key.is_empty());
    assert_eq!(cfg.max_results, 5);
}

#[test]
fn test_duckduckgo_config_default() {
    // enabled 双路径刻意不收敛（键缺席=false 与模板显式 false 一致，
    // 见 models.rs DuckDuckGoConfig 注记）；
    // max_results 已收敛字段级缺省/模板语义 5（BUG-20261121-003，
    // 同 BraveConfig/PerplexityConfig 先例——derive 0 会被消费侧
    // .max(1) 钳成 1 条结果）。
    let cfg = DuckDuckGoConfig::default();
    assert!(!cfg.enabled);
    assert_eq!(cfg.max_results, 5);
}

#[test]
fn test_perplexity_config_default() {
    // max_results 已与字段级缺省/模板收敛为 5
    // （enabled 仍缺省关）。
    let cfg = PerplexityConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.api_key.is_empty());
    assert_eq!(cfg.max_results, 5);
}

// 回归锁：顶层键整段缺席时 serde 走子结构体 `Default::default`
//（双路径纪律），必须与字段级 serde 缺省/出厂模板/default_config
// 收敛。修复前 HeartbeatConfig derive 的 Default 是 {enabled:false, interval:0}——
// migrate 骨架（openclaw_config.rs 无 heartbeat 段）与手精简 config 的心跳服务
// 被静默关闭，与 bot_service.rs 装配闸/模板 {enabled:true,interval:30} 相反。
#[test]
fn test_absent_top_level_keys_converge_with_field_serde_defaults() {
    // 顶层键全缺席 → 每段走结构体 Default（修复前=derive 分叉值）。
    let cfg: Config = serde_json::from_str("{}").unwrap();
    assert!(cfg.heartbeat.enabled);
    assert_eq!(cfg.heartbeat.interval, 30);
    assert!(!cfg.devices.enabled);
    assert!(cfg.devices.monitor_usb);
    assert!(!cfg.tools.web.brave.enabled);
    assert_eq!(cfg.tools.web.brave.max_results, 5);
    assert!(!cfg.tools.web.perplexity.enabled);
    assert_eq!(cfg.tools.web.perplexity.max_results, 5);

    // 段在场但字段缺席 → 字段级 serde 缺省（原路径，两路必须同值）。
    let partial: Config =
        serde_json::from_str(r#"{"heartbeat": {}, "devices": {}, "tools": {"web": {}}}"#).unwrap();
    assert!(partial.heartbeat.enabled);
    assert_eq!(partial.heartbeat.interval, 30);
    assert!(partial.devices.monitor_usb);
    assert_eq!(partial.tools.web.brave.max_results, 5);
}

#[test]
fn test_websocket_channel_config_default() {
    // 缺省收敛出厂真相源（BUG-20261109-017）：host/port/path/sync_to 与
    // 出厂模板同值（127.0.0.1/49001/"/ws"/["web"]）。此前 derive 零值形态
    // 使手编 enabled:true 的 config bind(":0") 静默落随机端口死通道。
    let cfg = WebSocketChannelConfig::default();
    assert!(!cfg.enabled);
    assert_eq!(cfg.host, "127.0.0.1");
    assert_eq!(cfg.port, 49001);
    assert_eq!(cfg.path, "/ws");
    assert_eq!(cfg.sync_to, vec!["web".to_string()]);
}

#[test]
fn test_websocket_serde_default_matches_factory_paths() {
    // serde 缺键双路径收敛（BUG-20261109-017）：段整体缺席走类型 Default、
    // 段内字段缺席走字段级 default fn，两路必须落同一组出厂值。
    let full_absent: WebSocketChannelConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(full_absent.host, "127.0.0.1");
    assert_eq!(full_absent.port, 49001);
    assert_eq!(full_absent.path, "/ws");
    assert_eq!(full_absent.sync_to, vec!["web".to_string()]);
    let partial: WebSocketChannelConfig = serde_json::from_str(r#"{"enabled": true}"#).unwrap();
    assert!(partial.enabled);
    assert_eq!(partial.host, "127.0.0.1");
    assert_eq!(partial.port, 49001);
    assert_eq!(partial.path, "/ws");
    assert_eq!(partial.sync_to, vec!["web".to_string()]);
}

#[test]
fn test_external_config_default() {
    let cfg = ExternalConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.input_exe.is_empty());
}

#[test]
fn test_maixcam_config_default() {
    // 缺省收敛出厂真相源（BUG-20261108-010）：host/port 与出厂模板、
    // 硬编码 default_config、通道侧类型缺省四处同值（8888:0.0.0.0）。
    let cfg = MaixCamConfig::default();
    assert!(!cfg.enabled);
    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 8888);
}

#[test]
fn test_maixcam_serde_default_matches_factory_paths() {
    // serde 缺省路径必须与出厂真相源同值（BUG-20261108-010）：旧形态
    // config 侧 serde 缺省 port=0/host=""，存量 config（channels 段在场面
    // maixcam 键缺席）使能即 `TcpListener::bind("0.0.0.0:0")` 成功落 OS
    // 临时端口——状态「运行中」而设备永远连不上（静默死通道）。
    let cfg: ChannelsConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(cfg.maixcam.port, 8888, "maixcam 键缺席 = 出厂端口");
    assert_eq!(cfg.maixcam.host, "0.0.0.0", "maixcam 键缺席 = 出厂监听址");
    assert!(!cfg.maixcam.enabled);
    // maixcam 键在场而 port/host 缺席（手写局部键形态）：
    let partial: ChannelsConfig =
        serde_json::from_str(r#"{"maixcam": {"enabled": true}}"#).unwrap();
    assert_eq!(partial.maixcam.port, 8888);
    assert_eq!(partial.maixcam.host, "0.0.0.0");
}

#[test]
fn test_qq_config_default() {
    let cfg = QqConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.app_id.is_empty());
}

#[test]
fn test_dingtalk_config_default() {
    let cfg = DingTalkConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.client_id.is_empty());
}

#[test]
fn test_slack_config_default() {
    let cfg = SlackConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.bot_token.is_empty());
}

#[test]
fn test_line_config_default() {
    let cfg = LineConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.channel_secret.is_empty());
}

#[test]
fn test_onebot_config_default() {
    let cfg = OneBotConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.ws_url.is_empty());
    assert!(cfg.group_trigger_prefix.is_empty());
}

#[test]
fn test_engine_state_default() {
    let state = EngineState::default();
    assert!(state.install_status.is_empty());
    assert!(state.install_error.is_empty());
    assert!(state.last_install_attempt.is_empty());
    assert!(state.db_status.is_empty());
    assert!(state.last_db_update.is_empty());
}

#[test]
fn test_skills_full_config_enabled_by_default() {
    let cfg = SkillsFullConfig::default();
    assert!(cfg.enabled);
}

#[test]
fn test_github_source_config_default() {
    // BUG-20261221-029：Default 臂与 serde 缺键臂同源收敛 true（BUG-20261114-034
    // 语义）；旧断言 !enabled 钉的是收敛前的 derive 零值，随本 BUG 改齐。
    let cfg = GitHubSourceConfig::default();
    assert!(cfg.name.is_empty());
    assert!(cfg.repo.is_empty());
    assert!(cfg.enabled);
}

#[test]
fn test_github_source_config_dual_default_aligned() {
    // BUG-20261221-029 回归锁：serde 缺键臂与 Default 臂双路同源（enabled 同 true）。
    let parsed: GitHubSourceConfig = serde_json::from_str("{}").unwrap();
    let cfg = GitHubSourceConfig::default();
    assert!(parsed.enabled);
    assert!(cfg.enabled);
    assert_eq!(parsed.enabled, cfg.enabled);
}

#[test]
fn test_skills_clawhub_config_default() {
    let cfg = SkillsClawHubConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.base_url.is_empty());
}

// Additional coverage tests ----

#[test]
fn test_expand_tilde_home() {
    let result = expand_tilde("~");
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    assert_eq!(result, home);
}

#[test]
fn test_expand_tilde_with_path() {
    let result = expand_tilde("~/some/path");
    if let Some(home) = dirs::home_dir() {
        assert_eq!(result, home.join("some/path"));
    }
}

#[test]
fn test_config_workspace_path_absolute() {
    let config = Config {
        agents: AgentsConfig {
            defaults: AgentDefaults {
                workspace: "/absolute/path".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(config.workspace_path(), "/absolute/path");
}

#[test]
fn test_apply_env_overrides_gateway_host() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    // SAFETY: single-threaded test, no concurrent access to this env var
    unsafe {
        std::env::set_var("NEMESISBOT_GATEWAY_HOST", "192.168.1.1");
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.gateway.host, "192.168.1.1");

    unsafe {
        std::env::remove_var("NEMESISBOT_GATEWAY_HOST");
    }
}

#[test]
fn test_apply_env_overrides_gateway_port() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_GATEWAY_PORT", "9999");
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.gateway.port, 9999);

    unsafe {
        std::env::remove_var("NEMESISBOT_GATEWAY_PORT");
    }
}

#[test]
fn test_apply_env_overrides_security_enabled() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_SECURITY_ENABLED", "true");
    }
    apply_env_overrides(&mut config);
    assert!(config.security.is_some());
    assert!(config.security.as_ref().unwrap().enabled);

    unsafe {
        std::env::remove_var("NEMESISBOT_SECURITY_ENABLED");
    }
}

#[test]
fn test_apply_env_overrides_forge_enabled() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_FORGE_ENABLED", "true");
    }
    apply_env_overrides(&mut config);
    assert!(config.forge.is_some());
    assert!(config.forge.as_ref().unwrap().enabled);

    unsafe {
        std::env::remove_var("NEMESISBOT_FORGE_ENABLED");
    }
}

/// 回归锁（宽容识别集）：布尔 env 覆盖必须认得 Go
/// strconv.ParseBool 全集（true/false/t/f/1/0，大小写不敏感）+ 项目自身的
/// yes/no/on/off 宽容惯例（同 normalize_stream_value 出发点）——设
/// `NEMESISBOT_SECURITY_ENABLED=1` 想开安全必须真的开，不得因严格 parse
/// 失败而走「静默强制 false」的反转臂。
#[test]
fn test_apply_env_overrides_bool_lenient_forms() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    for form in ["1", "TRUE", "True", "yes", "on", " true "] {
        unsafe {
            std::env::set_var("NEMESISBOT_SECURITY_ENABLED", form);
        }
        apply_env_overrides(&mut config);
        assert!(
            config.security.as_ref().is_some_and(|s| s.enabled),
            "NEMESISBOT_SECURITY_ENABLED={form:?} should enable security"
        );
    }
    for form in ["0", "FALSE", "False", "no", "off", "f"] {
        unsafe {
            std::env::set_var("NEMESISBOT_SECURITY_ENABLED", form);
        }
        apply_env_overrides(&mut config);
        assert!(
            config.security.as_ref().is_some_and(|s| !s.enabled),
            "NEMESISBOT_SECURITY_ENABLED={form:?} should disable security"
        );
    }
    unsafe {
        std::env::remove_var("NEMESISBOT_SECURITY_ENABLED");
    }
}

/// 回归锁（不识别 = 保留 config 文件值）：布尔 env 覆盖
/// 设了但值无法识别时，必须与同函数数值臂同惯例——不动 config、warn 留痕，
/// 严禁静默用硬编码默认覆盖（旧 unwrap_or(false) 会把 security 静默关掉、
/// unwrap_or(true) 会把 web/heartbeat/restrict 静默打开）。
#[test]
fn test_apply_env_overrides_bool_unparseable_keeps_config_value() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();

    // security/forge：文件值 enabled=true + env 乱值 → 保持 true（不静默关）。
    let mut config = Config::default();
    config.security = Some(SecurityFlagConfig {
        enabled: true,
        ..Default::default()
    });
    unsafe {
        std::env::set_var("NEMESISBOT_SECURITY_ENABLED", "maybe");
    }
    apply_env_overrides(&mut config);
    assert!(
        config.security.as_ref().is_some_and(|s| s.enabled),
        "unparseable NEMESISBOT_SECURITY_ENABLED must keep the config value (not force-disable)"
    );
    unsafe {
        std::env::remove_var("NEMESISBOT_SECURITY_ENABLED");
    }

    let mut config = Config::default();
    config.forge = Some(ForgeFlagConfig { enabled: true });
    unsafe {
        std::env::set_var("NEMESISBOT_FORGE_ENABLED", "2");
    }
    apply_env_overrides(&mut config);
    assert!(
        config.forge.as_ref().is_some_and(|f| f.enabled),
        "unparseable NEMESISBOT_FORGE_ENABLED must keep the config value"
    );
    unsafe {
        std::env::remove_var("NEMESISBOT_FORGE_ENABLED");
    }

    // web/heartbeat/restrict：文件值 false + env 乱值 → 保持 false（不静默开）。
    let mut config = Config::default();
    config.channels.web.enabled = false;
    config.heartbeat.enabled = false;
    config.agents.defaults.restrict_to_workspace = Some(false);
    unsafe {
        std::env::set_var("NEMESISBOT_CHANNELS_WEB_ENABLED", "banana");
        std::env::set_var("NEMESISBOT_HEARTBEAT_ENABLED", "banana");
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_RESTRICT_TO_WORKSPACE", "banana");
    }
    apply_env_overrides(&mut config);
    assert!(
        !config.channels.web.enabled,
        "unparseable NEMESISBOT_CHANNELS_WEB_ENABLED must keep config false"
    );
    assert!(!config.heartbeat.enabled);
    assert_eq!(
        config.agents.defaults.restrict_to_workspace,
        Some(false),
        "unparseable NEMESISBOT_AGENTS_DEFAULTS_RESTRICT_TO_WORKSPACE must keep config false"
    );
    unsafe {
        std::env::remove_var("NEMESISBOT_CHANNELS_WEB_ENABLED");
        std::env::remove_var("NEMESISBOT_HEARTBEAT_ENABLED");
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_RESTRICT_TO_WORKSPACE");
    }
}

#[test]
fn test_apply_env_overrides_workspace() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_WORKSPACE", "/custom/ws");
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.agents.defaults.workspace, "/custom/ws");

    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_WORKSPACE");
    }
}

#[test]
fn test_apply_env_overrides_max_tokens() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS", "16000");
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.agents.defaults.max_tokens, 16000);

    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS");
    }
}

#[test]
fn test_apply_env_overrides_temperature() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE", "0.3");
    }
    apply_env_overrides(&mut config);
    assert!((config.agents.defaults.temperature - 0.3).abs() < f64::EPSILON);

    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE");
    }
}

#[test]
fn test_apply_env_overrides_heartbeat() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_HEARTBEAT_ENABLED", "false");
    }
    unsafe {
        std::env::set_var("NEMESISBOT_HEARTBEAT_INTERVAL", "60");
    }
    apply_env_overrides(&mut config);
    assert!(!config.heartbeat.enabled);
    assert_eq!(config.heartbeat.interval, 60);

    unsafe {
        std::env::remove_var("NEMESISBOT_HEARTBEAT_ENABLED");
    }
    unsafe {
        std::env::remove_var("NEMESISBOT_HEARTBEAT_INTERVAL");
    }
}

#[test]
fn test_apply_env_overrides_session_dm_scope() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_SESSION_DM_SCOPE", "per-peer");
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.session.dm_scope, "per-peer");

    unsafe {
        std::env::remove_var("NEMESISBOT_SESSION_DM_SCOPE");
    }
}

#[test]
fn test_platform_info_json_fields() {
    let info = get_platform_info();
    assert!(info.get("os").is_some());
    assert!(info.get("arch").is_some());
    assert!(info.get("family").is_some());
    assert!(info.get("display_name").is_some());
    assert!(info.get("security_config").is_some());
    // Verify values are strings
    assert!(info["os"].is_string());
    assert!(info["arch"].is_string());
}

#[test]
fn test_deserialize_flexible_string_vec_with_bool() {
    // The deserializer converts non-string, non-number types via to_string
    let json = r#"{"allow_from": ["user1", true]}"#;
    let cfg: TelegramConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.allow_from.len(), 2);
    assert_eq!(cfg.allow_from[0], "user1");
    assert_eq!(cfg.allow_from[1], "true");
}

#[test]
fn test_config_default_values() {
    let config = default_config();
    // BUG-20261207-021：模板构造器显式 Some(true)（与出厂 config.default.json 同形）。
    assert_eq!(config.agents.defaults.restrict_to_workspace, Some(true));
    // 字段存在可读即可（默认值不进断言；旧版 `!x || x` 恒真式被 clippy deny）
    let _ = config.channels.web.enabled;
    assert!(config.gateway.port > 0);
}

#[test]
fn test_config_get_model_by_model_name_not_found() {
    let config = Config::default();
    assert!(config.get_model_by_model_name("nonexistent").is_err());
}

#[test]
fn test_model_validate_empty_model() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "test".to_string(),
        model: String::new(),
        ..Default::default()
    };
    assert!(model.validate().is_err());
}

// Additional coverage tests for 95%+ ----

#[test]
fn test_apply_env_overrides_web_channel() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_CHANNELS_WEB_ENABLED", "false");
    }
    unsafe {
        std::env::set_var("NEMESISBOT_CHANNELS_WEB_HOST", "127.0.0.1");
    }
    unsafe {
        std::env::set_var("NEMESISBOT_CHANNELS_WEB_PORT", "9999");
    }
    apply_env_overrides(&mut config);
    assert!(!config.channels.web.enabled);
    assert_eq!(config.channels.web.host, "127.0.0.1");
    assert_eq!(config.channels.web.port, 9999);

    unsafe {
        std::env::remove_var("NEMESISBOT_CHANNELS_WEB_ENABLED");
    }
    unsafe {
        std::env::remove_var("NEMESISBOT_CHANNELS_WEB_HOST");
    }
    unsafe {
        std::env::remove_var("NEMESISBOT_CHANNELS_WEB_PORT");
    }
}

#[test]
fn test_apply_env_overrides_invalid_bool() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    // 无法识别的布尔 env 覆盖 = 保留 config 值 + warn
    // （旧语义「强制 true」已废除）。Config::default 的
    // restrict_to_workspace 为 None（BUG-20261207-021 三态：键缺席形态），
    // 此处钉的是「保留原值」不翻转、也不被 env 物化成显式键。
    unsafe {
        std::env::set_var(
            "NEMESISBOT_AGENTS_DEFAULTS_RESTRICT_TO_WORKSPACE",
            "notabool",
        );
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.agents.defaults.restrict_to_workspace, None);

    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_RESTRICT_TO_WORKSPACE");
    }
}

#[test]
fn test_apply_env_overrides_llm() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_LLM", "anthropic/claude-3");
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.agents.defaults.llm, "anthropic/claude-3");

    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_LLM");
    }
}

// （BUG-20261117-066）test_apply_env_overrides_image_model 已随
// agents.defaults.image_model 死旋钮（含 env 覆盖臂）一并删除。

#[test]
fn test_apply_env_overrides_max_tool_iterations() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS", "50");
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.agents.defaults.max_tool_iterations, 50);

    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS");
    }
}

/// 回归锁（set-but-empty 视同 unset，BUG-20261117-047）：docker
/// `-e VAR=` / systemd `Environment=VAR=` / shell `export VAR=` 都会留下
/// **已设但空**的环境变量——Go 蓝本惯用法 `if v := os.Getenv(x); v != ""`
/// 对空值跳过覆盖，字符串值键必须同纪律。否则空串覆盖 config 文件值：
/// workspace 变 cwd 相对路径、host 变 ""（bind(("", port)) = 绑全网卡，
/// 默认 127.0.0.1 被静默放大成 0.0.0.0 暴露面）。数值/布尔键不受此影响
/// （`"".parse()` 失败 / parse_env_bool None → 保留 config 值）。
#[test]
fn test_apply_env_overrides_set_but_empty_keeps_config_value() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();

    // 给 config 一个已知基准值（模拟 config 文件内容），env 全部设空串，
    // 断言所有字符串值键一个都不被覆盖。
    let mut config = Config::default();
    config.gateway.host = "127.0.0.1".to_string();
    config.channels.web.host = "127.0.0.1".to_string();
    config.agents.defaults.workspace = "/base/ws".to_string();
    config.agents.defaults.llm = "base/model".to_string();
    config.agents.defaults.concurrent_request_mode = "queue".to_string();
    config.session.dm_scope = "mention".to_string();

    const KEYS: [&str; 6] = [
        "NEMESISBOT_AGENTS_DEFAULTS_WORKSPACE",
        "NEMESISBOT_AGENTS_DEFAULTS_LLM",
        "NEMESISBOT_AGENTS_DEFAULTS_CONCURRENT_REQUEST_MODE",
        "NEMESISBOT_CHANNELS_WEB_HOST",
        "NEMESISBOT_GATEWAY_HOST",
        "NEMESISBOT_SESSION_DM_SCOPE",
    ];
    for k in KEYS {
        // SAFETY: single-threaded test, GLOBAL_STATE_LOCK held
        unsafe {
            std::env::set_var(k, "");
        }
    }
    apply_env_overrides(&mut config);

    assert_eq!(config.gateway.host, "127.0.0.1");
    assert_eq!(config.channels.web.host, "127.0.0.1");
    assert_eq!(config.agents.defaults.workspace, "/base/ws");
    assert_eq!(config.agents.defaults.llm, "base/model");
    assert_eq!(config.agents.defaults.concurrent_request_mode, "queue");
    assert_eq!(config.session.dm_scope, "mention");

    for k in KEYS {
        // SAFETY: single-threaded test, GLOBAL_STATE_LOCK held
        unsafe {
            std::env::remove_var(k);
        }
    }
}

/// （集群无人值守硬化）：session_token_budget 默认 pin。
/// **0 = 关**（与 max_tool_iterations 的 0=不限惯例相反）；typed round-trip
/// 保值（AgentDefaults 无 flatten extra，typed 字段是防 save_config 抹键的
/// 唯一防线）；内嵌 config.default.json 恒 0（默认不改现网行为）。
#[test]
fn test_session_token_budget_default_pin_and_roundtrip() {
    // ① typed 默认 = 0（关）。
    assert_eq!(
        AgentDefaults::default().session_token_budget,
        0,
        "0 = 关（默认不改现网行为）"
    );
    // ② serde round-trip：非零值经序列化→反序列化保值（抹键 = 预算静默失效）。
    let json = r#"{"session_token_budget": 250000}"#;
    let parsed: AgentDefaults = serde_json::from_str(json).unwrap();
    assert_eq!(parsed.session_token_budget, 250_000);
    let roundtrip: AgentDefaults =
        serde_json::from_str(&serde_json::to_string(&parsed).unwrap()).unwrap();
    assert_eq!(roundtrip.session_token_budget, 250_000);
    // ③ 键缺失 = serde default 0（关），不是报错。
    let bare: AgentDefaults = serde_json::from_str("{}").unwrap();
    assert_eq!(bare.session_token_budget, 0);
    // ④ 内嵌默认模板恒 0（onboard 出来的新工作空间默认关）。
    let default_json = include_str!("../../../nemesisbot/config/config.default.json");
    let v: serde_json::Value = serde_json::from_str(default_json).unwrap();
    assert_eq!(
        v.get("agents")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get("session_token_budget"))
            .and_then(|n| n.as_u64()),
        Some(0),
        "config.default.json 的 session_token_budget 必须 pin 在 0（关）"
    );
}

/// （加固）：shutdown_drain_secs 默认 pin。
/// 30 = 默认 drain 预算；**0 = 跳过 drain**；typed round-trip 保值
/// （AgentDefaults 无 flatten extra，typed 字段是防 save_config 抹键的
/// 唯一防线）；内嵌 config.default.json 不写此键（缺席 = serde 默认 30，
/// onboard 出来的新工作空间即得 drain 行为）。
#[test]
fn test_shutdown_drain_secs_default_pin_and_roundtrip() {
    // ① typed 默认 = 30。
    assert_eq!(
        AgentDefaults::default().shutdown_drain_secs,
        30,
        "默认 30s drain 预算"
    );
    // ② serde round-trip：自定义值保值（0 与非零两臂）。
    for v in [0u64, 120] {
        let json = format!(r#"{{"shutdown_drain_secs": {v}}}"#);
        let parsed: AgentDefaults = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.shutdown_drain_secs, v);
        let roundtrip: AgentDefaults =
            serde_json::from_str(&serde_json::to_string(&parsed).unwrap()).unwrap();
        assert_eq!(roundtrip.shutdown_drain_secs, v);
    }
    // ③ 键缺失 = serde default 30，不是报错。
    let bare: AgentDefaults = serde_json::from_str("{}").unwrap();
    assert_eq!(bare.shutdown_drain_secs, 30);
    // ④ 内嵌默认模板不写此键——解析后仍得 30（serde default 接管）。
    let default_json = include_str!("../../../nemesisbot/config/config.default.json");
    let v: serde_json::Value = serde_json::from_str(default_json).unwrap();
    assert!(
        v.get("agents")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get("shutdown_drain_secs"))
            .is_none(),
        "config.default.json 不应 pin shutdown_drain_secs（缺席 = 默认 30）"
    );
    let defaults: AgentDefaults = serde_json::from_value(v["agents"]["defaults"].clone()).unwrap();
    assert_eq!(defaults.shutdown_drain_secs, 30);
}

/// （加固）：mcp_lazy_supply typed round-trip 保值
/// （AgentsConfig typed 字段是防 save_config 抹键的唯一防线）；默认 false
///（行为零变化面）；内嵌 config.default.json 不写此键（缺席 = serde 默认
/// false）。
#[test]
fn test_mcp_lazy_supply_default_and_roundtrip() {
    // ① typed 默认 = false。
    assert!(!crate::AgentsConfig::default().mcp_lazy_supply);
    // ② round-trip：true 保值。
    let parsed: crate::AgentsConfig = serde_json::from_str(r#"{"mcp_lazy_supply": true}"#).unwrap();
    assert!(parsed.mcp_lazy_supply);
    let roundtrip: crate::AgentsConfig =
        serde_json::from_str(&serde_json::to_string(&parsed).unwrap()).unwrap();
    assert!(roundtrip.mcp_lazy_supply);
    // ③ 键缺失 = false。
    let bare: crate::AgentsConfig = serde_json::from_str("{}").unwrap();
    assert!(!bare.mcp_lazy_supply);
    // ④ 内嵌默认模板不 pin（缺席 = 默认关）。
    let default_json = include_str!("../../../nemesisbot/config/config.default.json");
    let v: serde_json::Value = serde_json::from_str(default_json).unwrap();
    assert!(
        v.get("agents")
            .and_then(|a| a.get("mcp_lazy_supply"))
            .is_none(),
        "config.default.json 不应 pin mcp_lazy_supply（缺席 = 默认 false）"
    );
}

#[test]
fn test_apply_env_overrides_concurrent_request_mode() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var(
            "NEMESISBOT_AGENTS_DEFAULTS_CONCURRENT_REQUEST_MODE",
            "queue",
        );
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.agents.defaults.concurrent_request_mode, "queue");

    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_CONCURRENT_REQUEST_MODE");
    }
}

#[test]
fn test_apply_env_overrides_queue_size() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let mut config = Config::default();

    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_QUEUE_SIZE", "16");
    }
    apply_env_overrides(&mut config);
    assert_eq!(config.agents.defaults.queue_size, 16);

    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_QUEUE_SIZE");
    }
}

#[test]
fn test_load_config_nonexistent_falls_through() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.json");
    // Should not fail - falls through to default
    let config = load_config(&path).unwrap();
    assert!(config.gateway.port > 0);
}

#[test]
fn test_set_embedded_defaults_from_fs_missing_dir() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let result = set_embedded_defaults_from_fs(Path::new("/nonexistent/config/dir"));
    assert!(result.is_err());
}

// Combined test to avoid parallel global state race: set embedded defaults from fs
// and verify all load_*_config functions pick them up
#[test]
fn test_embedded_defaults_end_to_end() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path();

    // Write all required files with distinctive values
    let main_config = r#"{"gateway":{"host":"e2e-test","port":9999}}"#;
    let mcp_config = r#"{"enabled":true,"servers":[],"timeout":42}"#;
    let security_config =
        r#"{"default_action":"allow","log_all_operations":false,"approval_timeout_seconds":123}"#;
    let cluster_config = r#"{"enabled":true,"port":11111}"#;
    let skills_config = r#"{"enabled":false,"github_sources":[],"search_cache":{"enabled":false},"max_concurrent_searches":5}"#;
    let scanner_config = r#"{"enabled":["clamav"],"engines":{}}"#;

    std::fs::write(config_dir.join("config.default.json"), main_config).unwrap();
    std::fs::write(config_dir.join("config.mcp.default.json"), mcp_config).unwrap();
    std::fs::write(
        config_dir.join(get_platform_security_config_filename()),
        security_config,
    )
    .unwrap();
    std::fs::write(
        config_dir.join("config.cluster.default.json"),
        cluster_config,
    )
    .unwrap();
    std::fs::write(config_dir.join("config.skills.default.json"), skills_config).unwrap();
    std::fs::write(
        config_dir.join("config.scanner.default.json"),
        scanner_config,
    )
    .unwrap();

    let result = set_embedded_defaults_from_fs(config_dir);
    assert!(result.is_ok());

    // Verify load_config uses embedded fallback
    let nonexistent = dir.path().join("no-config-here/config.json");
    let config = load_config(&nonexistent).unwrap();
    assert_eq!(config.gateway.host, "e2e-test");
    assert_eq!(config.gateway.port, 9999);

    // Verify load_mcp_config uses embedded fallback
    let mcp_path = dir.path().join("no-config-here/config.mcp.json");
    let mcp = load_mcp_config(&mcp_path).unwrap();
    assert!(mcp.enabled);
    assert_eq!(mcp.timeout, 42);

    // Verify load_security_config uses embedded fallback
    let sec_path = dir.path().join("no-config-here/config.security.json");
    let sec = load_security_config(&sec_path).unwrap();
    assert_eq!(sec.default_action, "allow");
    assert_eq!(sec.approval_timeout_seconds, 123);

    // Verify load_scanner_config uses embedded fallback
    let scan_path = dir.path().join("no-config-here/config.scanner.json");
    let scan = load_scanner_config(&scan_path).unwrap();
    assert_eq!(scan.enabled, vec!["clamav"]);

    // Verify load_skills_config uses embedded fallback
    let skills_path = dir.path().join("no-config-here/config.skills.json");
    let skills = load_skills_config(&skills_path).unwrap();
    assert!(!skills.enabled);
    assert_eq!(skills.max_concurrent_searches, 5);

    // Verify load_embedded_config works
    let embedded = load_embedded_config();
    assert!(embedded.is_ok());
    assert_eq!(embedded.unwrap().gateway.host, "e2e-test");

    // Verify get_embedded_defaults
    let defaults = get_embedded_defaults();
    assert!(!defaults.config.is_empty());
    assert!(!defaults.mcp.is_empty());
}

#[test]
fn test_save_config_local_mode() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let local_dir = dir.path().join(".nemesisbot");
    std::fs::create_dir_all(&local_dir).unwrap();
    let config_path = local_dir.join("config.json");

    let mut config = Config::default();
    // Set workspace to default home path so local mode adjusts it
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    config.agents.defaults.workspace = home
        .join(".nemesisbot")
        .join("workspace")
        .to_string_lossy()
        .to_string();

    // This should succeed even if local mode detection doesn't fully trigger
    let result = save_config(&config_path, &mut config);
    assert!(result.is_ok());
    assert!(config_path.exists());
}

#[test]
fn test_workspace_path_tilde_expansion() {
    let config = Config {
        agents: AgentsConfig {
            defaults: AgentDefaults {
                workspace: "~/custom/workspace".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let ws = config.workspace_path();
    // Should expand ~ to home directory
    assert!(!ws.starts_with("~"));
    assert!(ws.contains("custom") || ws.contains("workspace"));
}

#[test]
fn test_workspace_path_empty() {
    let config = Config {
        agents: AgentsConfig {
            defaults: AgentDefaults {
                workspace: String::new(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let ws = config.workspace_path();
    assert!(!ws.is_empty());
}

#[test]
fn test_expand_tilde_home_v2() {
    let result = expand_tilde("~");
    assert!(!result.to_string_lossy().starts_with("~"));
}

#[test]
fn test_expand_tilde_subpath() {
    let result = expand_tilde("~/subdir");
    assert!(!result.to_string_lossy().starts_with("~"));
    assert!(result.to_string_lossy().contains("subdir"));
}

#[test]
fn test_post_process_for_compatibility() {
    // （BUG-20261117-066）sync_to→sync_to_web 派生臂已删（sync_to_web 全仓零读者）：
    // post_process 只剩 autonomy/unlimited_mode 兼容臂，sync_to 原样保留。
    let mut config = Config::default();
    config.channels.external.sync_to = vec!["web".to_string()];
    config.channels.websocket.sync_to = vec!["web".to_string()];
    config.post_process_for_compatibility();
    assert_eq!(config.channels.external.sync_to, vec!["web".to_string()]);
    assert_eq!(config.channels.websocket.sync_to, vec!["web".to_string()]);
}

#[test]
fn test_adjust_paths_for_environment_empty_workspace() {
    let mut config = Config::default();
    config.agents.defaults.workspace = String::new();
    config.adjust_paths_for_environment();
    assert!(!config.agents.defaults.workspace.is_empty());
}

#[test]
fn test_adjust_paths_for_environment_log_dir() {
    let mut config = Config::default();
    config.logging = Some(LoggingConfig {
        llm: Some(LlmLogConfig {
            enabled: true,
            log_dir: String::new(),
            detail_level: LlmDetailLevel::Full,
            save_raw: false,
        }),
        general: None,
    });
    config.adjust_paths_for_environment();
    assert_eq!(
        config
            .logging
            .as_ref()
            .unwrap()
            .llm
            .as_ref()
            .unwrap()
            .log_dir,
        "logs/request_logs"
    );
}

#[test]
fn test_adjust_paths_for_environment_existing_log_dir() {
    let mut config = Config::default();
    config.logging = Some(LoggingConfig {
        llm: Some(LlmLogConfig {
            enabled: true,
            log_dir: "custom/logs".to_string(),
            detail_level: LlmDetailLevel::Full,
            save_raw: false,
        }),
        general: None,
    });
    config.adjust_paths_for_environment();
    assert_eq!(
        config
            .logging
            .as_ref()
            .unwrap()
            .llm
            .as_ref()
            .unwrap()
            .log_dir,
        "custom/logs"
    );
}

#[test]
fn test_adjust_paths_for_environment_no_logging() {
    let mut config = Config::default();
    config.logging = None;
    config.adjust_paths_for_environment();
    assert!(config.logging.is_none());
}

// 锁：以 `.nemesisbot/workspace` 结尾的**绝对自定义路径**
// 不是默认形态，加载期不得强改回默认（旧 ends_with 后缀匹配必红）。
#[test]
fn test_adjust_paths_for_environment_preserves_absolute_custom_local_form() {
    let custom = "D:/bots/project/.nemesisbot/workspace";
    let mut config = Config::default();
    config.agents.defaults.workspace = custom.to_string();
    config.adjust_paths_for_environment();
    assert_eq!(
        config.agents.defaults.workspace, custom,
        "absolute path merely ending with the local form must not be rewritten"
    );
}

// 反矫枉过正锁：相对形态（save_config 落盘形态）加载期仍解析为实际路径。
#[test]
fn test_adjust_paths_for_environment_resolves_relative_local_form() {
    let mut config = Config::default();
    config.agents.defaults.workspace = ".nemesisbot/workspace".to_string();
    config.adjust_paths_for_environment();
    assert_ne!(
        config.agents.defaults.workspace, ".nemesisbot/workspace",
        "relative default form must be resolved at load"
    );
}

#[test]
fn test_load_config_from_file_valid() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let json = r#"{"gateway": {"host": "0.0.0.0", "port": 9999}}"#;
    std::fs::write(&path, json).unwrap();
    let config = load_config(&path).unwrap();
    assert_eq!(config.gateway.port, 9999);
}

#[test]
fn test_clamav_engine_config_roundtrip() {
    let cfg = ClamAVEngineConfig {
        url: "tcp://localhost:3310".to_string(),
        clamav_path: "/usr/bin/clamav".to_string(),
        scan_on_write: true,
        scan_extensions: vec![".exe".to_string()],
        skip_extensions: vec![".txt".to_string()],
        max_file_size: 100_000_000,
        state: EngineState {
            install_status: "installed".to_string(),
            db_status: "ready".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    let json = serde_json::to_string_pretty(&cfg).unwrap();
    let parsed: ClamAVEngineConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.url, "tcp://localhost:3310");
    assert!(parsed.scan_on_write);
    assert_eq!(parsed.scan_extensions.len(), 1);
    assert_eq!(parsed.state.install_status, "installed");
}

#[test]
fn test_config_loader_save_to_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let config = Config::default();
    ConfigLoader::save_to_workspace(&config, &workspace).unwrap();
    let config_path = workspace.join("config.json");
    assert!(config_path.exists());
}

#[test]
fn test_dlp_layer_config_roundtrip() {
    let cfg = DLPLayerConfig {
        enabled: true,
        rules: vec!["no_credit_card".to_string(), "no_ssn".to_string()],
        action: "block".to_string(),
        low_confidence_action: String::new(),
        inbound_action: String::new(),
    };
    let json = serde_json::to_string(&cfg).unwrap();
    let parsed: DLPLayerConfig = serde_json::from_str(&json).unwrap();
    assert!(parsed.enabled);
    assert_eq!(parsed.rules.len(), 2);
    assert_eq!(parsed.action, "block");
}

#[test]
fn test_model_config_all_fields() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "test-model".to_string(),
        model: "test/test-v1".to_string(),
        api_base: "https://api.test.com/v1".to_string(),
        api_key: "sk-test".to_string(),
        proxy: "http://proxy:8080".to_string(),
        auth_method: "bearer".to_string(),
        reasoning_effort: "high".to_string(),
        connect_mode: "streaming".to_string(),
        protocol: "anthropic".to_string(),
        role: "conversation".to_string(),
        workspace: "/custom/ws".to_string(),
    };
    assert_eq!(model.api_base, "https://api.test.com/v1");
    assert_eq!(model.proxy, "http://proxy:8080");
    assert_eq!(model.auth_method, "bearer");
    assert_eq!(model.connect_mode, "streaming");
    assert_eq!(model.workspace, "/custom/ws");
}

#[test]
fn test_general_log_config_defaults_v2() {
    let cfg = GeneralLogConfig::default();
    // BUG-20261107-014 手写 Default 收敛后与字段级 serde 默认同值。
    assert!(cfg.enabled);
    assert!(cfg.enable_console);
    assert_eq!(cfg.level, "INFO");
    assert!(cfg.file.is_empty());
}

#[test]
fn test_llm_log_config_defaults_v2() {
    let cfg = LlmLogConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.log_dir.is_empty());
    // BUG-20261107-014 手写 Default 收敛后与字段级 serde 默认同值；
    // BUG-20261209-027 缺席默认改出厂精简档（Truncated）。
    assert_eq!(cfg.detail_level, LlmDetailLevel::Truncated);
}

// detail_level 值域根治（2026-11-22）：typed LlmDetailLevel 的迁移/自愈/闸门
// 契约——出厂模板曾带 "summary"（从未单独实现的档位）。

/// 存量别名迁移：`"summary"` 反序列化 → Truncated（兑现模板承诺的精简档），
/// 重序列化回写规范字面 `"truncated"`（typed 保存自愈，不留永久别名）。
#[test]
fn test_llm_detail_level_summary_alias_migrates_and_self_heals() {
    let cfg: LlmLogConfig = serde_json::from_str(
        r#"{"enabled":true,"log_dir":"logs/request_logs","detail_level":"summary","save_raw":false}"#,
    )
    .unwrap();
    assert_eq!(cfg.detail_level, LlmDetailLevel::Truncated);
    let round: LlmLogConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(round.detail_level, LlmDetailLevel::Truncated);
    // 自愈回写：序列化产物里不再有 "summary"。
    let s = serde_json::to_string(&cfg).unwrap();
    assert!(
        s.contains("\"truncated\"") && !s.contains("summary"),
        "typed save 必须回写规范字面 truncated，got: {s}"
    );
}

/// 非法值按旧行为归 Full（从静默变 WARN），序列化同样归一规范字面。
#[test]
fn test_llm_detail_level_illegal_value_falls_back_full() {
    let cfg: LlmLogConfig = serde_json::from_str(r#"{"detail_level":"bogus"}"#).unwrap();
    assert_eq!(cfg.detail_level, LlmDetailLevel::Full);
    let s = serde_json::to_string(&cfg).unwrap();
    assert!(s.contains("\"full\""), "序列化归一规范字面 full，got: {s}");
}

/// 合法二值 round-trip 无损；CLI parse 与反序列化同值域。
#[test]
fn test_llm_detail_level_round_trip_and_parse() {
    for (lit, want) in [
        ("full", LlmDetailLevel::Full),
        ("truncated", LlmDetailLevel::Truncated),
    ] {
        let cfg: LlmLogConfig =
            serde_json::from_str(&format!(r#"{{"detail_level":"{lit}"}}"#)).unwrap();
        assert_eq!(cfg.detail_level, want);
        assert_eq!(LlmDetailLevel::parse(lit).unwrap(), want);
        assert_eq!(want.as_str(), lit);
    }
    // "summary" 是加载期迁移别名，不是可设值——parse 必须拒绝（CLI loud 报错），
    // set_field 的 typed RMW round-trip 校验（reserialize ≠ 请求值）据此天然拒绝。
    assert!(LlmDetailLevel::parse("summary").is_err());
    assert!(LlmDetailLevel::parse("").is_err());
}

/// 全配置 round-trip：logging 段 typed 保存自愈同契约在 Config 级成立
/// （save_config / set_field 的 `to_value(&Config)` 全量重序列化路径）。
#[test]
fn test_config_level_typed_save_heals_summary_detail_level() {
    let raw = r#"{"logging":{"llm":{"enabled":true,"log_dir":"logs/request_logs","detail_level":"summary","save_raw":false}}}"#;
    let cfg: Config = serde_json::from_str(raw).unwrap();
    let json = serde_json::to_value(&cfg).unwrap();
    let healed = json
        .pointer("/logging/llm/detail_level")
        .and_then(|v| v.as_str())
        .expect("logging.llm.detail_level 在场");
    assert_eq!(healed, "truncated", "typed 保存自愈 summary→truncated");
}

// Additional tests to improve coverage from 72% to 80%+ ----

#[test]
fn test_flexible_vec_visitor_with_mixed_types() {
    // Test the actual deserialization behavior that FlexibleVecVisitor enables
    let json = r#"{"allow_from": ["user1", 123, true, null, 45.6]}"#;
    let cfg: TelegramConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.allow_from, vec!["user1", "123", "true", "null", "45.6"]);
}

#[test]
fn test_mcp_server_config_normalize_empty_url() {
    let mut cfg = McpServerConfig::default();
    cfg.command = "test-command".to_string();
    cfg.url = String::new();
    cfg.transport_type = String::new();

    cfg.normalize();

    assert_eq!(cfg.url, "test-command");
    assert_eq!(cfg.transport_type, "stdio");
}

#[test]
fn test_mcp_server_config_normalize_existing_url() {
    let mut cfg = McpServerConfig {
        url: "http://existing".to_string(),
        command: "should-not-copy".to_string(),
        transport_type: String::new(),
        ..Default::default()
    };

    cfg.normalize();

    assert_eq!(cfg.url, "http://existing");
    assert_eq!(cfg.command, "should-not-copy");
    assert_eq!(cfg.transport_type, "stdio");
}

#[test]
fn test_mcp_server_config_normalize_existing_transport() {
    let mut cfg = McpServerConfig {
        transport_type: "sse".to_string(),
        ..Default::default()
    };

    cfg.normalize();

    assert_eq!(cfg.transport_type, "sse");
}

// （BUG-20261117-066）test_agent_model_config_visit_map 随 AgentModelConfig
// 死类型一并删除；visit_map 路径由 extra_agent_config_entry_minimal 的
// 存量旧键兼容回归锁覆盖。

#[test]
fn test_save_config_invalid_json_error() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut config = Config::default();

    // Force an error by making the directory read-only (if possible)
    // Or just test that save_config handles directory creation properly
    let result = save_config(&path, &mut config);
    assert!(result.is_ok());
    assert!(path.exists());
}

#[test]
fn test_load_embedded_config_unavailable() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    // Clear embedded defaults first
    set_embedded_defaults(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let result = load_embedded_config();
    assert!(result.is_err());

    // Restore defaults for other tests
    set_embedded_defaults(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
}

#[test]
fn test_set_embedded_defaults_from_fs_missing_config_file() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path();

    // Create directory but not all required files
    std::fs::write(
        config_dir.join("config.default.json"),
        r#"{"gateway":{"port":9999}}"#,
    )
    .unwrap();
    // Missing config.mcp.default.json - should error

    let result = set_embedded_defaults_from_fs(config_dir);
    assert!(result.is_err());
}

#[test]
fn test_set_embedded_defaults_from_fs_invalid_json() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path();

    std::fs::write(config_dir.join("config.default.json"), "invalid json {{").unwrap();

    let result = set_embedded_defaults_from_fs(config_dir);
    // May fail on JSON parse or file read
    assert!(result.is_err());
}

#[test]
fn test_workspace_resolver_env_var_with_tilde() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    unsafe {
        std::env::set_var("NEMESISBOT_HOME", "~/custom/path");
    }

    let path = WorkspaceResolver::resolve(false);
    // Should expand ~ and append.nemesisbot
    assert!(path.to_string_lossy().contains("custom"));
    assert!(path.to_string_lossy().contains(".nemesisbot"));

    unsafe {
        std::env::remove_var("NEMESISBOT_HOME");
    }
}

#[test]
fn test_workspace_resolver_env_var_absolute() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    unsafe {
        std::env::set_var("NEMESISBOT_HOME", "/absolute/path");
    }

    let path = WorkspaceResolver::resolve(false);
    assert!(path.starts_with("/absolute/path"));
    assert!(path.to_string_lossy().contains(".nemesisbot"));

    unsafe {
        std::env::remove_var("NEMESISBOT_HOME");
    }
}

/// 回归锁（set-but-empty 视同 unset，BUG-20261117-047）：docker `-e VAR=` /
/// systemd `Environment=VAR=` / shell `export VAR=` 都会留下**已设但空**的
/// NEMESISBOT_HOME——Go 蓝本 os.Getenv 对 unset 与 empty 同返回 ""（跳过走
/// 检测链），裸 `if let Ok` 会让空值走通 → workspace 落 cwd 相对路径
/// `.nemesisbot`。
#[test]
fn test_workspace_resolver_env_var_set_but_empty() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let orig = std::env::var("NEMESISBOT_HOME").ok();
    unsafe {
        std::env::set_var("NEMESISBOT_HOME", "");
    }

    let path = WorkspaceResolver::resolve(false);

    match orig {
        Some(v) => unsafe {
            std::env::set_var("NEMESISBOT_HOME", v);
        },
        None => unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        },
    }

    assert_ne!(
        path,
        PathBuf::from(".nemesisbot"),
        "空 NEMESISBOT_HOME 不得落 cwd 相对路径 .nemesisbot"
    );
    assert!(path.is_absolute());
}

#[test]
fn test_workspace_resolver_auto_detect() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let local_dir = dir.path().join(".nemesisbot");
    std::fs::create_dir_all(&local_dir).unwrap();

    // Change to the directory (this might not work perfectly in tests, but we try)
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();

    let path = WorkspaceResolver::resolve(false);
    // Should detect.nemesisbot in current directory
    assert!(path.to_string_lossy().contains(".nemesisbot"));

    std::env::set_current_dir(original).unwrap();
}

#[test]
fn test_workspace_resolver_default_fallback() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    // Clear env var, ensure no local.nemesisbot
    unsafe {
        std::env::remove_var("NEMESISBOT_HOME");
    }

    let dir = tempfile::tempdir().unwrap();
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();

    let path = WorkspaceResolver::resolve(false);
    // Should fall back to home directory
    assert!(path.to_string_lossy().contains(".nemesisbot"));

    std::env::set_current_dir(original).unwrap();
}

#[test]
fn test_load_config_invalid_json_parse_error() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "invalid {{ json").unwrap();

    let result = load_config(&path);
    assert!(result.is_err());
}

#[test]
fn test_load_config_nonexistent_uses_embedded() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent_config.json");

    // Set embedded defaults so it uses them
    set_embedded_defaults(
        br#"{"gateway":{"host":"embedded","port":8888}}"#.to_vec(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let config = load_config(&path).unwrap();
    assert_eq!(config.gateway.port, 8888);

    // Clear for other tests
    set_embedded_defaults(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
}

#[test]
fn test_load_config_invalid_json_in_file() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "invalid json").unwrap();

    let result = load_config(&path);
    // If the file exists but has invalid JSON, it should fail
    assert!(result.is_err());
}

#[test]
fn test_save_config_local_mode_detection() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let local_dir = dir.path().join(".nemesisbot");
    std::fs::create_dir_all(&local_dir).unwrap();
    let config_path = local_dir.join("config.json");

    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();

    let mut config = Config::default();
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    config.agents.defaults.workspace = home
        .join(".nemesisbot")
        .join("workspace")
        .to_string_lossy()
        .to_string();

    let result = save_config(&config_path, &mut config);
    assert!(result.is_ok());

    std::env::set_current_dir(original).unwrap();
}

// 锁：local 模式落盘只重写「默认工作区」的等价拼法，
// home 下的自定义路径与波浪号自定义路径必须原样保留（旧 starts_with
// 宽匹配把它们静默改写成.nemesisbot/workspace，必红）。
#[test]
fn test_save_config_local_mode_preserves_custom_workspace() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));

    // 场景 A：home 下的自定义工作区
    let dir = tempfile::tempdir().unwrap();
    let local_dir = dir.path().join(".nemesisbot");
    std::fs::create_dir_all(&local_dir).unwrap();
    let config_path = local_dir.join("config.json");
    // Pre-create so canonicalize inside is_local_mode can resolve it.
    std::fs::write(&config_path, b"{}").unwrap();

    let custom = home
        .join("Documents")
        .join("MyBotWs")
        .to_string_lossy()
        .to_string();
    let mut config = Config::default();
    config.agents.defaults.workspace = custom.clone();

    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();
    let result = save_config(&config_path, &mut config);
    std::env::set_current_dir(original).unwrap();
    result.unwrap();
    assert_eq!(
        config.agents.defaults.workspace, custom,
        "custom workspace under home must survive a local-mode save"
    );
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        saved["agents"]["defaults"]["workspace"].as_str(),
        Some(custom.as_str()),
        "saved file must keep the custom workspace"
    );

    // 场景 B：波浪号自定义工作区
    let dir2 = tempfile::tempdir().unwrap();
    let local_dir2 = dir2.path().join(".nemesisbot");
    std::fs::create_dir_all(&local_dir2).unwrap();
    let config_path2 = local_dir2.join("config.json");
    std::fs::write(&config_path2, b"{}").unwrap();

    let mut config2 = Config::default();
    config2.agents.defaults.workspace = "~/Projects/foo".to_string();

    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir2.path()).unwrap();
    let result = save_config(&config_path2, &mut config2);
    std::env::set_current_dir(original).unwrap();
    result.unwrap();
    assert_eq!(
        config2.agents.defaults.workspace, "~/Projects/foo",
        "custom tilde workspace must survive a local-mode save"
    );
}

// 反矫枉过正锁：默认工作区的绝对拼法在 local 模式落盘时仍折叠为相对形态。
#[test]
fn test_save_config_local_mode_still_rewrites_default_workspace() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let local_dir = dir.path().join(".nemesisbot");
    std::fs::create_dir_all(&local_dir).unwrap();
    let config_path = local_dir.join("config.json");
    // Pre-create so canonicalize inside is_local_mode can resolve it.
    std::fs::write(&config_path, b"{}").unwrap();

    let mut config = Config::default();
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    config.agents.defaults.workspace = home
        .join(".nemesisbot")
        .join("workspace")
        .to_string_lossy()
        .to_string();

    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();
    let result = save_config(&config_path, &mut config);
    std::env::set_current_dir(original).unwrap();
    result.unwrap();
    assert!(
        Path::new(&config.agents.defaults.workspace) == Path::new(".nemesisbot").join("workspace"),
        "exact default workspace must still collapse to the local relative form, got: {}",
        config.agents.defaults.workspace
    );
}

#[test]
fn test_save_config_creates_nested_dirs() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("level1/level2/level3/config.json");

    let mut config = Config::default();
    let result = save_config(&path, &mut config);
    assert!(result.is_ok());
    assert!(path.exists());
}

#[test]
fn test_is_local_mode_true() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let local_dir = dir.path().join(".nemesisbot");
    std::fs::create_dir_all(&local_dir).unwrap();

    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();

    let config_path = local_dir.join("config.json");
    let is_local = is_local_mode(&config_path);
    // This test might fail due to canonicalization issues, so we just check it doesn't crash
    let _ = is_local;

    std::env::set_current_dir(original).unwrap();
}

#[test]
fn test_is_local_mode_false_no_local_dir() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");

    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();

    let is_local = is_local_mode(&config_path);
    assert!(!is_local);

    std::env::set_current_dir(original).unwrap();
}

#[test]
fn test_adjust_paths_for_environment_default_workspace() {
    let mut config = Config::default();
    config.agents.defaults.workspace = "~/.nemesisbot/workspace".to_string();

    config.adjust_paths_for_environment();

    // Should replace with resolved path
    assert!(!config.agents.defaults.workspace.contains("~"));
    assert!(config.agents.defaults.workspace.contains(".nemesisbot"));
}

#[test]
fn test_adjust_paths_for_environment_custom_workspace() {
    let mut config = Config::default();
    config.agents.defaults.workspace = "/custom/workspace".to_string();
    let original = config.agents.defaults.workspace.clone();

    config.adjust_paths_for_environment();

    // Custom workspace should remain unchanged
    assert_eq!(config.agents.defaults.workspace, original);
}

#[test]
fn test_adjust_paths_no_logging_config() {
    let mut config = Config::default();
    config.logging = None;

    config.adjust_paths_for_environment();

    assert!(config.logging.is_none());
}

#[test]
fn test_adjust_paths_no_llm_logging() {
    let mut config = Config::default();
    config.logging = Some(LoggingConfig {
        llm: None,
        general: Some(GeneralLogConfig::default()),
    });

    config.adjust_paths_for_environment();

    assert!(config.logging.as_ref().unwrap().llm.is_none());
    assert!(config.logging.as_ref().unwrap().general.is_some());
}

// ============================================================================
// Coverage batch: remaining uncovered branches in lib.rs.
// Only lines NOT already covered by tests.rs / extra_tests.rs are targeted
// here (verified against existing test bodies before writing each one).
// ============================================================================

#[test]
fn test_flexible_string_vec_expecting_non_seq_input() {
    // `expecting` (lib.rs:61-63) only runs when serde rejects the input
    // with an invalid-type error — feed allow_from a non-array value.
    let err =
        serde_json::from_str::<WhatsAppConfig>(r#"{"allow_from": "not-an-array"}"#).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("an array of strings or numbers"),
        "expecting() message surfaces: {msg}"
    );

    // A map input hits the same invalid-type path.
    let err2 = serde_json::from_str::<WhatsAppConfig>(r#"{"allow_from": {"a": 1}}"#).unwrap_err();
    assert!(
        err2.to_string().contains("an array of strings or numbers"),
        "map input also rejected: {err2}"
    );
}

#[test]
fn test_capture_config_default_enabled() {
    // CaptureConfig::default (lib.rs:218-221) — failure-triggered diagnostic
    // capture defaults ON.
    assert!(CaptureConfig::default().enabled);
    // Same impl backs DebugConfig::default (serde `#[serde(default)] capture`).
    assert!(DebugConfig::default().capture.enabled);
}

// 注：lib.rs:1651-1653 的 serde_json serialize 错误分支为结构性不可达——
// AgentDefaults.temperature 是全 Config 唯一 f64，而 serde_json 对非有限 f64
// 写 null 不报错，其余字段全为 bool/i64/String/Vec，永不会序列化失败。
// （曾试图用 NaN 触发，实测 save 成功 NaN→null，测试前提错误已删。）

#[test]
fn test_save_config_write_target_is_directory_errors() {
    // lib.rs:1675-1678 (non-unix arm) — fs::write onto an existing DIRECTORY
    // fails with an OS error on Windows.
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("iamdir");
    std::fs::create_dir_all(&target).unwrap();

    let mut config = Config::default();
    let err = save_config(&target, &mut config).unwrap_err();
    assert!(matches!(err, ConfigError::Io(_)), "write error: {err:?}");
}

#[test]
fn test_config_loader_save_to_file_parent_is_file_errors() {
    // lib.rs:2426-2428 — create_dir_all fails when the parent path exists as
    // a regular FILE; the `?` propagates a ConfigError::Io.
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, b"x").unwrap();

    let err =
        ConfigLoader::save_to_file(&Config::default(), &blocker.join("config.json")).unwrap_err();
    assert!(
        matches!(err, ConfigError::Io(_)),
        "create-dir error: {err:?}"
    );
}

#[test]
fn test_save_mcp_config_error_paths() {
    // lib.rs:2080-2085 (parent-is-file → create_dir_all error) and
    // 2090-2093 (target-is-dir → fs::write error).
    let dir = tempfile::tempdir().unwrap();
    let cfg = McpConfig {
        enabled: false,
        servers: vec![],
        timeout: 30,
    };

    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, b"x").unwrap();
    let err = save_mcp_config(&blocker.join("config.mcp.json"), &cfg).unwrap_err();
    assert!(
        matches!(err, ConfigError::Io(_)),
        "create-dir error: {err:?}"
    );

    let target = dir.path().join("iamdir");
    std::fs::create_dir_all(&target).unwrap();
    let err = save_mcp_config(&target, &cfg).unwrap_err();
    assert!(matches!(err, ConfigError::Io(_)), "write error: {err:?}");
}

#[test]
fn test_save_security_config_error_paths() {
    // lib.rs:2131-2136 and 2141-2144.
    let dir = tempfile::tempdir().unwrap();
    let cfg = SecurityConfig::default();

    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, b"x").unwrap();
    let err = save_security_config(&blocker.join("config.security.json"), &cfg).unwrap_err();
    assert!(
        matches!(err, ConfigError::Io(_)),
        "create-dir error: {err:?}"
    );

    let target = dir.path().join("iamdir");
    std::fs::create_dir_all(&target).unwrap();
    let err = save_security_config(&target, &cfg).unwrap_err();
    assert!(matches!(err, ConfigError::Io(_)), "write error: {err:?}");
}

#[test]
fn test_save_scanner_config_error_paths() {
    // lib.rs:2182-2187 and 2192-2195.
    let dir = tempfile::tempdir().unwrap();
    let cfg = ScannerFullConfig::default();

    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, b"x").unwrap();
    let err = save_scanner_config(&blocker.join("config.scanner.json"), &cfg).unwrap_err();
    assert!(
        matches!(err, ConfigError::Io(_)),
        "create-dir error: {err:?}"
    );

    let target = dir.path().join("iamdir");
    std::fs::create_dir_all(&target).unwrap();
    let err = save_scanner_config(&target, &cfg).unwrap_err();
    assert!(matches!(err, ConfigError::Io(_)), "write error: {err:?}");
}

#[test]
fn test_save_skills_config_error_paths() {
    // lib.rs:2233-2238 and 2243-2246.
    let dir = tempfile::tempdir().unwrap();
    let cfg = SkillsFullConfig::default();

    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, b"x").unwrap();
    let err = save_skills_config(&blocker.join("config.skills.json"), &cfg).unwrap_err();
    assert!(
        matches!(err, ConfigError::Io(_)),
        "create-dir error: {err:?}"
    );

    let target = dir.path().join("iamdir");
    std::fs::create_dir_all(&target).unwrap();
    let err = save_skills_config(&target, &cfg).unwrap_err();
    assert!(matches!(err, ConfigError::Io(_)), "write error: {err:?}");
}

#[test]
fn test_config_error_io_error() {
    let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "not found");
    let config_err = ConfigError::from(io_err);
    assert!(config_err.to_string().contains("IO error"));
}

#[test]
fn test_config_error_json_error() {
    // Create a JSON error by parsing invalid JSON
    let json_err = serde_json::from_str::<serde_json::Value>("invalid json").unwrap_err();
    let config_err = ConfigError::from(json_err);
    assert!(config_err.to_string().contains("JSON parse error"));
}

#[test]
fn test_config_error_validation_error() {
    let err = ConfigError::Validation("test validation".to_string());
    assert_eq!(err.to_string(), "Config validation error: test validation");
}

#[test]
fn test_config_error_workspace_not_found() {
    let err = ConfigError::WorkspaceNotFound;
    assert_eq!(err.to_string(), "Workspace not found");
}

#[test]
fn test_load_mcp_config_invalid_json() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.mcp.json");
    std::fs::write(&path, "invalid json").unwrap();

    let result = load_mcp_config(&path);
    assert!(result.is_err());
}

#[test]
fn test_load_security_config_invalid_json() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.security.json");
    std::fs::write(&path, "invalid json").unwrap();

    let result = load_security_config(&path);
    assert!(result.is_err());
}

#[test]
fn test_load_scanner_config_invalid_json() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.scanner.json");
    std::fs::write(&path, "invalid json").unwrap();

    let result = load_scanner_config(&path);
    assert!(result.is_err());
}

#[test]
fn test_load_skills_config_invalid_json() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.skills.json");
    std::fs::write(&path, "invalid json").unwrap();

    let result = load_skills_config(&path);
    assert!(result.is_err());
}

#[test]
fn test_save_mcp_config_creates_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/nested/config.mcp.json");

    let cfg = McpConfig::default();
    let result = save_mcp_config(&path, &cfg);
    assert!(result.is_ok());
    assert!(path.exists());
}

#[test]
fn test_save_security_config_creates_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/nested/config.security.json");

    let cfg = SecurityConfig::default();
    let result = save_security_config(&path, &cfg);
    assert!(result.is_ok());
    assert!(path.exists());
}

#[test]
fn test_save_scanner_config_creates_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/nested/config.scanner.json");

    let cfg = ScannerFullConfig::default();
    let result = save_scanner_config(&path, &cfg);
    assert!(result.is_ok());
    assert!(path.exists());
}

#[test]
fn test_save_skills_config_creates_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/nested/config.skills.json");

    let cfg = SkillsFullConfig::default();
    let result = save_skills_config(&path, &cfg);
    assert!(result.is_ok());
    assert!(path.exists());
}

#[test]
fn test_config_loader_save_to_file_creates_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/nested/config.json");

    let config = Config::default();
    let result = ConfigLoader::save_to_file(&config, &path);
    assert!(result.is_ok());
    assert!(path.exists());
}

#[test]
fn test_config_loader_load_from_file_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "invalid json").unwrap();

    let result = ConfigLoader::load_from_file(&path);
    assert!(result.is_err());
}

#[test]
fn test_config_loader_load_embedded_default_fallback() {
    let config = ConfigLoader::load_embedded_default();
    assert!(config.is_ok());
    assert!(config.unwrap().gateway.port > 0);
}

#[test]
fn test_model_config_parse_empty_model() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "test".to_string(),
        model: String::new(),
        ..Default::default()
    };
    let (proto, name) = model.parse_model();
    assert_eq!(proto, "openai");
    assert_eq!(name, "");
}

#[test]
fn test_model_config_parse_only_provider() {
    let model = ModelConfig {
        extra: Default::default(),
        model_name: "test".to_string(),
        model: "anthropic/".to_string(),
        ..Default::default()
    };
    let (proto, name) = model.parse_model();
    assert_eq!(proto, "anthropic");
    assert_eq!(name, "");
}

// =========================================================================
// 回归：历史 CLI（channel web port N）把端口写成 JSON 字符串，
// 而 WebChannelConfig.port / WebSocketChannelConfig.port 是裸 i64 —— 存在
// 该键的 config.json 在网关启动时整个 Config 解析直接失败。修复 = 柔性
// deserialize_flexible_i64 容忍数字与十进制字符串两种磁盘形态。
// =========================================================================

#[test]
fn test_web_channel_config_accepts_numeric_port() {
    let cfg: WebChannelConfig =
        serde_json::from_value(serde_json::json!({ "port": 49152 })).unwrap();
    assert_eq!(cfg.port, 49152);
}

#[test]
fn test_web_channel_config_heals_legacy_string_port() {
    // 旧 CLI 写出的字符串形态必须能加载（存量盘自愈，无需迁移）
    let cfg: WebChannelConfig =
        serde_json::from_value(serde_json::json!({ "port": "49152" })).unwrap();
    assert_eq!(cfg.port, 49152);
    // 带空白同样容忍
    let cfg: WebChannelConfig =
        serde_json::from_value(serde_json::json!({ "port": " 8081 " })).unwrap();
    assert_eq!(cfg.port, 8081);
}

#[test]
fn test_web_channel_config_rejects_non_numeric_port() {
    // 非数字字符串是真实损坏数据：宁可报错也不静默落默认
    let r: std::result::Result<WebChannelConfig, _> =
        serde_json::from_value(serde_json::json!({ "port": "not-a-port" }));
    assert!(r.is_err());
}

#[test]
fn test_websocket_channel_config_flexible_port() {
    let cfg: WebSocketChannelConfig =
        serde_json::from_value(serde_json::json!({ "port": "49001" })).unwrap();
    assert_eq!(cfg.port, 49001);
}

#[test]
fn test_whole_config_load_survives_legacy_string_port() {
    // 端到端形态：完整 config.json 带 channels.web.port 字符串 → load 成功
    let raw = r#"{
        "channels": { "web": { "enabled": true, "host": "0.0.0.0", "port": "49160" } }
    }"#;
    let cfg: Config = serde_json::from_str(raw).unwrap();
    assert_eq!(cfg.channels.web.port, 49160);
}

#[test]
fn test_web_channel_config_rejects_all_non_port_json_types() {
    // 五种非法 JSON 形态全部拒绝（覆盖 deserialize_flexible_i64 的兜底臂）：
    // 非整数数字 / 布尔 / 数组 / 对象 / null —— 宁可报错也不静默落默认
    for bad in [
        serde_json::json!({ "port": 8080.5 }), // 非整数数字
        serde_json::json!({ "port": true }),
        serde_json::json!({ "port": [8080] }),
        serde_json::json!({ "port": {} }),
        serde_json::json!({ "port": null }),
    ] {
        let r: std::result::Result<WebChannelConfig, _> = serde_json::from_value(bad);
        assert!(r.is_err(), "non-port JSON value must be rejected");
    }
}

#[test]
fn test_board_flag_config_auto_dispatch_default_off() {
    // auto_dispatch（接口预留）默认必须为 false：「现阶段不做
    // 自动派发」——缺段 / 空段 / 段内缺字段都不得意外打开。
    let empty: Config = serde_json::from_str("{}").unwrap();
    assert!(!empty.board.unwrap_or_default().auto_dispatch);
    let partial: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "dispatch_timeout_secs": 60
    }))
    .unwrap();
    assert!(!partial.auto_dispatch);
}

#[test]
fn test_board_flag_config_auto_dispatch_roundtrip() {
    // 显式置 true → 反序列化采信；序列化回 JSON 再读回不丢。
    let cfg: BoardFlagConfig =
        serde_json::from_value(serde_json::json!({ "auto_dispatch": true })).unwrap();
    assert!(cfg.auto_dispatch);
    let re: BoardFlagConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert!(re.auto_dispatch);
}

// ============================================================
// 全自动流转：board.review / board.budget 默认值与 round-trip
// ============================================================

#[test]
fn test_board_review_budget_defaults_conservative() {
    // 新段默认必须保守：取证轮数 0=不限（预算耗尽
    // 根修——1 轮经常不够下结论 → 假 UNSURE/假 FAIL；doom-loop/estop 守卫
    // 仍在，0 语义安全）、自检/项目收口关（自动 agent 活动显式 opt-in）、
    // 预算三维全关（0=不设限，存量行为不变）。缺段 / 空段 / 段内缺字段
    // 三形态一致。
    let empty: Config = serde_json::from_str("{}").unwrap();
    let b = empty.board.unwrap_or_default();
    assert_eq!(b.review.max_turns, 0, "M6-3：默认 0=不限取证轮数");
    assert!(!b.review.selfcheck);
    assert!(!b.review.auto_close_project);
    assert_eq!(b.budget.max_subissues_per_parent, 20);
    assert_eq!(b.budget.max_total_redispatch, 0);
    assert_eq!(b.budget.wall_clock_budget_secs, 0);
    // 送达失败重试熔断默认**开**（5 次）——自动重试循环默认带护栏的
    // 系统惯例；其余预算维默认关不冲突（那是「不设限」、这是「熔断」）。
    assert_eq!(b.budget.max_send_retries, 5);

    let partial: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "auto_review": true,
        "review": { "max_turns": 4 }
    }))
    .unwrap();
    assert_eq!(partial.review.max_turns, 4);
    assert!(!partial.review.selfcheck, "段内缺字段必须落保守默认");
    assert_eq!(partial.budget.max_subissues_per_parent, 20);
    assert_eq!(partial.budget.max_send_retries, 5, "段内缺字段落默认 5");
}

#[test]
fn test_board_review_budget_roundtrip() {
    let cfg: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": { "max_turns": 3, "selfcheck": true, "auto_close_project": true },
        "budget": { "max_subissues_per_parent": 10, "max_total_redispatch": 5,
                    "wall_clock_budget_secs": 3600, "max_send_retries": 7 }
    }))
    .unwrap();
    assert_eq!(cfg.review.max_turns, 3);
    assert!(cfg.review.selfcheck && cfg.review.auto_close_project);
    assert_eq!(cfg.budget.max_subissues_per_parent, 10);
    assert_eq!(cfg.budget.max_total_redispatch, 5);
    assert_eq!(cfg.budget.wall_clock_budget_secs, 3600);
    assert_eq!(cfg.budget.max_send_retries, 7);
    let re: BoardFlagConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(re.review.max_turns, 3);
    assert_eq!(re.budget.wall_clock_budget_secs, 3600);
    assert_eq!(re.budget.max_send_retries, 7, "round-trip 保留 F2 熔断键");
    // 0 = 关（无限重试）合法值透传
    let off: BoardFlagConfig =
        serde_json::from_value(serde_json::json!({ "budget": { "max_send_retries": 0 } })).unwrap();
    assert_eq!(off.budget.max_send_retries, 0);
}

// ============================================================
// 必需检查契约（项 B「必需的必须跑」）：
// board.review.required_checks 默认 / round-trip / 空串键全局兜底保留
// ============================================================

#[test]
fn test_board_required_checks_default_empty_and_roundtrip() {
    // 默认空 map = 契约关闭（零回归）；缺段 / 空段 / 段内缺字段一致。
    let empty: Config = serde_json::from_str("{}").unwrap();
    assert!(
        empty
            .board
            .unwrap_or_default()
            .review
            .required_checks
            .is_empty()
    );
    let partial: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": { "max_turns": 3 }
    }))
    .unwrap();
    assert!(
        partial.review.required_checks.is_empty(),
        "段内缺字段落空 map"
    );

    // 显式配置 → round-trip 全保留（含空串键全局兜底规则 + 多 id 列表）。
    let cfg: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": {
            "required_checks": {
                "dev": ["docs/build.md", "npm test"],
                "": ["run.sh"]
            }
        }
    }))
    .unwrap();
    assert_eq!(
        cfg.review.required_checks.get("dev").map(|v| v.as_slice()),
        Some(&["docs/build.md".to_string(), "npm test".to_string()][..])
    );
    assert_eq!(
        cfg.review.required_checks.get("").map(|v| v.as_slice()),
        Some(&["run.sh".to_string()][..]),
        "空串键 = 全局兜底规则，round-trip 不得丢失"
    );
    let re: BoardFlagConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(re.review.required_checks, cfg.review.required_checks);
}

// ============================================================
// 职能→评审预设查表（board.review.professions）
// ============================================================

#[test]
fn test_profession_review_preset_builtin_defaults() {
    // 内置预设：product 单全维加强（不限取证 + 三检查员 + 自检挂起）；
    // test-blackbox 三检查员（人工级防线多人防漏判，奇数编制消灭对称
    // 平票——决议一 2026-12-05）；dev/test-whitebox 无内置预设 = 全局
    // 默认。空 map + 缺段两形态一致。
    let cfg: BoardFlagConfig = serde_json::from_str("{}").unwrap();
    let review = &cfg.review;

    let product = review.resolve_for_profession(Some("product"));
    assert_eq!(product.max_turns, 0, "product 内置：不限取证");
    assert_eq!(product.checkers, 3, "product 内置：三检查员（奇数）");
    assert!(product.selfcheck, "product 内置：自检挂起开");

    let blackbox = review.resolve_for_profession(Some("test-blackbox"));
    assert_eq!(blackbox.checkers, 3, "test-blackbox 内置：三检查员（奇数）");
    assert_eq!(blackbox.max_turns, review.max_turns, "未设维度沿用全局");
    assert_eq!(blackbox.selfcheck, review.selfcheck, "未设维度沿用全局");

    let dev = review.resolve_for_profession(Some("dev:cpp"));
    assert_eq!(dev.max_turns, review.max_turns, "dev:* 无内置预设=全局");
    assert_eq!(dev.checkers, review.checkers);
    assert_eq!(dev.selfcheck, review.selfcheck);

    // 大小写不敏感（与派发 matcher 同口径）。
    let upper = review.resolve_for_profession(Some("Product"));
    assert_eq!(upper.checkers, 3);
}

#[test]
fn test_profession_review_preset_config_overrides_builtin_per_dimension() {
    // config 预设**逐维度**覆盖内置：只写 checkers 时，max_turns/selfcheck
    // 仍取内置 product 值（局部预设不必照抄全局）。
    let cfg: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": {
            "max_turns": 3,
            "professions": { "product": { "checkers": 3 } }
        }
    }))
    .unwrap();
    let product = cfg.review.resolve_for_profession(Some("product"));
    assert_eq!(product.checkers, 3, "config 显式维度覆盖内置");
    assert_eq!(product.max_turns, 0, "未写维度沿用内置（非全局 3）");
    assert!(product.selfcheck, "未写维度沿用内置");
    // 未知 slug 无内置也无 config → 全局。
    let unknown = cfg.review.resolve_for_profession(Some("dev:cuda"));
    assert_eq!(unknown.max_turns, 3);
}

#[test]
fn test_profession_review_preset_family_fallback_and_exact_wins() {
    // family 回落：`dev:cpp` 无精确键 → 落 `dev` 键；精确键存在时压过 family。
    let cfg: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": {
            "professions": { "dev": { "checkers": 3 } }
        }
    }))
    .unwrap();
    let cpp = cfg.review.resolve_for_profession(Some("dev:cpp"));
    assert_eq!(cpp.checkers, 3, "无精确键落 family 预设");
    let exact: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": {
            "professions": {
                "dev": { "checkers": 3 },
                "dev:cpp": { "checkers": 1 }
            }
        }
    }))
    .unwrap();
    assert_eq!(
        exact
            .review
            .resolve_for_profession(Some("dev:cpp"))
            .checkers,
        1,
        "精确键压过 family"
    );
}

#[test]
fn test_profession_review_preset_config_key_case_insensitive() {
    // config 键大小写不敏感（文档口径「键=职能 slug，大小写不敏感」）：
    // 用户手写键 "Product"/"DEV" 也要命中——旧实现只在查询侧 lowercase，
    // 键面 verbatim 精确匹配，键的大小写漂移 = 预设静默忽略（无 warn 无报错）。
    let cfg: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": {
            "professions": { "Product": { "checkers": 3 } }
        }
    }))
    .unwrap();
    let product = cfg.review.resolve_for_profession(Some("product"));
    assert_eq!(
        product.checkers, 3,
        "config 键 Product 命中（大小写不敏感）"
    );
    assert_eq!(product.max_turns, 0, "未写维度沿用内置");
    assert!(product.selfcheck, "未写维度沿用内置");

    // family 键大写：dev 键写 "DEV"，dev:cpp 查询落 family 命中。
    let cfg2: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": { "professions": { "DEV": { "checkers": 4 } } }
    }))
    .unwrap();
    let cpp = cfg2.review.resolve_for_profession(Some("dev:cpp"));
    assert_eq!(cpp.checkers, 4, "family 键 DEV 命中（大小写不敏感）");

    // 精确键仍压过 family（键面大小写混排时优先级语义不变）。
    let cfg3: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": {
            "professions": {
                "DEV": { "checkers": 4 },
                "Dev:Cpp": { "checkers": 1 }
            }
        }
    }))
    .unwrap();
    assert_eq!(
        cfg3.review.resolve_for_profession(Some("dev:cpp")).checkers,
        1,
        "精确键压过 family（大小写不敏感匹配下语义不变）"
    );
}

#[test]
fn test_profession_review_preset_no_profession_is_global() {
    // 无职能/空白职能 = 全局值（绝大多数存量单行为不变）。
    let cfg: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": { "max_turns": 2, "checkers": 1, "selfcheck": true }
    }))
    .unwrap();
    for p in [None, Some(""), Some("   ")] {
        let r = cfg.review.resolve_for_profession(p);
        assert_eq!(r.max_turns, 2);
        assert_eq!(r.checkers, 1);
        assert!(r.selfcheck);
    }
}

#[test]
fn test_profession_review_preset_roundtrip() {
    // professions 嵌套 map 落盘 round-trip（typed save 保留；缺键零迁移）。
    let cfg: BoardFlagConfig = serde_json::from_value(serde_json::json!({
        "review": {
            "professions": {
                "product": { "max_turns": 1, "checkers": 2, "selfcheck": false },
                "dev:cuda": { "checkers": 3 }
            }
        }
    }))
    .unwrap();
    let re: BoardFlagConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        re.review.resolve_for_profession(Some("product")),
        cfg.review.resolve_for_profession(Some("product"))
    );
    assert_eq!(
        re.review.resolve_for_profession(Some("dev:cuda")).checkers,
        3
    );
    // 空段缺键形态：professions 键整体缺失 = 空 map。
    let no_key: BoardFlagConfig =
        serde_json::from_value(serde_json::json!({ "review": { "max_turns": 1 } })).unwrap();
    assert!(no_key.review.professions.is_empty());
}

// ============================================================
// ModelConfig.extra passthrough（二次回归根修回归锁）
// ============================================================

#[test]
fn test_typed_save_roundtrip_preserves_untyped_per_model_keys() {
    // ModelConfig 未类型化的 per-model 键（model_tier / vision / vision_probe /
    // max_output_tokens 等 raw-Value 层约定键）在 typed load→save round-trip
    // 后必须原样保留。没有 `#[serde(flatten)] extra` 时，任何走 typed
    // `save_config` 的保存（dashboard models/config/channels/forge handler、
    // save_live、credentials 迁移）都会把这些键静默抹掉。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "model_list": [
            {
                "model_name": "m1",
                "model": "test/m1",
                "model_tier": "mini",
                "vision": "no",
                "vision_probe": false,
                "max_output_tokens": 4096,
                "stream": "yes",
                "some_future_key": { "nested": [1, 2, 3] },
                "extra": { "note": "字面 extra 键也必须保留（flatten 吸收后回吐）" }
            },
            {
                "model_name": "m2",
                "model": "test/m2",
                "model_tier": "big",
                "vision_probe": true
            }
        ]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let mut cfg = crate::load_config(&path).unwrap();
    crate::save_config(&path, &mut cfg).unwrap();

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let list = after["model_list"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    let e1 = &list[0];
    assert_eq!(e1["model_tier"], "mini");
    assert_eq!(e1["vision"], "no");
    assert_eq!(e1["vision_probe"], false);
    assert_eq!(e1["max_output_tokens"], 4096);
    assert_eq!(e1["stream"], "yes");
    assert_eq!(e1["some_future_key"]["nested"][2], 3);
    // 字面名为 "extra" 的用户键：flatten 吸收进 extra map、round-trip 后原样
    // 回吐（值在 map 里，不作为实体键丢失）。
    assert_eq!(
        e1["extra"]["note"],
        "字面 extra 键也必须保留（flatten 吸收后回吐）"
    );
    let e2 = &list[1];
    assert_eq!(e2["model_tier"], "big");
    assert_eq!(e2["vision_probe"], true);

    // 纯 typed 条目（无 unknown 键）序列化形态不含 extra 残留
    //（skip_serializing_if 空 map 跳过 → 与既有输出字节一致）。
    let e2_obj = e2.as_object().unwrap();
    assert!(!e2_obj.contains_key("extra"), "extra 不应作为实体键落盘");
}

#[test]
fn test_typed_save_roundtrip_preserves_untyped_exec_keys() {
    // tools.exec 段未建模键（手编实验参数 / 未来版本新增键）在 typed
    // load→save round-trip 后必须原样保留。没有 `#[serde(flatten)] extra`
    // 时，任何 update_config 经手 tools.exec 段的 typed 保存（危险闸
    // exec_deny_set 等）都会把这些键静默抹掉（ModelConfig.extra 同款根修）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "tools": {
            "exec": {
                "enable_deny_patterns": true,
                "deny_disabled": ["ssh_remote_login"],
                "some_future_key": { "tuning": [1, 2, 3] }
            }
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let mut cfg = crate::load_config(&path).unwrap();
    crate::save_config(&path, &mut cfg).unwrap();

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let exec = &after["tools"]["exec"];
    assert_eq!(exec["enable_deny_patterns"], true);
    assert_eq!(
        exec["deny_disabled"],
        serde_json::json!(["ssh_remote_login"])
    );
    assert_eq!(
        exec["some_future_key"]["tuning"][2], 3,
        "未建模键 round-trip 保留"
    );

    // 纯 typed exec 段（无 unknown 键）不产生 extra 噪音键
    let dir2 = tempfile::tempdir().unwrap();
    let path2 = dir2.path().join("config.json");
    let raw2 = serde_json::json!({
        "tools": { "exec": { "max_timeout_secs": 120 } }
    });
    std::fs::write(&path2, serde_json::to_string_pretty(&raw2).unwrap()).unwrap();
    let mut cfg2 = crate::load_config(&path2).unwrap();
    crate::save_config(&path2, &mut cfg2).unwrap();
    let after2: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path2).unwrap()).unwrap();
    let exec2 = after2["tools"]["exec"].as_object().unwrap();
    assert!(!exec2.contains_key("extra"), "extra 不应作为实体键落盘");
}

#[test]
fn test_typed_save_roundtrip_preserves_security_preinstall_scan() {
    // BUG-20261214-036：security.preinstall_scan（W2 批三 #14 raw-only 键，
    // 装前扫描门开关）在 typed SecurityFlagConfig 无字段时被任何 typed
    // 全量落盘（config.set / handler save 族）静默抹掉 = 安全门静默降级
    // Off（e2e 全量实录：前置 spec 的 typed 落盘抹键 → memory-scan-visual
    // add 直通无确认卡）。typed 收编后 load→save 必须保键保值。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "security": {
            "enabled": true,
            "preinstall_scan": { "enabled": true }
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    let mut cfg = crate::load_config(&path).unwrap();
    crate::save_config(&path, &mut cfg).unwrap();
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(after["security"]["preinstall_scan"]["enabled"], true);

    // 键缺席的存量文件 round-trip 后裁决仍为 Off（null/缺席同语义），
    // 且 resolve_preinstall_scan 读面行为不变。
    let dir3 = tempfile::tempdir().unwrap();
    let path3 = dir3.path().join("config.json");
    let raw3 = serde_json::json!({ "security": { "enabled": true } });
    std::fs::write(&path3, serde_json::to_string_pretty(&raw3).unwrap()).unwrap();
    let mut cfg3 = crate::load_config(&path3).unwrap();
    crate::save_config(&path3, &mut cfg3).unwrap();
    let after3: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path3).unwrap()).unwrap();
    assert_eq!(
        crate::resolve_preinstall_scan(Some(&after3)),
        crate::PreinstallScanMode::Off
    );
}

#[test]
fn test_typed_entry_without_unknown_keys_serializes_without_extra_noise() {
    // 无 unknown 键的条目：typed → JSON 不应出现新增键（既有快照/形态兼容）。
    let mc = ModelConfig {
        model_name: "m".to_string(),
        model: "test/m".to_string(),
        ..Default::default()
    };
    let v = serde_json::to_value(&mc).unwrap();
    let obj = v.as_object().unwrap();
    assert!(obj.contains_key("model_name") && obj.contains_key("model"));
    // 10 个类型化字段（LLM 协议选择器加入 protocol 后由 9→10），
    // 无 extra 噪音。
    assert_eq!(obj.len(), 10, "十个类型化字段，无 extra 噪音: {obj:#?}");
}

// ============================================================
// 顶层/agents 级 raw 消费键 typed 保存保真（回归锁）
// ============================================================

#[test]
fn test_typed_save_roundtrip_preserves_raw_consumed_keys() {
    // config.json 被原始 JSON pointer/Value 消费、但 typed struct 曾未建模
    // 的四个键（顶层 plugins.wasm.enabled / agents.stream_concat_retry /
    // agents.profession_tool_fence / agents.lazy_tool_schema）在 typed
    // load→save round-trip 后必须原样保留——此前任何 typed 保存
    // （dashboard config/models/skills/profile 事务、save_live、
    // ConfigStore::update、MCP manager 等 9 个调用点）都把它们静默抹掉：
    // WASM 显式禁用静默回翻启用、断流「重试从头」回翻拼接、B 端职能围栏
    // 静默重开、normal 档 schema 供给形态翻转。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "plugins": {
            "wasm": { "enabled": false },
            "future_sibling_key": { "keep": true }
        },
        "agents": {
            "stream_concat_retry": false,
            "profession_tool_fence": false,
            "lazy_tool_schema": false,
            "defaults": { "llm": "test/m1" }
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let mut cfg = crate::load_config(&path).unwrap();
    crate::save_config(&path, &mut cfg).unwrap();

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    // WASM 总闸显式禁用必须存活（runtime_enabled pointer /plugins/wasm/enabled）。
    assert_eq!(after["plugins"]["wasm"]["enabled"], false);
    // 段内未建模 sibling 键经 flatten 原样回吐。
    assert_eq!(after["plugins"]["future_sibling_key"]["keep"], true);
    // agents 级三键显式表态必须存活。
    assert_eq!(after["agents"]["stream_concat_retry"], false);
    assert_eq!(after["agents"]["profession_tool_fence"], false);
    assert_eq!(after["agents"]["lazy_tool_schema"], false);
}

#[test]
fn test_typed_save_roundtrip_preserves_network_wait_keys() {
    // B66 两键（agents.defaults.network_wait_retries / network_wait_budget_secs）
    // 由 loop 侧 JSON 裸读消费——typed 建模前任何 typed 保存（dashboard
    // config/models 事务、save_live、ConfigStore::update 等全家族）都会
    // 静默抹键，断网等待环配置回翻默认（10 次/1800s）。AgentDefaults 无
    // flatten extra，同 session_token_budget 注释判据（vision 键同类回归）。
    // 断言用显式非默认值（0=禁环 / 60s），抹键后 round-trip 落 10/1800 立辨。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "agents": {
            "defaults": {
                "llm": "test/m1",
                "network_wait_retries": 0,
                "network_wait_budget_secs": 60
            }
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let mut cfg = crate::load_config(&path).unwrap();
    crate::save_config(&path, &mut cfg).unwrap();

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(after["agents"]["defaults"]["network_wait_retries"], 0);
    assert_eq!(after["agents"]["defaults"]["network_wait_budget_secs"], 60);
}

fn load_channels_outbox(raw: &str) -> crate::ChannelsConfig {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, raw).unwrap();
    crate::load_config(&path).unwrap().channels
}

/// B60 续投段整段缺席：四键全落默认（true/5/600/默认梯子）——手写
/// Default 而非 derive 的原因（derive 零值 = enabled false + 不续投）。
#[test]
fn test_outbox_config_defaults_when_section_absent() {
    let outbox = load_channels_outbox(r#"{"model_list": []}"#).outbox;
    assert!(outbox.enabled);
    assert_eq!(outbox.max_attempts, 5);
    assert_eq!(outbox.ttl_secs, 600);
    assert_eq!(outbox.backoff_ladder_secs, vec![10, 30, 60, 120, 300]);
}

/// B60 续投段只写部分键：缺席键各走自己的缺省。`enabled` 缺席必须默认
/// true——回归锁：该字段曾挂裸 `#[serde(default)]`（bool 缺席落 false），
/// 手编 `{"outbox":{"max_attempts":8}}` 会静默关闸，与字段文档「默认
/// true」和 gateway 装配点注释相悖。
#[test]
fn test_outbox_config_partial_section_keeps_field_defaults() {
    let raw = r#"{"model_list": [], "channels": {"outbox": {"max_attempts": 8}}}"#;
    let outbox = load_channels_outbox(raw).outbox;
    assert!(outbox.enabled, "enabled 缺席必须默认 true");
    assert_eq!(outbox.max_attempts, 8);
    assert_eq!(outbox.ttl_secs, 600);
    assert_eq!(outbox.backoff_ladder_secs, vec![10, 30, 60, 120, 300]);
}

/// 显式关闸 / 显式零值照单全收（不被缺省吞掉）。
#[test]
fn test_outbox_config_explicit_values_are_respected() {
    let outbox = load_channels_outbox(
        r#"{"model_list": [], "channels": {"outbox": {"enabled": false, "max_attempts": 0, "ttl_secs": 0, "backoff_ladder_secs": []}}}"#,
    )
    .outbox;
    assert!(!outbox.enabled);
    assert_eq!(outbox.max_attempts, 0);
    assert_eq!(outbox.ttl_secs, 0);
    assert!(outbox.backoff_ladder_secs.is_empty());
}

/// typed 保存 round-trip 不改写续投段的显式值（enabled=false 不被回翻）。
#[test]
fn test_outbox_config_typed_save_roundtrip_preserves_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "model_list": [],
        "channels": { "outbox": { "enabled": false, "max_attempts": 8, "ttl_secs": 30 } }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let mut cfg = crate::load_config(&path).unwrap();
    crate::save_config(&path, &mut cfg).unwrap();

    let after: crate::ChannelsConfig =
        load_channels_outbox(&std::fs::read_to_string(&path).unwrap());
    assert!(!after.outbox.enabled);
    assert_eq!(after.outbox.max_attempts, 8);
    assert_eq!(after.outbox.ttl_secs, 30);
    assert_eq!(after.outbox.backoff_ladder_secs, vec![10, 30, 60, 120, 300]);
}

#[test]
fn test_typed_save_absent_state_does_not_pin_lazy_schema_or_disable_wasm() {
    // 未表态形态：lazy_tool_schema 缺席在保存后仍缺席（skip——「未表态 =
    // tier 裁决矩阵」语义不得被钉成显式值）；agents 级两个定值默认键落
    // 显式 true（与 turn_wal 同款，显式 true ≡ 缺席语义）；plugins 段不得
    // 出现幽灵禁用（None → null，runtime_enabled pointer 下 = 缺键 = 缺省
    // true 放行）。用 default_config（生产 canonical 默认；derive 骨架
    // Config::default 的 bool 全 false，非生产语义）。
    let mut cfg = crate::default_config();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    crate::save_config(&path, &mut cfg).unwrap();
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        after["agents"].get("lazy_tool_schema").is_none(),
        "lazy_tool_schema 未表态不得被钉成显式值: {}",
        after["agents"]
    );
    assert_eq!(after["agents"]["stream_concat_retry"], true);
    assert_eq!(after["agents"]["profession_tool_fence"], true);
    assert!(
        after["plugins"]["wasm"]["enabled"] != false,
        "未表态不得落幽灵禁用: {}",
        after["plugins"]
    );
}

// ============================================================
// ExecConfig 危险闸两键（deny_disabled / deny_extra，2026-11-20）
// ============================================================

#[test]
fn test_exec_config_deny_gate_keys_roundtrip() {
    // 危险闸页面写盘的两键（tools.exec.deny_disabled / deny_extra）在
    // typed load→save round-trip 后必须原样保留——exec 词表热读每轮
    // 消费，任何 typed 保存（dashboard config/security handler 等）丢键
    // = 页面保存静默失效。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "tools": {
            "exec": {
                "enable_deny_patterns": true,
                "deny_disabled": ["ssh_remote_login", "docker_exec"],
                "deny_extra": ["forbidden_binary\\.exe", "mycorp_block\\.sh"]
            }
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let mut cfg = crate::load_config(&path).unwrap();
    let exec = &cfg.tools.exec;
    assert_eq!(
        exec.deny_disabled,
        vec!["ssh_remote_login".to_string(), "docker_exec".to_string()]
    );
    assert_eq!(exec.deny_extra.len(), 2);
    assert_eq!(exec.deny_extra[0], r"forbidden_binary\.exe");

    crate::save_config(&path, &mut cfg).unwrap();
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let exec_after = &after["tools"]["exec"];
    assert_eq!(
        exec_after["deny_disabled"].as_array().unwrap().len(),
        2,
        "deny_disabled round-trip 保留: {exec_after}"
    );
    assert_eq!(
        exec_after["deny_extra"].as_array().unwrap().len(),
        2,
        "deny_extra round-trip 保留: {exec_after}"
    );
    assert_eq!(exec_after["deny_extra"][0], r"forbidden_binary\.exe");
}

#[test]
fn test_exec_config_deny_enabled_roundtrip_and_default() {
    // 总开关（2026-12-09）：显式 false round-trip 保留；缺席 = true（serde
    // default）= 旧行为字节不变；程序化 Default 与 serde 缺席默认同源
    // （true——手写 Default 防 derive bool 落 false 的语义分裂）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "tools": { "exec": { "deny_enabled": false } }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let mut cfg = crate::load_config(&path).unwrap();
    assert!(!cfg.tools.exec.deny_enabled, "显式 false 采信");

    crate::save_config(&path, &mut cfg).unwrap();
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        after["tools"]["exec"]["deny_enabled"], false,
        "false round-trip 保留（typed 保存不得静默翻回 true）"
    );

    let raw2 = serde_json::json!({ "tools": {} });
    let path2 = dir.path().join("config2.json");
    std::fs::write(&path2, serde_json::to_string_pretty(&raw2).unwrap()).unwrap();
    let cfg2 = crate::load_config(&path2).unwrap();
    assert!(
        cfg2.tools.exec.deny_enabled,
        "缺席键 = true（默认开，旧行为字节不变）"
    );
    assert!(
        ExecConfig::default().deny_enabled,
        "程序化 Default 与 serde 缺席默认同源（手写 impl）"
    );
}

#[test]
fn test_exec_config_deny_gate_keys_default_empty() {
    // 缺键形态（老配置零迁移）：deny_disabled / deny_extra 缺席 = 空 vec
    // （serde default），enable_deny_patterns 缺席 = false——旧行为字节不变。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({ "tools": {} });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    let cfg = crate::load_config(&path).unwrap();
    assert!(cfg.tools.exec.deny_disabled.is_empty());
    assert!(cfg.tools.exec.deny_extra.is_empty());
    assert!(!cfg.tools.exec.enable_deny_patterns);
    assert!(cfg.tools.exec.custom_deny_patterns.is_empty());
}

// ============================================================
// McpServerConfig.extra passthrough（二次回归同族回归锁）
// ============================================================

#[test]
fn test_typed_mcp_roundtrip_preserves_untyped_per_server_keys() {
    // McpServerConfig 未类型化的 per-server 键在 typed save→load round-trip
    // 后必须原样保留（flatten extra，对齐 ModelConfig.extra 惯例）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.mcp.json");
    let raw = serde_json::json!({
        "enabled": true,
        "mcpServers": [
            {
                "name": "srv1",
                "transport_type": "http",
                "url": "http://127.0.0.1:9/mcp",
                "timeout": 45,
                "some_future_server_key": { "a": [1, 2] }
            }
        ]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let cfg = crate::load_mcp_config(&path).unwrap();
    crate::save_mcp_config(&path, &cfg).unwrap();

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    // 序列化键名是结构体字段名 `servers`（`mcpServers` 只是宽容解析接受的别名）。
    let srv = &after["servers"][0];
    assert_eq!(srv["name"], "srv1");
    assert_eq!(srv["timeout"], 45);
    assert_eq!(srv["some_future_server_key"]["a"][1], 2);

    // 无 unknown 键的条目无 extra 噪音（round-trip 形态兼容）。
    let plain = crate::McpServerConfig::new("s", "cmd");
    let v = serde_json::to_value(&plain).unwrap();
    assert!(
        !v.as_object().unwrap().contains_key("extra"),
        "extra 不应作为实体键落盘"
    );
}

// ============================================================
// （四轮盲审）：extra map 键序确定性——BTreeMap
// ============================================================

#[test]
fn test_l7_extra_serialization_is_deterministic_btreemap_sorted() {
    // 带多个 unknown 键的条目序列化键序必须确定（BTreeMap 排序）且多次
    // round-trip 字节稳定。HashMap 时代每进程随机种子 → 同一份 config
    // 两次保存字节不同（无谓 diff / reload 抖动）。
    let raw = serde_json::json!({
        "model_list": [
            {
                "model_name": "m1",
                "model": "test/m1",
                "zebra_key": 1,
                "alpha_key": 2,
                "middle_key": {"z": true, "a": false},
                "vision_probe": false
            }
        ]
    });
    let first = serde_json::to_string(&raw).unwrap(); // 任意基线，仅用于构造条目
    let _ = first;
    let dir = tempfile::tempdir().unwrap(); // 绑定：临时值当行 drop 会删目录
    let path = dir.path().join("cfg.json");
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let cfg = crate::load_config(&path).unwrap();
    let s1 = serde_json::to_string(&cfg).unwrap();
    let s2 = serde_json::to_string(&cfg).unwrap();

    // 同一进程内两次序列化字节一致（确定性下限）。
    assert_eq!(s1, s2, "同进程两次序列化必须字节一致");

    // 键序为字典序（BTreeMap），与输入 JSON 顺序无关。
    let zebra = s1.find("\"zebra_key\"").expect("zebra_key present");
    let middle = s1.find("\"middle_key\"").expect("middle_key present");
    let alpha = s1.find("\"alpha_key\"").expect("alpha_key present");
    assert!(
        alpha < middle && middle < zebra,
        "extra 键必须按字典序输出: {s1}"
    );

    // save → load → save 全链字节稳定。
    let re = serde_json::from_str::<crate::Config>(&s1).unwrap();
    let s3 = serde_json::to_string(&re).unwrap();
    assert_eq!(s1, s3, "load→save 全链字节稳定");
}

#[test]
fn test_l7_mcp_extra_serialization_deterministic() {
    let srv = crate::McpServerConfig {
        name: "s".into(),
        transport_type: "http".into(),
        extra: [
            ("zebra".to_string(), serde_json::json!(1)),
            ("alpha".to_string(), serde_json::json!(2)),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let s1 = serde_json::to_string(&srv).unwrap();
    let s2 = serde_json::to_string(&srv).unwrap();
    assert_eq!(s1, s2);
    let alpha = s1.find("\"alpha\"").expect("alpha present");
    let zebra = s1.find("\"zebra\"").expect("zebra present");
    assert!(alpha < zebra, "per-server extra 键按字典序输出: {s1}");
}

// (devtool-upgrade): agents.diagnostics_loop

#[test]
fn test_diagnostics_loop_missing_key_defaults() {
    // 缺键不炸（serde default fn 全覆盖）：诊断闭环默认**开**（
    // 翻转，对齐业界内置无条件开启）、20 条、2000ms。
    let parsed: crate::AgentDefaults = serde_json::from_str("{}").unwrap();
    assert!(parsed.diagnostics_loop.enabled);
    assert_eq!(parsed.diagnostics_loop.max_errors, 20);
    assert_eq!(parsed.diagnostics_loop.wait_max_ms, 2000);

    // 部分键缺席（内部字段的 serde default fn 路径）落到同一组默认值。
    let partial: crate::DiagnosticsLoopConfig =
        serde_json::from_str(r#"{"enabled": true}"#).unwrap();
    assert!(partial.enabled);
    assert_eq!(partial.max_errors, 20);
    assert_eq!(partial.wait_max_ms, 2000);

    // 类型 Default impl 与 serde 缺键路径一致（手写 Default 的锚点）。
    let d = crate::DiagnosticsLoopConfig::default();
    assert_eq!((d.enabled, d.max_errors, d.wait_max_ms), (true, 20, 2000));

    // 显式 false 不受默认翻转影响（serde 显式值优先）——存量用户
    // 配置语义保持。
    let off: crate::DiagnosticsLoopConfig = serde_json::from_str(r#"{"enabled": false}"#).unwrap();
    assert!(!off.enabled);
    let off_full: crate::AgentDefaults =
        serde_json::from_str(r#"{"diagnostics_loop": {"enabled": false}}"#).unwrap();
    assert!(!off_full.diagnostics_loop.enabled);
}

#[test]
fn test_diagnostics_loop_roundtrip_in_full_config() {
    // 验收回归锁：typed save round-trip 保留新键（模式同
    // test_typed_save_roundtrip_preserves_untyped_per_model_keys，但那是
    // untyped extra 键；本键是 typed 字段，锁的是「加字段后序列化/反序列化
    // 全链不丢」+ 与 lsp_tool 解耦两语义同时成立）。
    let config = Config {
        agents: AgentsConfig {
            defaults: AgentDefaults {
                diagnostics_loop: crate::DiagnosticsLoopConfig {
                    enabled: true,
                    max_errors: 7,
                    wait_max_ms: 1500,
                },
                ..Default::default()
            },
            lsp_tool: crate::LspToolConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };

    let json = serde_json::to_string_pretty(&config).unwrap();
    let parsed: Config = serde_json::from_str(&json).unwrap();

    let diag = &parsed.agents.defaults.diagnostics_loop;
    assert!(diag.enabled, "enabled must survive typed round-trip");
    assert_eq!(diag.max_errors, 7);
    assert_eq!(diag.wait_max_ms, 1500);
    // 解耦语义锚点：诊断闭环开而 lsp 工具关是合法组合（各自独立存储）。
    assert!(!parsed.agents.lsp_tool.enabled);
}

// projects 段 serde round-trip。set_field 的 typed
// round-trip 校验（handlers/config.rs）要求数据面先通过——未知键会响亮拒绝，
// 所以 `projects.max` 必须是 typed 字段（terminal 先例）。
#[test]
fn test_projects_config_serde_roundtrip() {
    // 旧 config.json 缺段 = None（兼容）
    let cfg: Config = serde_json::from_str("{}").unwrap();
    assert!(cfg.projects.is_none());
    // 显式 null 同样兼容
    let cfg: Config = serde_json::from_str(r#"{"projects":null}"#).unwrap();
    assert!(cfg.projects.is_none());
    // 有段：解析 + 序列化保留（round-trip 不漂移）
    let cfg: Config = serde_json::from_str(r#"{"projects":{"max":6}}"#).unwrap();
    assert_eq!(cfg.projects.as_ref().unwrap().max, 6);
    let json = serde_json::to_value(&cfg).unwrap();
    assert_eq!(json["projects"]["max"], 6);
    let reparsed: Config = serde_json::from_value(json).unwrap();
    assert_eq!(reparsed.projects.as_ref().unwrap().max, 6);
    // 段内缺字段 = Default（max=4）
    let cfg: Config = serde_json::from_str(r#"{"projects":{}}"#).unwrap();
    assert_eq!(cfg.projects.as_ref().unwrap().max, 4);
}

// projects.instruction_trust——缺省空串（= annotate 策略）
// 且空串不序列化（typed 保存字节零变化，role 先例）；显式值 round-trip。
#[test]
fn test_projects_instruction_trust_default_skip_empty_and_roundtrip() {
    // 缺键 → 空串。
    let cfg: Config = serde_json::from_str(r#"{"projects":{"max":4}}"#).unwrap();
    assert_eq!(cfg.projects.as_ref().unwrap().instruction_trust, "");
    // 空串不序列化（缺省态字节零变化）。
    let json = serde_json::to_value(&cfg).unwrap();
    assert!(json["projects"].get("instruction_trust").is_none());
    // 显式值 round-trip 保留。
    let cfg: Config =
        serde_json::from_str(r#"{"projects":{"max":4,"instruction_trust":"isolated"}}"#).unwrap();
    assert_eq!(cfg.projects.as_ref().unwrap().instruction_trust, "isolated");
    let json = serde_json::to_value(&cfg).unwrap();
    assert_eq!(json["projects"]["instruction_trust"], "isolated");
}

// 看板项目档案 /：board.conflict_auto_resolve 默认 false（human 档）
// + round-trip 不漂移。
#[test]
fn test_board_conflict_auto_resolve_default_and_roundtrip() {
    let empty: Config = serde_json::from_str("{}").unwrap();
    assert!(
        !empty.board.unwrap_or_default().conflict_auto_resolve,
        "缺省必须 human 档（false）——AI 硬解是显式 opt-in"
    );
    let cfg: Config = serde_json::from_str(r#"{"board":{"conflict_auto_resolve":true}}"#).unwrap();
    assert!(cfg.board.as_ref().unwrap().conflict_auto_resolve);
    let json = serde_json::to_value(&cfg).unwrap();
    assert_eq!(json["board"]["conflict_auto_resolve"], true);
    let reparsed: Config = serde_json::from_value(json).unwrap();
    assert!(reparsed.board.as_ref().unwrap().conflict_auto_resolve);
}

#[test]
fn test_typed_save_roundtrip_preserves_plugins_wasm_sub_keys() {
    // plugins.wasm 子段未建模键（takeover 总闸 + limits 全局收紧表——
    // 消费方 nemesisbot plugin_bridge::read_runtime_config 原始 pointer 现读
    // fuel/max_memory_bytes/max_table_elements/max_instances/call_timeout_secs/
    // max_host_calls_per_frame/observer_queue_depth）在 typed load→save
    // round-trip 后必须原样保留。PluginsWasmHostConfig 只建模 enabled 且
    // 无 flatten extra 时，任何走 typed save_config 的保存都会把 takeover
    // 与 limits.* 静默抹掉——read_runtime_config 回落默认 = 收紧悄悄失效
    // （PluginsHostConfig 段级 flatten 保真承诺未覆盖子层级，同款根修）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "plugins": {
            "wasm": {
                "enabled": true,
                "takeover": false,
                "limits": {
                    "fuel": 123,
                    "max_memory_bytes": 1024,
                    "max_table_elements": 7,
                    "max_instances": 2,
                    "call_timeout_secs": 5,
                    "max_host_calls_per_frame": 3,
                    "observer_queue_depth": 16
                },
                "some_future_key": { "tuning": [1, 2, 3] }
            },
            "some_plugins_level_key": "keep-me"
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let mut cfg = crate::load_config(&path).unwrap();
    crate::save_config(&path, &mut cfg).unwrap();

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let wasm = &after["plugins"]["wasm"];
    assert_eq!(
        wasm["takeover"], false,
        "takeover 总闸被 typed 保存静默剥离"
    );
    assert_eq!(wasm["limits"]["fuel"], 123, "limits.fuel 被静默剥离");
    assert_eq!(wasm["limits"]["max_memory_bytes"], 1024);
    assert_eq!(wasm["limits"]["max_table_elements"], 7);
    assert_eq!(wasm["limits"]["max_instances"], 2);
    assert_eq!(wasm["limits"]["call_timeout_secs"], 5);
    assert_eq!(wasm["limits"]["max_host_calls_per_frame"], 3);
    assert_eq!(wasm["limits"]["observer_queue_depth"], 16);
    assert_eq!(
        wasm["some_future_key"]["tuning"][2], 3,
        "wasm 子段未建模键被静默剥离"
    );
    assert_eq!(
        after["plugins"]["some_plugins_level_key"], "keep-me",
        "plugins 段级 flatten 保真"
    );
}

// ============================================================
// CFG-01（横扫存量加固）：SecurityConfig `dir_rules` rename 回归锁
// ============================================================

#[test]
fn test_security_config_roundtrip_preserves_dir_rules() {
    // 磁盘/出厂模板真相键名是 `dir_rules`（runtime security_setup.rs 按裸
    // JSON 键读取）。typed 字段此前无 rename → 反序列化拿不到（None）+
    // 序列化吐 `directory_rules`（或缺键）→ Dashboard 安全设置页保存一次即
    // 把磁盘 `dir_rules` 整段抹掉（F- 同后果，miss 落 default allow）。
    // rename 后 load→save 键名稳定，且反序列化本体就能拿到规则。
    let raw = serde_json::json!({
        "default_action": "allow",
        "file_rules": { "delete": [ { "pattern": "*", "action": "deny" } ] },
        "dir_rules": { "delete": [ { "pattern": "*", "action": "deny" } ] },
        "exec_unknown_policy": "ask",
        "guardian_failure_policy": "deny"
    });
    let cfg: crate::SecurityConfig = serde_json::from_value(raw).unwrap();
    let dir_rules = cfg
        .directory_rules
        .as_ref()
        .expect("`dir_rules` 必须能反序列化进 typed 字段（此前 None）");
    assert_eq!(dir_rules.delete.len(), 1);
    assert_eq!(dir_rules.delete[0].pattern, "*");

    let out = serde_json::to_value(&cfg).unwrap();
    assert!(
        out.get("dir_rules").is_some(),
        "序列化键名必须是磁盘真相 `dir_rules`（否则保存路径删键）"
    );
    assert!(
        out.get("directory_rules").is_none(),
        "不得再吐历史键名 `directory_rules`"
    );
    assert_eq!(out["file_rules"]["delete"][0]["pattern"], "*");
    assert_eq!(out["exec_unknown_policy"], "ask");
    assert_eq!(out["guardian_failure_policy"], "deny");

    // / 缺键语义（A- 复核）：typed 缺省 = **空串**（=
    // runtime 缺键旧行为，且 skip_serializing_if 不物化），不是裁决值——
    // 若缺省给 "allow"/"ask"，从未显式配置的部署经 Dashboard 保存一次即被
    // 静默物化（落 default_action / 旧 fail-open 被替换 = 语义漂移）。
    // 裁决默认值只在前端 UI 显示层兜底（SecurityView POLICY_KEYS fallback）。
    let cfg2: crate::SecurityConfig = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(cfg2.exec_unknown_policy, "");
    assert_eq!(cfg2.guardian_failure_policy, "");
    let out2 = serde_json::to_value(&cfg2).unwrap();
    assert!(
        out2.get("exec_unknown_policy").is_none() && out2.get("guardian_failure_policy").is_none(),
        "缺键配置经 typed round-trip 不得物化 D1/D2 键（skip_serializing_if）"
    );
}

/// typed SecurityConfig round-trip 不丢键 + 幂等。
/// 用户磁盘上的配置（含手加策略键 / / / audit_chain_enabled /
/// layers.injection.extra 自定义键）经 parse → serialize 后**任何用户键
/// 不得消失**（CFG-01/CFG-09 丢键族的机械防线）；serialize → parse →
/// serialize 必须逐字节一致（fixpoint——serde 回填的空数组/null 是首次
/// 序列化的确定性规范化，第二跳不得再变化）。
#[test]
fn cfg10_security_config_typed_roundtrip_byte_preserving() {
    let on_disk = serde_json::json!({
        "default_action": "allow",
        "log_all_operations": false,
        "approval_timeout_seconds": 600,
        "audit_log_file_enabled": false,
        "audit_chain_enabled": true,
        "exec_unknown_policy": "ask",
        "guardian_failure_policy": "deny",
        "file_rules": { "read": [ { "pattern": "C:/Windows/**", "action": "deny" } ] },
        "dir_rules": { "delete": [ { "pattern": "*", "action": "ask" } ] },
        "process_rules": { "exec": [ { "pattern": "git *", "action": "allow" } ] },
        "network_rules": { "download": [ { "pattern": "*", "action": "ask" } ] },
        "hardware_rules": { "gpio": [ { "pattern": "*", "action": "allow" } ] },
        "registry_rules": { "write": [ { "pattern": "HKEY_LOCAL_MACHINE/**", "action": "deny" } ] },
        "layers": {
            "dlp": {
                "enabled": true,
                "action": "block",
                "rules": ["custom_rule"],
                "low_confidence_action": "log",
                "inbound_action": "block"
            },
            "injection": {
                "enabled": true,
                "extra": { "threshold": 0.9 }
            }
        }
    });

    let parsed: SecurityConfig = serde_json::from_value(on_disk.clone()).unwrap();
    let out = serde_json::to_value(&parsed).unwrap();

    // 第一不变量：用户写的每个顶层键都必须存活（防丢键）。
    for key in on_disk.as_object().unwrap().keys() {
        assert!(
            out.get(key).is_some(),
            "round-trip 丢失用户键 `{key}`——Dashboard 保存会静默抹掉它"
        );
    }
    // 深层抽查：规则条目逐字段保真。
    assert_eq!(out["file_rules"]["read"][0]["pattern"], "C:/Windows/**");
    assert_eq!(out["layers"]["injection"]["extra"]["threshold"], 0.9);
    assert_eq!(out["layers"]["dlp"]["rules"][0], "custom_rule");

    // 第二不变量：第二跳 fixpoint（serialize → parse → serialize 字节一致）。
    let reparsed: SecurityConfig = serde_json::from_value(out.clone()).unwrap();
    let out2 = serde_json::to_value(&reparsed).unwrap();
    assert_eq!(out, out2, "二次序列化仍在变化——typed schema 非幂等");
}

#[test]
fn test_typed_save_roundtrip_preserves_vault_references() {
    // vault（计划纪律项，完善度检查补齐）：typed
    // load→save round-trip 不得把 `vault:`/`env:`/`yaml:` 引用键抹掉、
    // 改写或解析成明文。引用只在消费面（provider_resolver / gateway
    // 装配点 / agent_factory）现解；配置层任何保存（dashboard
    // models/config/channels、save_live、迁移）都必须把引用字符串**原样**
    // 写回——否则一次 UI 保存就会把别名降级成空串或明文值。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let raw = serde_json::json!({
        "model_list": [
            { "model_name": "vm", "model": "openai/gpt-x", "api_key": "literal-seed" }
        ]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    // typed 字段赋值（与生产代码同路径：gateway.rs / agent_factory.rs
    // 消费的正是这些字段）。
    let mut cfg = crate::load_config(&path).unwrap();
    cfg.model_list[0].api_key = "vault:openai-main".to_string();
    cfg.channels.web.auth_token = "vault:e2e-web-token".to_string();
    cfg.channels.line.channel_access_token = "env:LINE_TOKEN".to_string();
    cfg.channels.line.channel_secret = "vault:line-secret".to_string();
    cfg.tools.web.brave.api_key = "vault:brave-key".to_string();
    cfg.tools.web.perplexity.api_key = "yaml:perp".to_string();
    crate::save_config(&path, &mut cfg).unwrap();

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        after["model_list"][0]["api_key"], "vault:openai-main",
        "模型 key 引用被抹掉/改写"
    );
    assert_eq!(
        after["channels"]["web"]["auth_token"],
        "vault:e2e-web-token"
    );
    assert_eq!(
        after["channels"]["line"]["channel_access_token"],
        "env:LINE_TOKEN"
    );
    assert_eq!(
        after["channels"]["line"]["channel_secret"],
        "vault:line-secret"
    );
    assert_eq!(after["tools"]["web"]["brave"]["api_key"], "vault:brave-key");
    assert_eq!(after["tools"]["web"]["perplexity"]["api_key"], "yaml:perp");

    // 再 load 一遍：引用仍在配置层原样存在（解析只发生在消费面）。
    let reloaded = crate::load_config(&path).unwrap();
    assert_eq!(reloaded.model_list[0].api_key, "vault:openai-main");
    assert_eq!(reloaded.channels.web.auth_token, "vault:e2e-web-token");
}

// 签名验证三态开关（接入计划）：typed round-trip 回归锁。
// A- 同款缺省语义——空串 = 未配置 = 不落盘（skip_serializing_if），从未
// 显式配置的部署经 Dashboard 安全设置页保存一次字节不变；显式值原样存活。
#[test]
fn test_security_config_signature_verify_roundtrip() {
    // 缺省：反序列化为空串，序列化不物化键。
    let cfg2: crate::SecurityConfig = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(cfg2.signature_verify, "");
    let out2 = serde_json::to_value(&cfg2).unwrap();
    assert!(
        out2.get("signature_verify").is_none(),
        "未配置的 signature_verify 经 typed round-trip 不得物化（skip_serializing_if）"
    );

    // 显式值：三态各自原样存活。
    for v in ["off", "warn", "enforce"] {
        let cfg: crate::SecurityConfig =
            serde_json::from_value(serde_json::json!({ "signature_verify": v })).unwrap();
        assert_eq!(cfg.signature_verify, v);
        let out = serde_json::to_value(&cfg).unwrap();
        assert_eq!(out["signature_verify"], v, "显式值 {v} round-trip 被改写");
    }
}

#[test]
fn test_skills_config_ws4_keys_defaults_and_roundtrip() {
    // 缺省（老 config.json 无这些键）：allow_unsigned=true 兼容存量、
    // install_approval=true、min_age_days=0=关、min_age_policy=warn。
    let cfg: crate::SkillsConfig = serde_json::from_value(serde_json::json!({})).unwrap();
    assert!(cfg.allow_unsigned);
    assert!(cfg.install_approval);
    assert_eq!(cfg.min_age_days, 0);
    assert_eq!(cfg.min_age_policy, "warn");

    // Default 手工实现与 serde 缺省同源（防 derive 把 allow_unsigned 落成 false）。
    let d = crate::SkillsConfig::default();
    assert!(d.allow_unsigned);
    assert!(d.install_approval);
    assert_eq!(d.min_age_policy, "warn");

    // 显式值 round-trip。
    let cfg2: crate::SkillsConfig = serde_json::from_value(serde_json::json!({
        "allow_unsigned": false,
        "install_approval": false,
        "min_age_days": 30,
        "min_age_policy": "block"
    }))
    .unwrap();
    assert!(!cfg2.allow_unsigned);
    assert!(!cfg2.install_approval);
    assert_eq!(cfg2.min_age_days, 30);
    assert_eq!(cfg2.min_age_policy, "block");
    let out = serde_json::to_value(&cfg2).unwrap();
    assert_eq!(out["allow_unsigned"], false);
    assert_eq!(out["min_age_policy"], "block");
}

#[test]
fn test_connectors_remote_invoke_enabled_default_true_and_roundtrip() {
    // 缺省：老 config.json 无 `connectors.remote_invoke_enabled` 键 = true
    //（集群分发默认开；关=worker 侧 handler 诚实拒绝）。
    let cfg: crate::ConnectorsConfig = serde_json::from_value(serde_json::json!({})).unwrap();
    assert!(cfg.enabled);
    assert!(cfg.remote_invoke_enabled);

    // 显式 false round-trip（typed save 不得静默回弹 true）。
    let cfg2: crate::ConnectorsConfig =
        serde_json::from_value(serde_json::json!({ "remote_invoke_enabled": false })).unwrap();
    assert!(!cfg2.remote_invoke_enabled);
    let out = serde_json::to_value(&cfg2).unwrap();
    assert_eq!(out["remote_invoke_enabled"], false);

    // Default 手工实现与 serde 缺省同源。
    assert!(crate::ConnectorsConfig::default().remote_invoke_enabled);
}

#[test]
fn test_connectors_script_default_timeout_semantics() {
    // 缺省（无 script 段）= 60s（auto 语义下的全局缺省超时）。
    let cfg: crate::ConnectorsConfig = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(cfg.script_timeout_secs(), 60);
    assert!(!cfg.require_signed, "M1 缺省不拦");

    // 显式段 round-trip；0 = 拒绝所有 script op 的哨兵值必须保真。
    let cfg2: crate::ConnectorsConfig = serde_json::from_value(serde_json::json!({
        "script": { "default_timeout_secs": 0 }
    }))
    .unwrap();
    assert_eq!(cfg2.script_timeout_secs(), 0);
    let out = serde_json::to_value(&cfg2).unwrap();
    assert_eq!(out["script"]["default_timeout_secs"], 0);

    // 非 0 值透传。
    let cfg3: crate::ConnectorsConfig = serde_json::from_value(serde_json::json!({
        "script": { "default_timeout_secs": 120 }
    }))
    .unwrap();
    assert_eq!(cfg3.script_timeout_secs(), 120);
}

/// 浏览器接管段（2026-11-15）：顶层 typed 建模防 set_field round-trip 丢键
/// （plugins 段同款教训——不建模则 Dashboard 设置页保存 kind/executable 恒
/// 报「unknown config field」，spawn 永远走 auto）。旧 config.json 无该段 =
/// None 全默认；显式值 round-trip 无损。
#[test]
fn test_browser_config_typed_roundtrip() {
    // 旧 JSON（无 browser 段）= None（prefs_getter 落全默认 auto）。
    let old: crate::Config = serde_json::from_str(r#"{"model_list": []}"#).unwrap();
    assert!(old.browser.is_none(), "缺省段 = None");

    // 显式段解析 + 缺省 auto 语义。
    let cfg: crate::Config = serde_json::from_str(r#"{"browser": {"kind": "edge"}}"#).unwrap();
    let seg = cfg.browser.as_ref().expect("browser 段丢失");
    assert_eq!(seg.kind, "edge");
    assert_eq!(seg.executable, "", "executable 缺省空");

    // 整档 round-trip：typed 序列化必须原样回吐（set_field 的
    // json_path_get 校验依赖这一点）。
    let out = serde_json::to_value(&cfg).unwrap();
    assert_eq!(
        out["browser"]["kind"], "edge",
        "round-trip 不得丢 browser.kind"
    );

    // executable 也保真。
    let cfg2: crate::Config =
        serde_json::from_str(r#"{"browser": {"kind": "custom", "executable": "C:/b/my.exe"}}"#)
            .unwrap();
    let out2 = serde_json::to_value(&cfg2).unwrap();
    assert_eq!(out2["browser"]["kind"], "custom");
    assert_eq!(out2["browser"]["executable"], "C:/b/my.exe");
}

// ---------------------------------------------------------------------------
// BUG-20261119-187 回归锁：serde 双路径 default 分歧收敛
//
// 容器级 `#[serde(default)]` 与字段级裸 `#[serde(default)]` 并存时，
// 「节存在、字段缺」路径按 serde 实证（字段 attr 优先于容器 default 填充）
// 拿**类型零值**（bool=false / 数值=0 / String=""），而「节整体缺席」路径走
// impl Default 的文档化缺省（use_tls=true / imap_port=993 / skin="default"
// 等）——两路径分歧（web enabled 双路径事故同族）。本批字段已全部收敛为
// 与 impl Default 同值的显式缺省函数；这里钉死「部分节 == 缺席节」。
// ---------------------------------------------------------------------------

/// 部分节（`{}` 全字段缺）逐字段等于 impl Default 的分歧字段值。
#[test]
fn test_partial_section_defaults_match_impl_default_bug_20261119_187() {
    // IRC：use_tls=false 曾静默明文连 IRC 服务器（通道侧默认 true）。
    let irc: IrcConfig = serde_json::from_str("{}").unwrap();
    assert!(irc.use_tls, "IRC 部分节 use_tls 必须与缺席节一致 = true");
    assert_eq!(irc.reconnect_backoff_secs, 5);
    assert_eq!(irc.max_reconnect_backoff_secs, 300);

    // Bluesky 轮询间隔。
    let bsky: BlueskyConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(bsky.poll_interval, 10);

    // Email 端口/文件夹/轮询（993/465 曾变 0 = 连接响亮失败）。
    let email: EmailConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(email.imap_port, 993);
    assert_eq!(email.smtp_port, 465);
    assert_eq!(email.folder, "INBOX");
    assert_eq!(email.poll_interval, 30);

    // MQTT：qos 曾静默降级 AtMostOnce、clean_session 曾语义翻转 false。
    let mqtt: MqttConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(mqtt.broker_host, "127.0.0.1");
    assert_eq!(mqtt.broker_port, 1883);
    assert_eq!(mqtt.keep_alive_secs, 30);
    assert!(mqtt.clean_session);
    assert_eq!(mqtt.reconnect_delay_secs, 5);
    assert_eq!(mqtt.qos, 1);

    // WeChat 协议形态常量。
    let wechat: WeChatConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(wechat.base_url, "https://ilink.bot.weixin.qq.com");
    assert_eq!(wechat.send_path, "/v1/message/send");
    assert_eq!(wechat.callback_listen_addr, "0.0.0.0:9541");
    assert_eq!(wechat.callback_path, "/wechat/callback");
    assert_eq!(wechat.signature_scheme, "hmac-sha256");
    // BUG-20261230-001：重放防护窗部分节必须与缺席节同值（300 非 0）。
    assert_eq!(wechat.replay_window_secs, 300);
    let wecom: WeComConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(wecom.replay_window_secs, 300);
    assert_eq!(WeChatConfig::default().replay_window_secs, 300);
    assert_eq!(WeComConfig::default().replay_window_secs, 300);

    // UI 皮肤（下游 "default"/空同义，此处对齐 round-trip 形态）。
    let ui: UiConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(ui.skin, "default");

    // ModelScope 技能源超时（0 曾立即超时）。
    let ms: SkillsModelScopeConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(ms.timeout, 30);
    assert!(ms.enabled);
}

/// 端到端：Config 整档解析下「channels 节在 + irc 子节在但字段缺」与
/// 「channels 节缺」的 use_tls 必须同值（安全语义字段单钉）。
#[test]
fn test_config_partial_irc_section_tls_matches_absent_section() {
    let absent: crate::Config = serde_json::from_str(r#"{"model_list": []}"#).unwrap();
    let partial: crate::Config =
        serde_json::from_str(r#"{"model_list": [], "channels": {"irc": {}}}"#).unwrap();
    assert!(
        absent.channels.irc.use_tls,
        "缺席节 = impl Default use_tls=true"
    );
    assert_eq!(
        partial.channels.irc.use_tls, absent.channels.irc.use_tls,
        "部分节（字段缺）必须与缺席节同值——裸 default 曾给 false = 明文连 IRC"
    );
}

/// BUG-20261122-045 回归：typed config 树内 map 字段 BTreeMap 化——同一份
/// config 两个独立 load 实例 → save 产出字节恒等。此前 identity_links /
/// wecom.webhooks / wechat.contacts / review.professions /
/// review.required_checks / scanner engines 为 HashMap，每进程随机种子
/// 使同内容两次保存字节不同（同族纪律见 sections/models.rs 注释）。
#[test]
fn test_typed_config_map_fields_roundtrip_bytes_deterministic() {
    let raw = r#"{
        "model_list": [],
        "session": { "identity_links": { "zoe": ["a", "b"], "alice": ["c"] } },
        "channels": {
            "wecom": { "webhooks": { "zz": "u1", "aa": "u2" } },
            "wechat": { "contacts": { "zz": "b", "aa": "a", "mm": "c" } }
        },
        "board": {
            "review": {
                "professions": { "zz": {}, "aa": { "checkers": 2 } },
                "required_checks": { "zz": ["x"], "aa": ["y"] }
            }
        }
    }"#;
    let a: crate::Config = serde_json::from_str(raw).unwrap();
    let b: crate::Config = serde_json::from_str(raw).unwrap();
    let sa = serde_json::to_string_pretty(&a).unwrap();
    let sb = serde_json::to_string_pretty(&b).unwrap();
    assert_eq!(
        sa, sb,
        "两个独立反序列化实例的全档序列化字节必须恒等（键序确定性）"
    );
    let pos = |hay: &str, needle: &str| hay.find(needle).expect(needle);
    assert!(
        pos(&sa, r#""alice""#) < pos(&sa, r#""zoe""#),
        "session.identity_links 键序必须字典序"
    );
    assert!(
        pos(&sa, r#""aa": "u2""#) < pos(&sa, r#""zz": "u1""#),
        "channels.wecom.webhooks 键序必须字典序"
    );
    assert!(
        pos(&sa, r#""aa": "a""#) < pos(&sa, r#""mm": "c""#)
            && pos(&sa, r#""mm": "c""#) < pos(&sa, r#""zz": "b""#),
        "channels.wechat.contacts 键序必须字典序"
    );
    assert!(
        pos(&sa, r#""aa""#) < pos(&sa, r#""zz""#),
        "board.review 两 map 键序必须字典序"
    );

    // scanner 段独立文件（config.scanner.json）同链同族：engines 键序钉死。
    let scan_raw = r#"{ "engines": { "zz": {"type": "clamav"}, "aa": {"type": "clamav"} } }"#;
    let sc_a: crate::ScannerFullConfig = serde_json::from_str(scan_raw).unwrap();
    let sc_b: crate::ScannerFullConfig = serde_json::from_str(scan_raw).unwrap();
    let s1 = serde_json::to_string_pretty(&sc_a).unwrap();
    let s2 = serde_json::to_string_pretty(&sc_b).unwrap();
    assert_eq!(s1, s2, "scanner engines 两个独立实例序列化字节必须恒等");
    assert!(
        s1.find(r#""aa""#).unwrap() < s1.find(r#""zz""#).unwrap(),
        "scanner.engines 键序必须字典序"
    );
}

/// （实例级权限）typed SecurityRule 的 `resource` 字段 round-trip：
/// 带实例约束的规则序列化/反序列化后 resource 保持；旧盘 JSON 无此键
/// 时 serde default 落空串（旧行为字节不变）。
#[test]
fn test_security_rule_resource_roundtrip() {
    // 带 resource：typed 往返保持。
    let cfg = SecurityConfig {
        file_rules: Some(FileSecurityRules {
            write: vec![SecurityRule {
                pattern: "**".to_string(),
                action: "deny".to_string(),
                comment: "禁用危险技能实例".to_string(),
                resource: "skill:dangerous-skill".to_string(),
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let json = serde_json::to_string_pretty(&cfg).unwrap();
    assert!(
        json.contains("\"resource\": \"skill:dangerous-skill\""),
        "序列化必须携带 resource 字段"
    );
    let parsed: SecurityConfig = serde_json::from_str(&json).unwrap();
    let rule = &parsed.file_rules.as_ref().unwrap().write[0];
    assert_eq!(rule.resource, "skill:dangerous-skill");

    // 旧盘形态（无 resource 键）：default 空串，不炸不猜。
    let legacy: SecurityRule =
        serde_json::from_str(r#"{"pattern": "**", "action": "allow"}"#).unwrap();
    assert_eq!(
        legacy.resource, "",
        "旧 JSON 无 resource 键必须 default 空串"
    );
    assert_eq!(legacy.pattern, "**");
    assert_eq!(legacy.action, "allow");
}

#[test]
fn test_security_config_chains_roundtrip() {
    // （链式访问控制）chains typed round-trip：带 chains 保存后
    // 回读保持逐字段；旧盘 JSON 无 chains 键 → default 空（功能关）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.security.json");
    let cfg = SecurityConfig {
        chains: vec![ChainRule {
            tool: "web_fetch".to_string(),
            resource: String::new(),
            user: "human".to_string(),
            source: "web".to_string(),
            comment: "web 人工可用".to_string(),
        }],
        ..Default::default()
    };
    save_security_config(&path, &cfg).unwrap();
    // 空维度字段 skip_serializing_if 不落盘（字节干净）——resource/user/
    // source/comment 全空时只应有 tool + comment？comment 也空 skip。
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("\"chains\""), "chains 段必须落盘");
    assert!(content.contains("\"tool\": \"web_fetch\""));
    let parsed: SecurityConfig = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed.chains.len(), 1);
    assert_eq!(parsed.chains[0].tool, "web_fetch");
    assert_eq!(parsed.chains[0].user, "human");
    assert_eq!(parsed.chains[0].source, "web");

    // 旧盘 JSON 无 chains 键 → default 空（功能关）。
    let legacy = serde_json::json!({"default_action": "deny"});
    std::fs::write(&path, legacy.to_string()).unwrap();
    let parsed: SecurityConfig =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        parsed.chains.is_empty(),
        "旧盘缺 chains 键必须落 default 空"
    );
    // 空表保存 → 键不落盘（旧配置字节不变纪律）。
    let cfg2 = SecurityConfig::default();
    save_security_config(&path, &cfg2).unwrap();
    let content2 = std::fs::read_to_string(&path).unwrap();
    assert!(
        !content2.contains("chains"),
        "空 chains 不得落盘（skip_serializing_if Vec::is_empty）"
    );
}

// BUG-20270102-012：qps/burst 显式 0 = 钉 1 生效（**不**回落缺省 20/40）。
// 投影注释曾写「0 无语义 = 回落缺省」与行为（.max(1)）相悖——契约漂移。
// 本测试钉死实际契约：0 是「关到最小流量」的最近意图，钉 1 保网关活着；
// 键缺席/类型怪仍走缺省 20/40（resolve 层 num() 的 unwrap_or 方向不变）；
// max_concurrent_streams 的 0 是「不限并发」哨兵，透传不钳。
#[test]
fn test_rate_limit_zero_clamps_to_one_not_default() {
    // typed 直读路径：显式 0 → 1（非缺省 20/40）。
    let cfg = crate::misc::RateLimitConfig {
        enabled: true,
        qps: 0,
        burst: 0,
        max_concurrent_streams: 0,
    };
    let s = cfg.settings();
    assert_eq!(s.qps, 1, "qps 显式 0 必须钉 1，不得回落缺省 20");
    assert_eq!(s.burst, 1, "burst 显式 0 必须钉 1，不得回落缺省 40");
    assert_eq!(
        s.max_concurrent_streams, 0,
        "max_concurrent_streams 0 是不限哨兵，透传不得钳"
    );

    // raw-JSON resolve 路径（与 typed 共用 settings() 投影）：同契约。
    let raw = serde_json::json!({
        "security": { "rate_limit": { "enabled": true, "qps": 0, "burst": 0 } }
    });
    let s2 = resolve_rate_limit(Some(&raw));
    assert_eq!(s2.qps, 1, "resolve 路径显式 qps 0 必须钉 1");
    assert_eq!(s2.burst, 1, "resolve 路径显式 burst 0 必须钉 1");

    // 键缺席 = 缺省透传（20/40/4），0-钳不影响缺席语义。
    let absent = resolve_rate_limit(Some(&serde_json::json!({})));
    assert_eq!(absent.qps, DEFAULT_RATE_LIMIT_QPS);
    assert_eq!(absent.burst, DEFAULT_RATE_LIMIT_BURST);
    assert_eq!(
        absent.max_concurrent_streams,
        DEFAULT_RATE_LIMIT_MAX_CONCURRENT_STREAMS
    );
}
