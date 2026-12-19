use super::*;

#[test]
fn test_camel_to_snake() {
    assert_eq!(camel_to_snake("apiKey"), "api_key");
    assert_eq!(camel_to_snake("bridgeURL"), "bridge_url");
    assert_eq!(camel_to_snake("maxToolIterations"), "max_tool_iterations");
    assert_eq!(camel_to_snake("already_snake"), "already_snake");
    assert_eq!(camel_to_snake("HTMLParser"), "html_parser");
}

#[test]
fn test_convert_keys_to_snake() {
    let input = serde_json::json!({"apiKey": "test", "nested": {"innerKey": 1}});
    let output = convert_keys_to_snake(&input);
    assert_eq!(output["api_key"], "test");
    assert_eq!(output["nested"]["inner_key"], 1);
}

#[test]
fn test_infer_provider() {
    assert_eq!(infer_provider_from_model("claude-3"), "anthropic");
    assert_eq!(infer_provider_from_model("gpt-4"), "openai");
    assert_eq!(infer_provider_from_model("glm-4"), "zhipu");
    assert_eq!(infer_provider_from_model("unknown"), "");
}

#[test]
fn test_convert_config_basic() {
    let mut data = HashMap::new();
    data.insert(
        "agents".to_string(),
        serde_json::json!({
            "defaults": {"llm": "zhipu/glm-4.7-flash", "max_tokens": 4096}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    assert_eq!(config["agents"]["defaults"]["max_tokens"], 4096);
}

#[test]
fn test_merge_config_models() {
    let mut existing = serde_json::json!({
        "model_list": [{"model_name": "gpt-4", "model": "openai/gpt-4"}],
        "channels": {}
    });
    let incoming = serde_json::json!({
        "model_list": [{"model_name": "claude", "model": "anthropic/claude"}],
        "channels": {}
    });
    merge_config(&mut existing, &incoming);
    let models = existing["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 2);
}

#[test]
fn test_merge_config_no_duplicate() {
    let mut existing = serde_json::json!({
        "model_list": [{"model_name": "gpt-4"}],
        "channels": {}
    });
    let incoming = serde_json::json!({
        "model_list": [{"model_name": "gpt-4"}],
        "channels": {}
    });
    merge_config(&mut existing, &incoming);
    let models = existing["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 1);
}

#[test]
fn test_find_openclaw_config_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let result = find_openclaw_config(dir.path());
    assert!(result.is_err());
}

#[test]
fn test_find_openclaw_config_found() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("openclaw.json"), "{}").unwrap();
    let result = find_openclaw_config(dir.path());
    assert!(result.is_ok());
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_convert_config_with_providers() {
    let mut data = HashMap::new();
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "anthropic": {"api_key": "sk-test", "api_base": "https://api.anthropic.com"},
            "openai": {"api_key": "sk-openai", "api_base": ""}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    let models = config["model_list"].as_array().unwrap();
    assert!(!models.is_empty());
    // Should have at least anthropic and openai models
    assert!(models.iter().any(|m| m["model_name"] == "claude-sonnet-4"));
    assert!(models.iter().any(|m| m["model_name"] == "gpt-4o"));
}

#[test]
fn test_convert_config_unsupported_provider_warning() {
    let mut data = HashMap::new();
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "unknown_provider": {"api_key": "sk-test", "api_base": "https://example.com"}
        }),
    );
    let (_, warnings) = convert_config(&data);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("not supported"));
}

#[test]
fn test_convert_config_unsupported_provider_no_creds_no_warning() {
    let mut data = HashMap::new();
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "unknown_provider": {"api_key": "", "api_base": ""}
        }),
    );
    let (_, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
}

#[test]
fn test_convert_config_with_channels() {
    let mut data = HashMap::new();
    data.insert(
        "channels".to_string(),
        serde_json::json!({
            "telegram": {"enabled": true, "token": "12345"},
            "discord": {"enabled": false}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    assert_eq!(config["channels"]["telegram"]["enabled"], true);
    assert_eq!(config["channels"]["discord"]["enabled"], false);
}

#[test]
fn test_convert_config_unsupported_channel_warning() {
    let mut data = HashMap::new();
    data.insert(
        "channels".to_string(),
        serde_json::json!({
            "slack": {"enabled": true}
        }),
    );
    let (_, warnings) = convert_config(&data);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("not supported"));
}

#[test]
fn test_convert_config_with_gateway() {
    let mut data = HashMap::new();
    data.insert(
        "gateway".to_string(),
        serde_json::json!({
            "host": "127.0.0.1",
            "port": 9090
        }),
    );
    let (config, _) = convert_config(&data);
    assert_eq!(config["gateway"]["host"], "127.0.0.1");
    assert_eq!(config["gateway"]["port"], 9090);
}

#[test]
fn test_convert_config_tools_web_search_brave_migration() {
    let mut data = HashMap::new();
    data.insert(
        "tools".to_string(),
        serde_json::json!({
            "web": {
                "search": {
                    "api_key": "brave-key-123",
                    "max_results": 10
                }
            }
        }),
    );
    let (config, _) = convert_config(&data);
    assert_eq!(config["tools"]["web"]["brave"]["api_key"], "brave-key-123");
    assert_eq!(config["tools"]["web"]["brave"]["enabled"], true);
    assert_eq!(config["tools"]["web"]["brave"]["max_results"], 10);
}

#[test]
fn test_convert_config_tools_web_search_empty_key() {
    let mut data = HashMap::new();
    data.insert(
        "tools".to_string(),
        serde_json::json!({
            "web": {
                "search": {
                    "api_key": "",
                    "max_results": 5
                }
            }
        }),
    );
    let (config, _) = convert_config(&data);
    assert_eq!(config["tools"]["web"]["brave"]["api_key"], "");
    // Empty key should NOT set enabled=true
    assert!(config["tools"]["web"]["brave"].get("enabled").is_none());
}

#[test]
fn test_convert_config_model_field_in_agents() {
    let mut data = HashMap::new();
    data.insert(
        "agents".to_string(),
        serde_json::json!({
            "defaults": {"model": "gpt-4o-mini"}
        }),
    );
    let (config, _) = convert_config(&data);
    let llm = config["agents"]["defaults"]["llm"].as_str().unwrap();
    assert!(llm.contains("openai/gpt-4o-mini"));
}

#[test]
fn test_convert_config_model_field_unknown() {
    let mut data = HashMap::new();
    data.insert(
        "agents".to_string(),
        serde_json::json!({
            "defaults": {"model": "custom-model"}
        }),
    );
    let (config, _) = convert_config(&data);
    let llm = config["agents"]["defaults"]["llm"].as_str().unwrap();
    assert_eq!(llm, "zhipu/custom-model");
}

#[test]
fn test_convert_config_workspace_rewrite() {
    let mut data = HashMap::new();
    data.insert(
        "agents".to_string(),
        serde_json::json!({
            "defaults": {"workspace": "/home/user/.openclaw/workspace"}
        }),
    );
    let (config, _) = convert_config(&data);
    let ws = config["agents"]["defaults"]["workspace"].as_str().unwrap();
    assert!(ws.contains(".nemesisbot"));
    assert!(!ws.contains(".openclaw"));
}

#[test]
fn test_merge_config_channels() {
    let mut existing = serde_json::json!({
        "model_list": [],
        "channels": {
            "telegram": {"enabled": false, "token": "old"}
        }
    });
    let incoming = serde_json::json!({
        "model_list": [],
        "channels": {
            "telegram": {"enabled": true, "token": "new"}
        }
    });
    merge_config(&mut existing, &incoming);
    // Existing has enabled=false, so incoming should replace
    assert_eq!(existing["channels"]["telegram"]["enabled"], true);
}

#[test]
fn test_merge_config_channels_existing_enabled() {
    let mut existing = serde_json::json!({
        "model_list": [],
        "channels": {
            "telegram": {"enabled": true, "token": "old"}
        }
    });
    let incoming = serde_json::json!({
        "model_list": [],
        "channels": {
            "telegram": {"enabled": false, "token": "new"}
        }
    });
    merge_config(&mut existing, &incoming);
    // Existing has enabled=true, should NOT be replaced
    assert_eq!(existing["channels"]["telegram"]["enabled"], true);
}

#[test]
fn test_merge_config_channels_absent_from_existing_inserted() {
    // BUG-20261117-082：incoming 通道在既有配置中缺失 → 插入（与
    // model_list 的 absent-insert 对齐）。旧实现静默丢弃——旧版
    // NemesisBot 配置缺新通道族 / 用户手删过通道段时，re-migrate 把
    // OpenClaw 通道配置无声丢掉且报告迁移成功。修复前此测试在
    // `existing["channels"].get("qq")` 断言处失败（None）。
    let mut existing = serde_json::json!({
        "model_list": [],
        "channels": {
            "telegram": {"enabled": true, "token": "t-existing"}
        }
    });
    let incoming = serde_json::json!({
        "model_list": [],
        "channels": {
            // ① 同名 enabled：既有优先不变
            "telegram": {"enabled": false, "token": "t-incoming"},
            // ③ absent：插入 incoming
            "qq": {"enabled": true, "token": "q-incoming"}
        }
    });
    merge_config(&mut existing, &incoming);
    let channels = existing["channels"].as_object().unwrap();
    // ① 同名 enabled 保留既有
    assert_eq!(channels["telegram"]["token"], "t-existing");
    assert_eq!(channels["telegram"]["enabled"], true);
    // ③ absent → incoming 完整插入
    assert_eq!(channels["qq"]["token"], "q-incoming");
    assert_eq!(channels["qq"]["enabled"], true);
}

#[test]
fn test_merge_config_empty_model_list() {
    let mut existing = serde_json::json!({"model_list": [], "channels": {}});
    let incoming = serde_json::json!({
        "model_list": [{"model_name": "m1"}],
        "channels": {}
    });
    merge_config(&mut existing, &incoming);
    let models = existing["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 1);
}

#[test]
fn test_camel_to_snake_edge_cases() {
    assert_eq!(camel_to_snake(""), "");
    assert_eq!(camel_to_snake("a"), "a");
    assert_eq!(camel_to_snake("A"), "a");
    assert_eq!(camel_to_snake("ABC"), "abc");
    assert_eq!(camel_to_snake("APIKey"), "api_key");
    assert_eq!(camel_to_snake("simpleTest"), "simple_test");
    assert_eq!(camel_to_snake("number1Field"), "number1_field");
}

#[test]
fn test_find_openclaw_config_fallback_config_json() {
    let dir = tempfile::tempdir().unwrap();
    // No openclaw.json, but config.json exists
    std::fs::write(dir.path().join("config.json"), "{}").unwrap();
    let result = find_openclaw_config(dir.path());
    assert!(result.is_ok());
    assert!(result.unwrap().contains("config.json"));
}

#[test]
fn test_find_openclaw_config_prefers_openclaw_json() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("openclaw.json"), "{}").unwrap();
    std::fs::write(dir.path().join("config.json"), "{}").unwrap();
    let result = find_openclaw_config(dir.path());
    assert!(result.is_ok());
    assert!(result.unwrap().contains("openclaw.json"));
}

#[test]
fn test_load_openclaw_config_valid() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("test.json");
    std::fs::write(&config_path, r#"{"apiKey": "test123", "maxTokens": 100}"#).unwrap();
    let result = load_openclaw_config(&config_path);
    assert!(result.is_ok());
    let data = result.unwrap();
    // Keys should be converted to snake_case
    assert!(data.contains_key("api_key"));
    assert!(data.contains_key("max_tokens"));
}

#[test]
fn test_load_openclaw_config_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("bad.json");
    std::fs::write(&config_path, "not json").unwrap();
    let result = load_openclaw_config(&config_path);
    assert!(result.is_err());
}

#[test]
fn test_load_openclaw_config_missing_file() {
    let result = load_openclaw_config(Path::new("/nonexistent/config.json"));
    assert!(result.is_err());
}

#[test]
fn test_infer_provider_additional_models() {
    assert_eq!(infer_provider_from_model("llama-3"), "groq");
    assert_eq!(infer_provider_from_model("gemini-pro"), "gemini");
    assert_eq!(infer_provider_from_model("Claude-3"), "anthropic");
    assert_eq!(infer_provider_from_model("GPT-4"), "openai");
}

#[test]
fn test_convert_config_all_supported_providers() {
    let mut data = HashMap::new();
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "anthropic": {"api_key": "k1", "api_base": ""},
            "openai": {"api_key": "k2", "api_base": ""},
            "openrouter": {"api_key": "k3", "api_base": ""},
            "groq": {"api_key": "k4", "api_base": ""},
            "zhipu": {"api_key": "k5", "api_base": ""},
            "vllm": {"api_key": "", "api_base": "http://localhost:8000"},
            "gemini": {"api_key": "k7", "api_base": ""}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    let models = config["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 7);
}

#[test]
fn test_convert_config_duplicate_provider_not_added() {
    let mut data = HashMap::new();
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "anthropic": {"api_key": "k1", "api_base": ""}
        }),
    );
    // Convert twice with same provider
    let (config1, _) = convert_config(&data);
    let (config2, _) = convert_config(&data);
    // Both should have exactly 1 model entry for anthropic
    assert_eq!(config1["model_list"].as_array().unwrap().len(), 1);
    assert_eq!(config2["model_list"].as_array().unwrap().len(), 1);
}

// ---- Additional coverage tests for 95%+ ----

#[test]
fn test_infer_provider_all_known() {
    assert_eq!(infer_provider_from_model("claude-3-opus"), "anthropic");
    assert_eq!(infer_provider_from_model("gpt-4o"), "openai");
    assert_eq!(infer_provider_from_model("glm-4-plus"), "zhipu");
    assert_eq!(infer_provider_from_model("llama-3"), "groq");
    assert_eq!(infer_provider_from_model("gemini-pro"), "gemini");
    assert_eq!(infer_provider_from_model("unknown-model"), "");
}

#[test]
fn test_convert_keys_to_snake_array() {
    let input = serde_json::json!([{"myKey": 1}, {"otherKey": 2}]);
    let output = convert_keys_to_snake(&input);
    assert!(output.is_array());
    let arr = output.as_array().unwrap();
    assert_eq!(arr[0]["my_key"], 1);
    assert_eq!(arr[1]["other_key"], 2);
}

#[test]
fn test_convert_config_with_channels_v2() {
    let mut data = HashMap::new();
    data.insert(
        "channels".to_string(),
        serde_json::json!({
            "web": {"enabled": true, "host": "0.0.0.0", "port": 8080},
            "telegram": {"enabled": false, "token": ""}
        }),
    );
    let (config, _warnings) = convert_config(&data);
    assert!(config["channels"].is_object());
}

#[test]
fn test_convert_config_with_security() {
    let mut data = HashMap::new();
    data.insert(
        "security".to_string(),
        serde_json::json!({
            "enabled": true,
            "restrict_to_workspace": true
        }),
    );
    let (config, _warnings) = convert_config(&data);
    // convert_config may or may not pass through security key
    // just verify it doesn't panic and returns valid output
    assert!(config.is_object());
}

#[test]
fn test_merge_config_channels_merge() {
    let mut existing = serde_json::json!({
        "model_list": [],
        "channels": {
            "web": {"enabled": true},
            "telegram": {"enabled": false}
        }
    });
    let incoming = serde_json::json!({
        "model_list": [],
        "channels": {"telegram": {"enabled": true, "token": "123"}}
    });
    merge_config(&mut existing, &incoming);
    let channels = existing["channels"].as_object().unwrap();
    // Telegram was disabled in existing, so it gets updated from incoming
    assert_eq!(channels["telegram"]["token"], "123");
}

#[test]
fn test_find_openclaw_config_with_subdir() {
    let dir = tempfile::tempdir().unwrap();
    // The function looks in openclaw_home directly, not in subdirs
    std::fs::write(dir.path().join("config.json"), "{}").unwrap();
    let result = find_openclaw_config(dir.path());
    assert!(result.is_ok());
    assert!(result.unwrap().contains("config.json"));
}

// ============================================================
// 覆盖缺口补测（llvm-cov 指定行：109 / 111-115 / 121 / 129 /
// 170-171 / 180 / 242 / 252-254 / 279 / 297）
//
// 结构性不可达（本文件不试图覆盖，仅记录证据）：
// - 152（providers match 的 `_ => continue`）：SUPPORTED_PROVIDERS 恰好
//   等于 match 的 7 个具名 arm，能走到 match 的 name 必在 7 个之内。
// - 205（`config["channels"].get_mut(name)` 的 None 分支）：默认模板
//   config.channels 已包含 match 支持的全部 7 个通道名。
// - 207（channels match 的 `_ => {}`）：SUPPORTED_CHANNELS 恰好等于
//   match 的 7 个具名 arm。
// - 170（model_list.as_array_mut() 的 None 分支）：convert_config 初始
//   模板固定 `"model_list": []`，且无任何路径会把它改成非数组。
// ============================================================

#[test]
fn test_convert_config_defaults_temperature_and_max_tool_iterations() {
    // 覆盖 109（temperature 赋值）+ 111-115（max_tool_iterations 赋值）
    let mut data = HashMap::new();
    data.insert(
        "agents".to_string(),
        serde_json::json!({
            "defaults": {"temperature": 0.3, "max_tool_iterations": 55}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    assert_eq!(config["agents"]["defaults"]["temperature"], 0.3);
    assert_eq!(config["agents"]["defaults"]["max_tool_iterations"], 55);
}

#[test]
fn test_convert_config_agents_without_defaults_key() {
    // 覆盖 121：agents 存在但没有 defaults 子对象 → 整段跳过，模板值保留
    let mut data = HashMap::new();
    data.insert("agents".to_string(), serde_json::json!({"other": true}));
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    // defaults 保持初始模板值
    assert_eq!(
        config["agents"]["defaults"]["max_tokens"],
        nemesis_types::capability::DEFAULT_MAX_TOKENS,
        "骨架 max_tokens 必须引用出厂单一真相源（BUG-20261120-016：8192 旧值是 d083e51e 已定性的撞顶截断形态）"
    );
    assert_eq!(
        config["agents"]["defaults"]["max_tool_iterations"],
        nemesis_types::capability::DEFAULT_MAX_TOOL_ITERATIONS,
        "骨架 max_tool_iterations 必须引用出厂单一真相源（BUG-20261125-045：旧值 100 在 2026-11-23 拍板缺省 0=不限 后漏同步，迁移装机独享已废除的撞顶暂停形态）"
    );
}

#[test]
fn test_convert_config_skeleton_matches_factory_defaults() {
    // BUG-20261120-016：迁移骨架（fresh-write 路径 = 迁移后整份 config）
    // 必须与出厂缺省收敛同值——onboard（config.default.json）与迁移两条
    // 全新安装路径不得分叉。
    // - security：出厂显式 false（default_config() / 模板一致）；骨架缺段
    //   时消费方 unwrap_or(true) 会给迁移装机开 8 层管线，姿态反转。
    // - mcp：模板显式 true；骨架缺段时消费方 unwrap_or(false) 会给迁移
    //   装机静默关掉 MCP 子系统。
    // - BUG-20261125-045 扩项：max_tool_iterations。016 修复时该键出厂值
    //   仍是 100（2026-11-23 拍板改 0=不限发生在 016 之后），拍板只改了
    //   nemesis-config serde default + 模板，骨架漏同步——本断言把
    //   「骨架 == capability 单一真相源常量」钉死，未来再拍板改缺省时
    //   骨架自动跟随（常量只有一处），不再需要手工三处同步。
    let mut data = HashMap::new();
    data.insert("gateway".to_string(), serde_json::json!({"port": 18790}));
    let (config, _) = convert_config(&data);
    assert_eq!(
        config["agents"]["defaults"]["max_tokens"],
        nemesis_types::capability::DEFAULT_MAX_TOKENS,
        "迁移装机不得独享 8192 撞顶截断"
    );
    assert_eq!(
        config["agents"]["defaults"]["max_tool_iterations"],
        nemesis_types::capability::DEFAULT_MAX_TOOL_ITERATIONS,
        "迁移装机不得独享已废除的撞顶暂停形态（缺省 0=不限）"
    );
    assert_eq!(
        config["security"]["enabled"], false,
        "迁移装机安全姿态必须等于出厂（false），不得因缺段走 unwrap_or(true)"
    );
    assert_eq!(
        config["mcp"]["enabled"], true,
        "MCP 子系统开关必须与出厂模板（true）一致，不得因缺段走 unwrap_or(false)"
    );
    // BUG-20261209-027 扩项：logging 段。缺段时 general.file 走缺席语义
    // （None = 不装文件层）与模板效果面分叉（迁移装机丢 Dashboard 日志
    // 历史文件层）；llm.detail_level 同批缺席漏同步（typed 默认残留 Full，
    // 与出厂精简档裁拍相反）。骨架显式落模板出厂值。
    assert_eq!(
        config["logging"]["llm"]["detail_level"], "truncated",
        "迁移装机 LLM 日志档位必须等于出厂精简档，不得独享 Full"
    );
    assert_eq!(
        config["logging"]["llm"]["enabled"], false,
        "迁移装机 LLM 日志开关必须与出厂模板（false）一致"
    );
    assert_eq!(
        config["logging"]["general"]["file"], "logs/gateway/nemesisbot.log",
        "迁移装机 general 日志文件层必须与出厂模板同值装配，不得因缺段不装文件层"
    );
    assert_eq!(
        config["logging"]["general"]["enable_console"], true,
        "迁移装机 general 控制台层必须与出厂模板同值"
    );
}

#[test]
fn test_convert_config_provider_value_not_an_object() {
    // 覆盖 129：provider 值不是对象 → continue（发生在 SUPPORTED 检查前，
    // 不产生警告）
    let mut data = HashMap::new();
    data.insert(
        "providers".to_string(),
        serde_json::json!({"openai": "not-an-object"}),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    assert!(config["model_list"].as_array().unwrap().is_empty());
}

#[test]
fn test_convert_config_supported_provider_without_credentials() {
    // 覆盖 171：受支持 provider 但 api_key/api_base 均空 → 不入 model_list
    let mut data = HashMap::new();
    data.insert("providers".to_string(), serde_json::json!({"zhipu": {}}));
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    assert!(config["model_list"].as_array().unwrap().is_empty());
}

#[test]
fn test_convert_config_channel_value_not_an_object() {
    // 覆盖 180：channel 值不是对象 → continue（同样在 SUPPORTED 检查前）
    let mut data = HashMap::new();
    data.insert("channels".to_string(), serde_json::json!({"telegram": 3}));
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    // 模板 telegram 保持禁用
    assert_eq!(config["channels"]["telegram"]["enabled"], false);
}

#[test]
fn test_convert_config_search_without_api_key() {
    // 覆盖 242：search 对象存在但没有 api_key → 只迁 max_results，
    // 不设置 brave.enabled
    let mut data = HashMap::new();
    data.insert(
        "tools".to_string(),
        serde_json::json!({"web": {"search": {"max_results": 5}}}),
    );
    let (config, _) = convert_config(&data);
    assert_eq!(config["tools"]["web"]["brave"]["max_results"], 5);
    assert_eq!(config["tools"]["web"]["duck_duck_go"]["max_results"], 5);
    assert!(config["tools"]["web"]["brave"].get("enabled").is_none());
    assert!(config["tools"]["web"]["brave"].get("api_key").is_none());
}

#[test]
fn test_convert_config_search_api_key_without_max_results() {
    // 覆盖 252：search 有 api_key 但没有 max_results → 只迁 api_key/enabled
    let mut data = HashMap::new();
    data.insert(
        "tools".to_string(),
        serde_json::json!({"web": {"search": {"api_key": "my-key"}}}),
    );
    let (config, _) = convert_config(&data);
    assert_eq!(config["tools"]["web"]["brave"]["api_key"], "my-key");
    assert_eq!(config["tools"]["web"]["brave"]["enabled"], true);
    assert!(config["tools"]["web"]["brave"].get("max_results").is_none());
    assert!(config["tools"]["web"].get("duck_duck_go").is_none());
}

#[test]
fn test_convert_config_web_and_tools_missing_search_variants() {
    // 覆盖 253（tools.web 存在但无 search 键）+ 254（tools 存在但无 web 键）
    let mut data = HashMap::new();
    data.insert(
        "tools".to_string(),
        serde_json::json!({"web": {"other": 1}}),
    );
    let (config, _) = convert_config(&data);
    assert!(config.get("tools").is_none());

    let mut data2 = HashMap::new();
    data2.insert("tools".to_string(), serde_json::json!({"other": 1}));
    let (config2, _) = convert_config(&data2);
    assert!(config2.get("tools").is_none());
}

#[test]
fn test_merge_config_existing_without_model_list() {
    // 覆盖 279：existing 没有 model_list 数组 → model_list 合并整段跳过
    // （不补建 model_list 键）
    let mut existing = serde_json::json!({"channels": {}});
    let incoming = serde_json::json!({
        "model_list": [{"model_name": "m"}],
        "channels": {}
    });
    merge_config(&mut existing, &incoming);
    assert!(existing.get("model_list").is_none());
}

#[test]
fn test_merge_config_existing_without_channels() {
    // 覆盖 297：existing 没有 channels 对象 → channels 合并整段跳过，
    // 但 model_list 合并仍生效
    let mut existing = serde_json::json!({"model_list": []});
    let incoming = serde_json::json!({
        "model_list": [{"model_name": "m"}],
        "channels": {"telegram": {"enabled": true}}
    });
    merge_config(&mut existing, &incoming);
    let models = existing["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["model_name"], "m");
    assert!(existing.get("channels").is_none());
}

#[test]
fn test_camel_to_snake_multibyte_prefix_upper_run_at_end_no_panic() {
    // BUG-20261109-031：`i + 1 < s.len()` 是字节长度守卫——含多字节前缀
    // 的 key（`下载URL`：末字符 R 的 i+1=4 < 字节 len 8，但已越字符末尾）
    // 守卫通过而 chars().nth() 返回 None → unwrap panic，migrate 命令
    // 遇用户配置里的中文混合 key 直接崩。修复后 None = 末字符，跳过
    // next 判断（与旧代码 i+1 == len 时跳过的语义一致）。
    // 修复前此测试在 camel_to_snake("下载URL") 处 panic。
    assert_eq!(camel_to_snake("下载URL"), "下载url");
    assert_eq!(camel_to_snake("中AB"), "中ab");
    assert_eq!(camel_to_snake("设置AB"), "设置ab");
}

#[test]
fn test_camel_to_snake_multibyte_upper_run_inside_still_inserts_underscore() {
    // Some 分支行为保持：多字节前缀 + 大写串中段（next 是小写）仍插下划线
    assert_eq!(camel_to_snake("设置ABc"), "设置a_bc");
    // 纯 ASCII 既有断言不受影响（test_camel_to_snake 已覆盖），此处补
    // 尾部大写串收尾形态（原 i+1 == len 分支：无 next，不插下划线）
    assert_eq!(camel_to_snake("bridgeURL"), "bridge_url");
    assert_eq!(camel_to_snake("apiKEY2"), "api_key2");
}

#[test]
fn test_convert_keys_to_snake_chinese_mixed_key_no_panic() {
    // e2e：convert_keys_to_snake 递归套在用户 OpenClaw 配置的每个 JSON
    // key 上——中文混合 key 必须正常转换而非 panic
    let input = serde_json::json!({"下载URL": "https://example.com", "myKey": 1});
    let output = convert_keys_to_snake(&input);
    let obj = output.as_object().unwrap();
    assert!(obj.contains_key("下载url"));
    assert!(obj.contains_key("my_key"));
}

// ============================================================
// BUG-20261202-025 回归：providers→model_list 固定表 vs defaults.model
// 推断 llm 两源拼接失配——provider 匹配时条目与 llm 同源取值。
// ============================================================

#[test]
fn test_convert_config_defaults_model_provider_match_entry_matches_llm() {
    // defaults.model="glm-4.7"（非固定表预设 flash 变体）+ providers.zhipu：
    // llm 推断 = "zhipu/glm-4.7"，条目必须同形态（model 字段恒等 llm，
    // model_name = 裸名），否则 llm 四层查表全不命中 → 静默换模型
    let mut data = HashMap::new();
    data.insert(
        "agents".to_string(),
        serde_json::json!({"defaults": {"model": "glm-4.7"}}),
    );
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "zhipu": {"api_key": "zk-1", "api_base": "https://open.bigmodel.cn/api/paas/v4"}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    let llm = config["agents"]["defaults"]["llm"].as_str().unwrap();
    assert_eq!(llm, "zhipu/glm-4.7");
    let models = config["model_list"].as_array().unwrap();
    let entry = models
        .iter()
        .find(|m| m["model_name"] == "glm-4.7")
        .expect("glm-4.7 entry must exist");
    assert_eq!(entry["model"].as_str().unwrap(), "zhipu/glm-4.7");
    // llm 与条目 model 字段字节恒等（find_model_by_name 精确层第 2 步命中）
    assert_eq!(llm, entry["model"].as_str().unwrap());
}

#[test]
fn test_convert_config_no_defaults_model_keeps_fixed_table() {
    // defaults.model 缺省 → 固定表预设形态保持（向后兼容）
    let mut data = HashMap::new();
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "zhipu": {"api_key": "zk-1", "api_base": "https://open.bigmodel.cn/api/paas/v4"}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    let models = config["model_list"].as_array().unwrap();
    let entry = models
        .iter()
        .find(|m| m["model_name"] == "glm-4.7")
        .unwrap();
    assert_eq!(entry["model"].as_str().unwrap(), "zhipu/glm-4.7-flash");
}

#[test]
fn test_convert_config_defaults_model_partial_match_only_matching_provider() {
    // 双 provider + defaults.model 只匹配 anthropic：匹配条目用推断形态，
    // 不匹配条目维持固定表预设
    let mut data = HashMap::new();
    data.insert(
        "agents".to_string(),
        serde_json::json!({"defaults": {"model": "claude-sonnet-4-5"}}),
    );
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "anthropic": {"api_key": "sk-a", "api_base": "https://api.anthropic.com"},
            "zhipu": {"api_key": "zk-1", "api_base": "https://open.bigmodel.cn/api/paas/v4"}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    let llm = config["agents"]["defaults"]["llm"].as_str().unwrap();
    assert_eq!(llm, "anthropic/claude-sonnet-4-5");
    let models = config["model_list"].as_array().unwrap();
    let anthropic_entry = models
        .iter()
        .find(|m| m["model_name"] == "claude-sonnet-4-5")
        .expect("matched provider entry must use defaults.model");
    assert_eq!(
        anthropic_entry["model"].as_str().unwrap(),
        "anthropic/claude-sonnet-4-5"
    );
    // zhipu 条目不匹配 → 固定表预设
    let zhipu_entry = models
        .iter()
        .find(|m| m["model_name"] == "glm-4.7")
        .unwrap();
    assert_eq!(
        zhipu_entry["model"].as_str().unwrap(),
        "zhipu/glm-4.7-flash"
    );
}

// BUG-20261219-006：defaults.llm 与 defaults.model 双字段并存（OpenClaw
// 跨版本升级真实形态）时，替换臂取值优先级必须与上方 llm 重写同序
// （llm first、model 兜底）——旧实现替换臂 model-first，llm 引用与替换出
// 的条目分家。
#[test]
fn test_convert_config_llm_and_model_both_present_llm_wins_consistently() {
    // llm="anthropic/claude-opus-4-5" + 遗留 model="glm-4.7"：重写臂取 llm
    // 原样，替换臂必须同源替换 anthropic 条目——否则条目保持 sonnet 预设，
    // llm 六层查表全不命中 → 首启静默换模型
    let mut data = HashMap::new();
    data.insert(
        "agents".to_string(),
        serde_json::json!({"defaults": {
            "llm": "anthropic/claude-opus-4-5",
            "model": "glm-4.7"
        }}),
    );
    data.insert(
        "providers".to_string(),
        serde_json::json!({
            "anthropic": {"api_key": "sk-a", "api_base": "https://api.anthropic.com"},
            "zhipu": {"api_key": "zk-1", "api_base": "https://open.bigmodel.cn/api/paas/v4"}
        }),
    );
    let (config, warnings) = convert_config(&data);
    assert!(warnings.is_empty());
    let llm = config["agents"]["defaults"]["llm"].as_str().unwrap();
    assert_eq!(llm, "anthropic/claude-opus-4-5");
    let models = config["model_list"].as_array().unwrap();
    // llm 命中的 anthropic 条目与 llm 同源取值（查表精确层直接命中）
    let anthropic_entry = models
        .iter()
        .find(|m| m["model_name"] == "claude-opus-4-5")
        .expect("anthropic entry must be substituted from defaults.llm");
    assert_eq!(
        anthropic_entry["model"].as_str().unwrap(),
        "anthropic/claude-opus-4-5"
    );
    assert_eq!(llm, anthropic_entry["model"].as_str().unwrap());
    // zhipu 条目：effective_provider=anthropic 不匹配 → 固定表预设不被替换
    let zhipu_entry = models
        .iter()
        .find(|m| m["model_name"] == "glm-4.7")
        .unwrap();
    assert_eq!(
        zhipu_entry["model"].as_str().unwrap(),
        "zhipu/glm-4.7-flash"
    );
}

// BUG-20261205-038：无 model_name 键的条目（CLI fallback 从 models.yaml
// 生成的 {"model": name} 形态）旧去重双边 .get("model_name") 恒 None——
// None==None 命中让同批条目只活第一条。修复后键=model_name 优先、model
// 回退，无键条目各自按 model 字段去重，不同名全部入列。
#[test]
fn test_merge_config_model_only_entries_not_deduped() {
    let mut existing = serde_json::json!({ "model_list": [] });
    let incoming = serde_json::json!({
        "model_list": [
            {"model": "a"}, {"model": "b"}, {"model": "c"}
        ]
    });
    merge_config(&mut existing, &incoming);
    let models = existing["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 3, "三个不同名无键条目必须全部入列");
}

// BUG-20261205-040：maixcam port=18790（OpenClaw 旧默认）与 gateway 出厂
// 18790 撞号——骨架特意落 8888，回填循环不得把旧默认盖回；其余 port
// 尊重 incoming。
#[test]
fn test_convert_config_maixcam_old_default_port_replaced() {
    let data = serde_json::from_value::<HashMap<String, Value>>(serde_json::json!({
        "channels": {
            "maixcam": {"enabled": true, "host": "1.2.3.4", "port": 18790}
        }
    }))
    .unwrap();
    let (config, warnings) = convert_config(&data);
    assert_eq!(
        config["channels"]["maixcam"]["port"].as_i64(),
        Some(8888),
        "旧默认 18790 必须被骨架值 8888 替换"
    );
    assert_eq!(
        config["channels"]["maixcam"]["host"].as_str(),
        Some("1.2.3.4"),
        "非撞号字段照常回填"
    );
    assert!(
        warnings.iter().any(|w| w.contains("18790")),
        "必须留警告: {:?}",
        warnings
    );

    // 用户真显式改过的 port（非 18790）尊重 incoming。
    let data2 = serde_json::from_value::<HashMap<String, Value>>(serde_json::json!({
        "channels": {"maixcam": {"enabled": true, "port": 9000}}
    }))
    .unwrap();
    let (config2, _) = convert_config(&data2);
    assert_eq!(config2["channels"]["maixcam"]["port"].as_i64(), Some(9000));
}

// BUG-20261205-041：defaults.llm 形态同源对齐（025 的横向漏修位点）——
// OpenClaw 上游 agent-create.ts 真实写 defaults.llm；providers.zhipu 在场
// 时 model_list 条目必须与 llm 同源（bare 名），而非固定表 flash 预设。
#[test]
fn test_convert_config_llm_form_aligned_with_provider_entry() {
    let data = serde_json::from_value::<HashMap<String, Value>>(serde_json::json!({
        "agents": {"defaults": {"llm": "zhipu/glm-4.7"}},
        "providers": {"zhipu": {"api_key": "k1"}}
    }))
    .unwrap();
    let (config, _) = convert_config(&data);
    let models = config["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 1, "zhipu provider 必须产出条目");
    assert_eq!(
        models[0]["model_name"].as_str(),
        Some("glm-4.7"),
        "条目 bare 名必须与 llm 同源（非固定表 glm-4.7-flash 预设）"
    );
    assert_eq!(models[0]["model"].as_str(), Some("zhipu/glm-4.7"));

    // 裸名 llm（无 provider/ 前缀）同款对齐。
    let data2 = serde_json::from_value::<HashMap<String, Value>>(serde_json::json!({
        "agents": {"defaults": {"llm": "glm-4.7"}},
        "providers": {"zhipu": {"api_key": "k1"}}
    }))
    .unwrap();
    let (config2, _) = convert_config(&data2);
    let models2 = config2["model_list"].as_array().unwrap();
    assert_eq!(
        models2[0]["model_name"].as_str(),
        Some("glm-4.7"),
        "裸名 llm 经 infer_provider 前缀化后同款对齐"
    );
}
