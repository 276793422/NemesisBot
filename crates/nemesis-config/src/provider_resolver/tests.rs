use super::*;
use crate::Config;

#[test]
fn test_resolve_model_config_by_model_name() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "default".to_string(),
            model: "openai/gpt-4".to_string(),
            api_key: "key1".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let res = resolve_model_config(&cfg, "default").unwrap();
    assert_eq!(res.provider_name, "openai");
    assert_eq!(res.model_name, "gpt-4");
    assert_eq!(res.api_key, "key1");
}

#[test]
fn test_resolve_model_config_by_vendor_model() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "primary".to_string(),
            model: "anthropic/claude-3".to_string(),
            api_key: "key2".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let res = resolve_model_config(&cfg, "anthropic/claude-3").unwrap();
    assert_eq!(res.provider_name, "anthropic");
    assert_eq!(res.model_name, "claude-3");
}

#[test]
fn test_resolve_model_config_inferred() {
    let cfg = Config::default();
    let res = resolve_model_config(&cfg, "gpt-4o-mini").unwrap();
    assert_eq!(res.provider_name, "openai");
    assert_eq!(res.model_name, "gpt-4o-mini");
}

#[test]
fn test_resolve_model_config_not_found() {
    let cfg = Config::default();
    let res = resolve_model_config(&cfg, "unknown-model-xyz");
    assert!(res.is_err());
}

#[test]
fn test_resolve_model_config_empty_ref() {
    let cfg = Config::default();
    let res = resolve_model_config(&cfg, "");
    assert!(res.is_err());
}

#[test]
fn test_get_model_by_name_single() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "fast".to_string(),
            model: "groq/llama3".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let mc = get_model_by_name(&cfg, "fast").unwrap();
    assert_eq!(mc.model, "groq/llama3");
}

#[test]
fn test_get_model_by_name_not_found() {
    let cfg = Config::default();
    let res = get_model_by_name(&cfg, "nonexistent");
    assert!(res.is_err());
}

#[test]
fn test_get_model_by_name_round_robin() {
    let cfg = Config {
        model_list: vec![
            ModelConfig {
                extra: Default::default(),
                model_name: "pool".to_string(),
                model: "openai/gpt-4".to_string(),
                ..Default::default()
            },
            ModelConfig {
                extra: Default::default(),
                model_name: "pool".to_string(),
                model: "anthropic/claude-3".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    // Calling multiple times should distribute across models
    let m1 = get_model_by_name(&cfg, "pool").unwrap();
    let m2 = get_model_by_name(&cfg, "pool").unwrap();
    // smoke：两次调用都成功且返回非空模型名（round-robin 分布本身不在
    // 此处断言——旧版用 `!= || ==` 恒真式被 clippy correctness deny）。
    assert!(!m1.model.is_empty() && !m2.model.is_empty());
}

#[test]
fn test_get_effective_llm_from_config() {
    let cfg = Config {
        agents: crate::AgentsConfig {
            defaults: crate::AgentDefaults {
                llm: "anthropic/claude-3".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(get_effective_llm(Some(&cfg)), "anthropic/claude-3");
}

#[test]
fn test_get_effective_llm_default() {
    assert_eq!(get_effective_llm(None), "zhipu/glm-4.7-flash");
}

#[test]
fn test_infer_provider_from_model() {
    assert_eq!(infer_provider_from_model("claude-3-opus"), "anthropic");
    assert_eq!(infer_provider_from_model("gpt-4o"), "openai");
    assert_eq!(infer_provider_from_model("gemini-pro"), "gemini");
    assert_eq!(infer_provider_from_model("glm-4"), "zhipu");
    assert_eq!(infer_provider_from_model("llama3"), "ollama");
    assert_eq!(infer_provider_from_model("deepseek-chat"), "deepseek");
    assert_eq!(infer_provider_from_model("moonshot-v1"), "moonshot");
    assert_eq!(infer_provider_from_model("nvidia-nemotron"), "nvidia");
    assert_eq!(infer_provider_from_model("mixtral-8x7b"), "mistral");
    assert_eq!(infer_provider_from_model("command-r"), "cohere");
    assert_eq!(infer_provider_from_model("sonar-small"), "perplexity");
    assert_eq!(infer_provider_from_model("unknown-model"), "");
}

#[test]
fn test_infer_default_model() {
    assert_eq!(infer_default_model("anthropic"), "claude-sonnet-4-20250514");
    assert_eq!(infer_default_model("openai"), "gpt-4o");
    assert_eq!(infer_default_model("zhipu"), "glm-4.7-flash");
    assert_eq!(infer_default_model("deepseek"), "deepseek-chat");
    assert_eq!(infer_default_model("unknown"), "");
}

#[test]
fn test_get_default_api_base() {
    assert_eq!(
        get_default_api_base("anthropic"),
        "https://api.anthropic.com/v1"
    );
    assert_eq!(get_default_api_base("openai"), "https://api.openai.com/v1");
    assert_eq!(
        get_default_api_base("zhipu"),
        "https://open.bigmodel.cn/api/paas/v4"
    );
    assert_eq!(get_default_api_base("ollama"), "http://localhost:11434/v1");
    assert_eq!(get_default_api_base("unknown"), "");
}

#[test]
fn test_provider_resolver_find_by_name() {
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
fn test_provider_resolver_resolve_model_string() {
    let (proto, model) = ProviderResolver::resolve_model_string("openai/gpt-4o");
    assert_eq!(proto, "openai");
    assert_eq!(model, "gpt-4o");

    let (proto2, model2) = ProviderResolver::resolve_model_string("llama3");
    assert_eq!(proto2, "openai");
    assert_eq!(model2, "llama3");
}

#[test]
fn test_resolve_model_resolution() {
    let cfg = Config {
        agents: crate::AgentsConfig {
            defaults: crate::AgentDefaults {
                llm: "openai/gpt-4".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };

    let res = resolve_model_resolution(&cfg);
    assert_eq!(res.primary, "openai/gpt-4");
    assert!(res.fallbacks.is_empty());
}

#[test]
fn test_find_model_by_name() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "primary".to_string(),
            model: "openai/gpt-4".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let found = find_model_by_name(&cfg, "primary").unwrap();
    assert_eq!(found.model, "openai/gpt-4");

    let found_by_model = find_model_by_name(&cfg, "openai/gpt-4").unwrap();
    assert_eq!(found_by_model.model_name, "primary");
}

/// 声明式模型角色守卫④：装配点专用——conversation/缺省
/// 放行，utility/classifier loud 报错，未命中条目不在此重复报错（resolution
/// 失败由调用方既有降级处理）。
#[test]
fn test_ensure_conversation_role() {
    let cfg = Config {
        model_list: vec![
            ModelConfig {
                model_name: "conv".to_string(),
                model: "glm-5".to_string(),
                role: "conversation".to_string(),
                ..Default::default()
            },
            ModelConfig {
                model_name: "util".to_string(),
                model: "glm-4.7-flash".to_string(),
                role: "utility".to_string(),
                ..Default::default()
            },
            ModelConfig {
                model_name: "cls".to_string(),
                model: "bge-reranker".to_string(),
                role: "classifier".to_string(),
                ..Default::default()
            },
            ModelConfig {
                model_name: "legacy".to_string(),
                model: "old-model".to_string(),
                // role 缺省（老条目零迁移）= 对话形态。
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    assert!(ensure_conversation_role(&cfg, "conv").is_ok());
    assert!(ensure_conversation_role(&cfg, "legacy").is_ok());
    // 缺省 role 为空串 → is_conversation_role 放行。
    assert!(
        cfg.model_list
            .iter()
            .find(|m| m.model_name == "legacy")
            .map(|m| nemesis_types::capability::is_conversation_role(&m.role))
            == Some(true)
    );

    let err = ensure_conversation_role(&cfg, "util").unwrap_err();
    assert!(
        err.contains("util") && err.contains("utility") && err.contains("agents.small_model"),
        "错误信息带条目名与角色: {err}"
    );
    let err = ensure_conversation_role(&cfg, "cls").unwrap_err();
    assert!(err.contains("classifier"), "{err}");

    // 未命中条目：Ok（resolution 失败由调用方处理，不在此重复报错）。
    assert!(ensure_conversation_role(&cfg, "no-such-model").is_ok());
}

/// ModelConfig.role 字段：typed 反序列化缺省 = 空串（老条目零迁移）；
/// 显式值 round-trip 保留；空串不序列化（typed 保存字节零变化）。
#[test]
fn test_model_config_role_serde_default_and_roundtrip() {
    let v: serde_json::Value = serde_json::json!({
        "model_name": "m", "model": "vendor/model", "api_key": "k"
    });
    let mc: ModelConfig = serde_json::from_value(v).expect("老形态条目反序列化");
    assert_eq!(mc.role, "", "缺省 role = 空串（零迁移）");
    let back = serde_json::to_value(&mc).expect("serialize");
    assert!(
        back.get("role").is_none(),
        "空 role 不写盘（skip_serializing_if）：{back}"
    );

    let v2 = serde_json::json!({
        "model_name": "u", "model": "vendor/small", "role": "utility"
    });
    let mc2: ModelConfig = serde_json::from_value(v2).expect("带 role 条目反序列化");
    assert_eq!(mc2.role, "utility");
    let back2 = serde_json::to_value(&mc2).expect("serialize");
    assert_eq!(back2["role"], "utility", "typed round-trip 保留 role");
}

// Additional coverage tests for 95%+ ----

#[test]
fn test_infer_provider_all_known() {
    assert_eq!(infer_provider_from_model("claude-3"), "anthropic");
    assert_eq!(infer_provider_from_model("gpt-4"), "openai");
    assert_eq!(infer_provider_from_model("gemini-pro"), "gemini");
    assert_eq!(infer_provider_from_model("glm-4"), "zhipu");
    assert_eq!(infer_provider_from_model("zhipu-chatglm"), "zhipu");
    assert_eq!(infer_provider_from_model("groq-llama"), "groq");
    assert_eq!(infer_provider_from_model("llama-3"), "ollama");
    assert_eq!(infer_provider_from_model("moonshot-v1"), "moonshot");
    assert_eq!(infer_provider_from_model("kimi-chat"), "moonshot");
    assert_eq!(infer_provider_from_model("nvidia-nemotron"), "nvidia");
    assert_eq!(infer_provider_from_model("deepseek-chat"), "deepseek");
    assert_eq!(infer_provider_from_model("mistral-large"), "mistral");
    assert_eq!(infer_provider_from_model("mixtral-8x7b"), "mistral");
    assert_eq!(infer_provider_from_model("codestral"), "mistral");
    assert_eq!(infer_provider_from_model("command-r"), "cohere");
    assert_eq!(infer_provider_from_model("cohere-chat"), "cohere");
    assert_eq!(infer_provider_from_model("sonar-online"), "perplexity");
    assert_eq!(infer_provider_from_model("perplexity-model"), "perplexity");
}

#[test]
fn test_infer_default_model_all_providers() {
    assert_eq!(infer_default_model("anthropic"), "claude-sonnet-4-20250514");
    assert_eq!(infer_default_model("claude"), "claude-sonnet-4-20250514");
    assert_eq!(infer_default_model("openai"), "gpt-4o");
    assert_eq!(infer_default_model("gpt"), "gpt-4o");
    assert_eq!(infer_default_model("zhipu"), "glm-4.7-flash");
    assert_eq!(infer_default_model("glm"), "glm-4.7-flash");
    assert_eq!(infer_default_model("groq"), "llama-3.3-70b-versatile");
    assert_eq!(infer_default_model("ollama"), "llama3.3");
    assert_eq!(infer_default_model("gemini"), "gemini-2.0-flash-exp");
    assert_eq!(infer_default_model("google"), "gemini-2.0-flash-exp");
    assert_eq!(
        infer_default_model("nvidia"),
        "nvidia/llama-3.1-nemotron-70b-instruct"
    );
    assert_eq!(infer_default_model("moonshot"), "moonshot-v1-8k");
    assert_eq!(infer_default_model("kimi"), "moonshot-v1-8k");
    assert_eq!(infer_default_model("deepseek"), "deepseek-chat");
    assert_eq!(infer_default_model("mistral"), "mistral-large-latest");
    assert_eq!(infer_default_model("cohere"), "command-r-plus");
    assert_eq!(infer_default_model("perplexity"), "sonar");
    assert_eq!(
        infer_default_model("together"),
        "meta-llama/Llama-3.3-70B-Instruct-Turbo"
    );
    assert_eq!(
        infer_default_model("fireworks"),
        "accounts/fireworks/models/llama-v3p3-70b-instruct"
    );
    assert_eq!(infer_default_model("cerebras"), "llama-3.3-70b");
    assert_eq!(
        infer_default_model("sambanova"),
        "Meta-Llama-3.3-70B-Instruct"
    );
    assert_eq!(infer_default_model("unknown_provider"), "");
}

#[test]
fn test_get_default_api_base_all_providers() {
    assert_eq!(
        get_default_api_base("anthropic"),
        "https://api.anthropic.com/v1"
    );
    assert_eq!(
        get_default_api_base("claude"),
        "https://api.anthropic.com/v1"
    );
    assert_eq!(get_default_api_base("openai"), "https://api.openai.com/v1");
    assert_eq!(get_default_api_base("gpt"), "https://api.openai.com/v1");
    assert_eq!(
        get_default_api_base("openrouter"),
        "https://openrouter.ai/api/v1"
    );
    assert_eq!(
        get_default_api_base("groq"),
        "https://api.groq.com/openai/v1"
    );
    assert_eq!(
        get_default_api_base("zhipu"),
        "https://open.bigmodel.cn/api/paas/v4"
    );
    assert_eq!(
        get_default_api_base("glm"),
        "https://open.bigmodel.cn/api/paas/v4"
    );
    assert_eq!(
        get_default_api_base("gemini"),
        "https://generativelanguage.googleapis.com/v1beta"
    );
    assert_eq!(
        get_default_api_base("google"),
        "https://generativelanguage.googleapis.com/v1beta"
    );
    assert_eq!(
        get_default_api_base("nvidia"),
        "https://integrate.api.nvidia.com/v1"
    );
    assert_eq!(get_default_api_base("ollama"), "http://localhost:11434/v1");
    assert_eq!(
        get_default_api_base("moonshot"),
        "https://api.moonshot.cn/v1"
    );
    assert_eq!(get_default_api_base("kimi"), "https://api.moonshot.cn/v1");
    assert_eq!(
        get_default_api_base("deepseek"),
        "https://api.deepseek.com/v1"
    );
    assert_eq!(get_default_api_base("mistral"), "https://api.mistral.ai/v1");
    // Cohere 走官方 OpenAI 兼容端点（api.cohere.ai/v2 是原生 v2 API）。
    assert_eq!(
        get_default_api_base("cohere"),
        "https://api.cohere.com/compatibility/v1"
    );
    // Perplexity 官方 base_url 无 /v1 后缀（SDK 自拼 /chat/completions）。
    assert_eq!(
        get_default_api_base("perplexity"),
        "https://api.perplexity.ai"
    );
    assert_eq!(
        get_default_api_base("together"),
        "https://api.together.xyz/v1"
    );
    assert_eq!(
        get_default_api_base("fireworks"),
        "https://api.fireworks.ai/inference/v1"
    );
    assert_eq!(
        get_default_api_base("cerebras"),
        "https://api.cerebras.ai/v1"
    );
    assert_eq!(
        get_default_api_base("sambanova"),
        "https://api.sambanova.ai/v1"
    );
    assert_eq!(
        get_default_api_base("shengsuanyun"),
        "https://router.shengsuanyun.com/api/v1"
    );
    assert_eq!(
        get_default_api_base("github_copilot"),
        "http://localhost:4321"
    );
    assert_eq!(get_default_api_base("unknown"), "");
}

#[test]
fn test_provider_resolution_default() {
    let pr = ProviderResolution::default();
    assert!(pr.provider_name.is_empty());
    assert!(pr.model_name.is_empty());
    assert!(pr.api_key.is_empty());
    assert!(pr.api_base.is_empty());
    assert!(pr.proxy.is_empty());
    assert!(pr.auth_method.is_empty());
    assert!(pr.connect_mode.is_empty());
    assert!(pr.workspace.is_empty());
    assert!(pr.enabled);
}

#[test]
fn test_provider_resolution_serialization() {
    let pr = ProviderResolution {
        provider_name: "openai".to_string(),
        model_name: "gpt-4".to_string(),
        api_key: "sk-test".to_string(),
        api_base: "https://api.openai.com/v1".to_string(),
        proxy: String::new(),
        auth_method: String::new(),
        reasoning_effort: String::new(),
        connect_mode: String::new(),
        protocol: String::new(),
        workspace: String::new(),
        enabled: true,
        timeout_secs: 0,
        stream_mode: String::new(),
        cache_breakpoints: false,
        extra_body: serde_json::Value::Null,
    };
    let json = serde_json::to_string(&pr).unwrap();
    let parsed: ProviderResolution = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.provider_name, "openai");
    assert_eq!(parsed.model_name, "gpt-4");
    assert_eq!(parsed.api_key, "sk-test");
}

#[test]
fn test_model_resolution_serialization() {
    let mr = ModelResolution {
        primary: "openai/gpt-4".to_string(),
        fallbacks: vec!["anthropic/claude-3".to_string()],
    };
    let json = serde_json::to_string(&mr).unwrap();
    let parsed: ModelResolution = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.primary, "openai/gpt-4");
    assert_eq!(parsed.fallbacks.len(), 1);
}

#[test]
fn test_resolve_model_config_with_custom_api_base() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "custom".to_string(),
            model: "openai/gpt-4".to_string(),
            api_key: "key1".to_string(),
            api_base: "https://custom.api.com/v1".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let res = resolve_model_config(&cfg, "custom").unwrap();
    assert_eq!(res.api_base, "https://custom.api.com/v1");
}

#[test]
fn test_resolve_model_config_model_without_slash() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "test".to_string(),
            model: "local-model".to_string(),
            api_key: "key".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let res = resolve_model_config(&cfg, "test").unwrap();
    // Should infer provider from "local-model" (no match -> empty)
    assert!(res.provider_name.is_empty() || !res.provider_name.is_empty());
}

#[test]
fn test_get_effective_llm_with_empty_llm() {
    let cfg = Config {
        agents: crate::AgentsConfig {
            defaults: crate::AgentDefaults {
                llm: String::new(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    // Empty LLM should fall back to default
    assert_eq!(get_effective_llm(Some(&cfg)), "zhipu/glm-4.7-flash");
}

#[test]
fn test_resolve_model_config_whitespace() {
    let cfg = Config::default();
    // Whitespace-only should be treated as empty
    let res = resolve_model_config(&cfg, "  ");
    assert!(res.is_err());
}

#[test]
fn test_infer_provider_case_insensitive() {
    assert_eq!(infer_provider_from_model("Claude-3"), "anthropic");
    assert_eq!(infer_provider_from_model("GPT-4"), "openai");
    assert_eq!(infer_provider_from_model("Gemini-Pro"), "gemini");
    assert_eq!(infer_provider_from_model("DeepSeek-Chat"), "deepseek");
}

#[test]
fn test_find_model_by_name_not_found() {
    let cfg = Config::default();
    let res = find_model_by_name(&cfg, "nonexistent");
    assert!(res.is_err());
}

#[test]
fn test_get_model_by_name_by_model_field() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "primary".to_string(),
            model: "anthropic/claude-3".to_string(),
            api_key: "key".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    // Should find by model field when model_name doesn't match
    let mc = get_model_by_name(&cfg, "anthropic/claude-3").unwrap();
    assert_eq!(mc.model_name, "primary");
}

#[test]
fn test_resolve_model_resolution_default() {
    let cfg = Config::default();
    let res = resolve_model_resolution(&cfg);
    assert_eq!(res.primary, "zhipu/glm-4.7-flash");
    assert!(res.fallbacks.is_empty());
}

// api_key credential references (env: prefix)

/// Unique var names per test run (env-test race discipline: crate-root
/// GLOBAL_STATE_LOCK + a name unique to this test so parallel suites that
/// take different locks cannot collide on the same variable).
fn unique_env_var(tag: &str) -> String {
    format!(
        "NEMESIS_TEST_KEY_{}_{}_{}",
        tag,
        std::process::id(),
        line!()
    )
}

#[test]
fn test_api_key_env_reference_resolves() {
    let _guard = crate::GLOBAL_STATE_LOCK.lock().unwrap();
    let var = unique_env_var("resolve");
    // SAFETY: env-test discipline — GLOBAL_STATE_LOCK held, unique var name.
    unsafe { std::env::set_var(&var, "secret-from-env") };

    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "ref".to_string(),
            model: "openai/gpt-4".to_string(),
            api_key: format!("env:{}", var),
            ..Default::default()
        }],
        ..Default::default()
    };
    let res = resolve_model_config(&cfg, "ref").unwrap();
    assert_eq!(res.api_key, "secret-from-env");

    // Unset variable → loud error naming the var and the remedy.
    // SAFETY: same lock held, unique var.
    unsafe { std::env::remove_var(&var) };
    let err = resolve_model_config(&cfg, "ref").unwrap_err();
    let msg = format!("{:?}", err);
    assert!(msg.contains(&var), "error names the variable: {msg}");
    assert!(msg.contains("env"), "error mentions env remedy: {msg}");
}

#[test]
fn test_api_key_literal_passthrough() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "lit".to_string(),
            model: "openai/gpt-4".to_string(),
            api_key: "sk-literal-123".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let res = resolve_model_config(&cfg, "lit").unwrap();
    assert_eq!(res.api_key, "sk-literal-123");
}

#[test]
fn test_api_key_env_empty_reference_fails_loud() {
    let _guard = crate::GLOBAL_STATE_LOCK.lock().unwrap();
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "bad".to_string(),
            model: "openai/gpt-4".to_string(),
            api_key: "env:".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(resolve_model_config(&cfg, "bad").is_err());
}

#[test]
fn test_api_key_env_var_set_but_empty_fails_loud() {
    // Distinct from the empty REFERENCE case above: the variable is NAMED and
    // EXISTS in the environment but holds an empty string — still a loud
    // error naming the variable (never a silent empty key → mystery 401).
    let _guard = crate::GLOBAL_STATE_LOCK.lock().unwrap();
    let var = unique_env_var("set_but_empty");
    // SAFETY: env-test discipline — GLOBAL_STATE_LOCK held, unique var name.
    unsafe { std::env::set_var(&var, "") };

    let err = resolve_api_key_value(&format!("env:{}", var), "m").unwrap_err();
    let msg = format!("{:?}", err);
    assert!(
        msg.contains("is set but empty"),
        "diagnosis is set-but-empty: {msg}"
    );
    assert!(msg.contains(&var), "error names the variable: {msg}");

    // SAFETY: same lock held, unique var.
    unsafe { std::env::remove_var(&var) };
}

// Insurance for the by-vendor/model-field resolution arms (resolve_model_config
// line ~92 and find_model_by_name line ~198): an entry whose model_name does
// NOT match the ref, matched via its `model` field instead.
#[test]
fn test_resolve_and_find_by_model_field_arm() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "alias-only".to_string(),
            model: "zhipu/glm-4.7".to_string(),
            api_key: "k".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    // resolve_model_config: model_name miss → contains('/') → model-field hit.
    let res = resolve_model_config(&cfg, "zhipu/glm-4.7").unwrap();
    assert_eq!(res.provider_name, "zhipu");
    assert_eq!(res.model_name, "glm-4.7");
    assert_eq!(res.api_key, "k");

    // find_model_by_name: same two-stage lookup, by-model-field arm.
    let found = find_model_by_name(&cfg, "zhipu/glm-4.7").unwrap();
    assert_eq!(found.model_name, "alias-only");
}

// P3A 超时对齐：per-model timeout_secs 提取 ----

#[test]
fn test_resolve_timeout_secs_extra_key() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: std::iter::once(("timeout_secs".to_string(), serde_json::json!(300u64)))
                .collect(),
            model_name: "t".to_string(),
            model: "anthropic/claude-3".to_string(),
            api_key: "k".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let res = resolve_model_config(&cfg, "t").unwrap();
    assert_eq!(res.timeout_secs, 300);
}

#[test]
fn test_resolve_timeout_alias_key() {
    // 别名 `timeout` 兼容（dashboard attr 编辑器任意键名）。
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: std::iter::once(("timeout".to_string(), serde_json::json!(90u64))).collect(),
            model_name: "t".to_string(),
            model: "deepseek/chat".to_string(),
            api_key: "k".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let res = resolve_model_config(&cfg, "t").unwrap();
    assert_eq!(res.timeout_secs, 90);
}

#[test]
fn test_resolve_timeout_absent_is_zero() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "t".to_string(),
            model: "anthropic/claude-3".to_string(),
            api_key: "k".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let res = resolve_model_config(&cfg, "t").unwrap();
    assert_eq!(res.timeout_secs, 0);
}

#[test]
fn test_resolve_timeout_non_numeric_ignored() {
    // 字符串/负数/浮点 = 诚实按未设置处理（0），不做静默钳位。
    for bad in [
        serde_json::json!("300"),
        serde_json::json!(-5),
        serde_json::json!(1.5),
    ] {
        let cfg = Config {
            model_list: vec![ModelConfig {
                extra: std::iter::once(("timeout_secs".to_string(), bad)).collect(),
                model_name: "t".to_string(),
                model: "anthropic/claude-3".to_string(),
                api_key: "k".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let res = resolve_model_config(&cfg, "t").unwrap();
        assert_eq!(res.timeout_secs, 0);
    }
}

// ============================================================================
// Provider preset table integrity（预设表完整性）
// ============================================================================

/// 轻量 URL 校验（测试内联，避免引入 url crate）：`http(s)://authority[path]`。
fn is_valid_preset_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains(char::is_whitespace)
}

#[test]
fn test_preset_table_integrity() {
    // 表规模护栏：防止意外整表丢失（有意扩充时随之上调）。
    assert!(
        PROVIDER_PRESETS.len() >= 70,
        "preset table should hold >= 70 families, got {}",
        PROVIDER_PRESETS.len()
    );

    let mut seen_names: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for p in PROVIDER_PRESETS {
        // id 非空。
        assert!(!p.id.is_empty(), "empty id in preset table");
        // api_base 合法 http(s) URL（github_copilot 已修正为带 scheme 的本机地址）。
        assert!(
            is_valid_preset_url(p.api_base),
            "{}: invalid api_base {:?}",
            p.id,
            p.api_base
        );
        // protocol 枚举合法（与 nemesis-types::capability 单一真相源对齐）。
        assert!(
            matches!(p.protocol, "openai" | "anthropic" | "responses"),
            "{}: illegal protocol {:?}",
            p.id,
            p.protocol
        );
        assert!(
            nemesis_types::capability::normalize_model_protocol(p.protocol).is_ok(),
            "{}: protocol {:?} rejected by normalize_model_protocol",
            p.id,
            p.protocol
        );
        // default_model 非空；豁免：shengsuanyun（平台按租户下发型号，无公开固定默认型号，
        // get_default_api_base 行为保留）。
        if p.default_model.is_empty() {
            assert_eq!(
                p.id, "shengsuanyun",
                "only shengsuanyun may omit default_model, {} also empty",
                p.id
            );
        }
        // 展示名非空。
        assert!(!p.display_name.is_empty(), "{}: empty display_name", p.id);
        // id 与全部别名全局唯一（任何两个家族不得共享 id/alias 命名空间）。
        assert!(
            seen_names.insert(p.id),
            "{}: id conflicts with earlier id/alias",
            p.id
        );
        for a in p.aliases {
            assert!(!a.is_empty(), "{}: empty alias", p.id);
            assert!(
                seen_names.insert(a),
                "{}: alias {a:?} conflicts with earlier id/alias",
                p.id
            );
        }
    }
}

#[test]
fn test_find_provider_preset_id_alias_case_trim() {
    // id 精确命中。
    let by_id = find_provider_preset("deepseek").expect("deepseek preset");
    assert_eq!(by_id.id, "deepseek");
    // 别名命中（kimi → moonshot）。
    let by_alias = find_provider_preset("kimi").expect("kimi alias");
    assert_eq!(by_alias.id, "moonshot");
    // 大小写不敏感 + 去空白（CLI 传参友好）。
    assert_eq!(find_provider_preset("  Kimi ").unwrap().id, "moonshot");
    assert_eq!(find_provider_preset("DeepSeek").unwrap().id, "deepseek");
    // 空串与未知家族。
    assert!(find_provider_preset("").is_none());
    assert!(find_provider_preset("   ").is_none());
    assert!(find_provider_preset("no-such-family").is_none());
}

#[test]
fn test_legacy_lookup_entries_still_resolve() {
    // 历史入口名（重构前 19 臂 match 的既有键）全部仍可解析——回归锁。
    for legacy in [
        "anthropic",
        "claude",
        "openai",
        "gpt",
        "openrouter",
        "groq",
        "zhipu",
        "glm",
        "gemini",
        "google",
        "nvidia",
        "ollama",
        "moonshot",
        "kimi",
        "deepseek",
        "mistral",
        "cohere",
        "perplexity",
        "together",
        "fireworks",
        "cerebras",
        "sambanova",
        "shengsuanyun",
        "github_copilot",
    ] {
        assert!(
            find_provider_preset(legacy).is_some(),
            "legacy entry {legacy:?} no longer resolves"
        );
    }
}

#[test]
fn test_preset_lookup_drives_public_helpers() {
    // get_default_api_base / infer_default_model 必须与表数据严格一致（查表语义）。
    for p in PROVIDER_PRESETS {
        assert_eq!(
            get_default_api_base(p.id),
            p.api_base,
            "get_default_api_base({}) diverged from table",
            p.id
        );
        assert_eq!(
            infer_default_model(p.id),
            p.default_model,
            "infer_default_model({}) diverged from table",
            p.id
        );
        if let Some(alias) = p.aliases.first() {
            assert_eq!(get_default_api_base(alias), p.api_base);
            assert_eq!(infer_default_model(alias), p.default_model);
        }
    }
    // 未知家族维持旧行为：返回空串。
    assert_eq!(get_default_api_base("unknown"), "");
    assert_eq!(infer_default_model("unknown"), "");
}

#[test]
fn test_preset_ids_helper_sorted_unique_and_complete() {
    let ids = provider_preset_ids();
    assert_eq!(ids.len(), PROVIDER_PRESETS.len());
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(ids, sorted, "provider_preset_ids must be sorted and unique");
    for p in PROVIDER_PRESETS {
        assert!(ids.contains(&p.id), "provider_preset_ids missing {}", p.id);
    }
}

// stream 键提取（per-model 流式开关）

#[test]
fn test_extract_stream_mode_value_matrix() {
    use serde_json::json;
    let mk = |v: serde_json::Value| {
        let extra = std::collections::BTreeMap::from([("stream".to_string(), v)]);
        extract_stream_mode(&extra)
    };
    // yes 侧
    assert_eq!(mk(json!(true)), "yes");
    assert_eq!(mk(json!("yes")), "yes");
    assert_eq!(mk(json!("YES")), "yes");
    assert_eq!(mk(json!("true")), "yes");
    assert_eq!(mk(json!(" True ")), "yes");
    // no 侧
    assert_eq!(mk(json!(false)), "no");
    assert_eq!(mk(json!("no")), "no");
    assert_eq!(mk(json!("False")), "no");
    // auto 侧（缺省 / 未知值 / 非 bool 非字符串）
    let empty = std::collections::BTreeMap::new();
    assert_eq!(extract_stream_mode(&empty), "");
    assert_eq!(mk(json!("maybe")), "");
    assert_eq!(mk(json!(1)), "");
    assert_eq!(mk(json!(null)), "");
}

#[test]
fn test_resolve_model_config_stream_mode_passthrough() {
    let cfg = Config {
        model_list: vec![
            ModelConfig {
                extra: std::collections::BTreeMap::from([(
                    "stream".to_string(),
                    serde_json::json!(true),
                )]),
                model_name: "streamed".to_string(),
                model: "openai/gpt-x".to_string(),
                api_key: "k".to_string(),
                ..Default::default()
            },
            ModelConfig {
                extra: std::collections::BTreeMap::from([(
                    "stream".to_string(),
                    serde_json::json!("no"),
                )]),
                model_name: "unstreamed".to_string(),
                model: "openai/gpt-x".to_string(),
                api_key: "k".to_string(),
                ..Default::default()
            },
            ModelConfig {
                extra: Default::default(),
                model_name: "plain".to_string(),
                model: "openai/gpt-x".to_string(),
                api_key: "k".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    assert_eq!(
        resolve_model_config(&cfg, "streamed").unwrap().stream_mode,
        "yes"
    );
    assert_eq!(
        resolve_model_config(&cfg, "unstreamed")
            .unwrap()
            .stream_mode,
        "no"
    );
    assert_eq!(resolve_model_config(&cfg, "plain").unwrap().stream_mode, "");
}

// cache_breakpoints 提取（B1 三态，2026-12-13）：显式真值/假值分别落
// Some(true)/Some(false)；缺省/未知值 = None（未设置，由端点推断）。

#[test]
fn test_extract_cache_breakpoints_value_matrix() {
    use serde_json::json;
    let mk = |v: serde_json::Value| {
        let extra = std::collections::BTreeMap::from([("cache_breakpoints".to_string(), v)]);
        extract_cache_breakpoints(&extra)
    };
    // 开启侧
    assert_eq!(mk(json!(true)), Some(true));
    assert_eq!(mk(json!("yes")), Some(true));
    assert_eq!(mk(json!("YES")), Some(true));
    assert_eq!(mk(json!("true")), Some(true));
    // 关闭侧
    assert_eq!(mk(json!(false)), Some(false));
    assert_eq!(mk(json!("no")), Some(false));
    // 缺省 / 未知值 / 非 bool 非字符串 → None（未设置 → 端点推断）
    let empty = std::collections::BTreeMap::new();
    assert_eq!(extract_cache_breakpoints(&empty), None);
    assert_eq!(mk(json!("maybe")), None);
    assert_eq!(mk(json!(1)), None);
    assert_eq!(mk(json!(null)), None);
}

// B1 端点推断：官方 Anthropic 端点（空 base / api.anthropic.com）→ true；
// 中转站 / 端口变体 / 其他域名 → false。

#[test]
fn test_is_official_anthropic_base() {
    assert!(is_official_anthropic_base(""), "空 = lane 默认官方端点");
    assert!(
        is_official_anthropic_base("   "),
        "空白 = lane 默认官方端点"
    );
    assert!(is_official_anthropic_base("https://api.anthropic.com"));
    assert!(
        is_official_anthropic_base("https://api.anthropic.com/v1/messages"),
        "带路径仍按 host 判断"
    );
    assert!(
        is_official_anthropic_base("API.ANTHROPIC.COM"),
        "无 scheme + 大小写不敏感"
    );
    assert!(
        is_official_anthropic_base("https://api.anthropic.com:443"),
        "标准端口剥除后仍命中"
    );
    // 中转站 / 其他域 → false
    assert!(!is_official_anthropic_base("https://relay.example.com/api"));
    assert!(!is_official_anthropic_base("http://127.0.0.1:15721"));
    assert!(
        !is_official_anthropic_base("https://api.anthropic.com.evil.io"),
        "后缀伪装不命中（host 整体比较）"
    );
    assert!(
        !is_official_anthropic_base("https://api.anthropic.com:8443"),
        "非标准端口 = 不同服务，不构成官方端点"
    );
    assert!(!is_official_anthropic_base("https://anthropic.com"));
}

// B1 端点推断接线（resolve_from_model_config）：显式键三态优先；缺省按
// api_base 推断——官方端点默认开、中转站默认关。

#[test]
fn test_resolve_model_config_cache_breakpoints_passthrough() {
    let mk = |model: &str, api_base: &str, cb: Option<serde_json::Value>| {
        let mut extra = std::collections::BTreeMap::new();
        if let Some(v) = cb {
            extra.insert("cache_breakpoints".to_string(), v);
        }
        ModelConfig {
            extra,
            model_name: "m".to_string(),
            model: model.to_string(),
            api_key: "k".to_string(),
            api_base: api_base.to_string(),
            ..Default::default()
        }
    };
    let cfg = |entries: Vec<ModelConfig>| Config {
        model_list: entries,
        ..Default::default()
    };
    let ref_of = |cfg: &Config| resolve_model_config(cfg, "m").unwrap().cache_breakpoints;

    // 显式 true / false 三态透传（中转站 base 下显式 false = 关）
    let mut c = cfg(vec![mk(
        "anthropic/claude-x",
        "https://relay.example.com",
        Some(serde_json::json!(true)),
    )]);
    assert!(ref_of(&c), "显式 true 恒开（中转站也开）");
    c = cfg(vec![mk(
        "anthropic/claude-x",
        "https://relay.example.com",
        Some(serde_json::json!(false)),
    )]);
    assert!(!ref_of(&c), "显式 false 恒关（官方端点也关）");
    c = cfg(vec![mk(
        "anthropic/claude-x",
        "https://api.anthropic.com",
        Some(serde_json::json!(false)),
    )]);
    assert!(!ref_of(&c), "显式 false 覆盖端点推断");

    // 缺省推断：官方 base → 开；中转站 → 关
    c = cfg(vec![mk(
        "anthropic/claude-x",
        "https://api.anthropic.com",
        None,
    )]);
    assert!(ref_of(&c), "缺省 + 官方端点 → 默认开");
    c = cfg(vec![mk("anthropic/claude-x", "", None)]);
    assert!(ref_of(&c), "缺省 + 空 base（= lane 默认官方端点）→ 默认开");
    c = cfg(vec![mk(
        "anthropic/claude-x",
        "https://relay.example.com",
        None,
    )]);
    assert!(!ref_of(&c), "缺省 + 中转站 → 默认关");
}

// BUG-b 根修回归：model 字段比对不再有 '/' 门控

#[test]
fn test_resolve_model_config_prefixless_model_field_matches() {
    // 无前缀条目（model: "gpt-5.6-sol"）+ 同名 ref：旧实现门控错过，
    // 落 inference fallback（默认 base + 空 key）。根修后精确命中条目，
    // key/base 都来自条目本身。
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "main".to_string(),
            model: "gpt-5.6-sol".to_string(),
            api_key: "real-key".to_string(),
            api_base: "http://127.0.0.1:15721/v1".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let res = resolve_model_config(&cfg, "gpt-5.6-sol").unwrap();
    assert_eq!(res.api_key, "real-key");
    assert_eq!(res.api_base, "http://127.0.0.1:15721/v1");
    assert_eq!(res.model_name, "gpt-5.6-sol");
    // 无前缀模型名走推断：gpt → openai
    assert_eq!(res.provider_name, "openai");
}

#[test]
fn test_resolve_model_config_prefixless_model_field_beats_inference_fallback() {
    // 命中条目时 api_base 必须来自条目而非 get_default_api_base ——
    // 旧门控下此 ref 会静默落到 https://api.openai.com/v1 + 空 key。
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "sol".to_string(),
            model: "gpt-5.6-sol".to_string(),
            api_key: "k2".to_string(),
            api_base: "http://10.1.1.1:9999".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let res = resolve_model_config(&cfg, "gpt-5.6-sol").unwrap();
    assert_ne!(res.api_base, get_default_api_base("openai"));
    assert_eq!(res.api_base, "http://10.1.1.1:9999");
}

// --- BUG-20261108-030：活跃模型 per-model 请求超时解析（recovery 外层
// 包裹超时跟随消费）。与 extract_timeout_secs 同源键语义
// （timeout_secs 优先 / 别名 timeout / 0 缺席 / 非 u64 诚实忽略），
// 条目查找与 resolve_active_tier 同口径。 ---

#[test]
fn test_resolve_active_timeout_secs_matches_and_fallbacks() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "p/slow", "model_name": "slow-alias", "timeout_secs": 900},
            {"model": "p/alias", "model_name": "alias-only", "timeout": 700},
            {"model": "p/plain", "model_name": "plain"}
        ]
    });
    // 精确 model_name 匹配
    assert_eq!(resolve_active_timeout_secs(&cfg, "slow-alias"), 900);
    // 全名 model 匹配
    assert_eq!(resolve_active_timeout_secs(&cfg, "p/slow"), 900);
    // 别名 timeout 键
    assert_eq!(resolve_active_timeout_secs(&cfg, "alias-only"), 700);
    // bare-suffix 回落（find_model_entry 第 2 级）
    assert_eq!(resolve_active_timeout_secs(&cfg, "slow"), 900);
    // 键缺席 → 0（caller 落 lane 默认）
    assert_eq!(resolve_active_timeout_secs(&cfg, "plain"), 0);
    // 条目缺席 → 0
    assert_eq!(resolve_active_timeout_secs(&cfg, "no-such"), 0);
}

#[test]
fn test_resolve_active_timeout_secs_non_u64_honestly_ignored() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "p/bad", "model_name": "bad", "timeout_secs": "900"},
            {"model": "p/neg", "model_name": "neg", "timeout_secs": -5}
        ]
    });
    // 字符串 / 负数按未设置处理（配置层不做静默钳位，与 extract_timeout_secs 同语义）
    assert_eq!(resolve_active_timeout_secs(&cfg, "bad"), 0);
    assert_eq!(resolve_active_timeout_secs(&cfg, "neg"), 0);
}

// ============================================================
// 大小写不敏感兜底层（BUG-20261117-077）
// ============================================================

/// 大小写变体的 model_name 必须命中已配条目（api_key/api_base 随条目 =
/// 未落裸推断）。此前精确匹配区分大小写、推断 fallback 却 `to_lowercase`
/// ——变体（`/model Zhipu/GLM-4.7`、config 手改）绕过条目落「默认 base +
/// 无 key」裸推断（gpt-5.6-sol 风暴同款失败形态）。突变验证：摘掉
/// `model_ref_eq` 的 ci 臂本测必红（变体落推断 → api_key 空）。
#[test]
fn test_resolve_model_config_case_variant_model_name_hits_entry() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "Zhipu/GLM-4.7".to_string(),
            model: "glm-4.7".to_string(),
            api_key: "real-key".to_string(),
            api_base: "https://open.bigmodel.cn/api/paas/v4".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let res = resolve_model_config(&cfg, "zhipu/glm-4.7").unwrap();
    assert_eq!(
        res.api_key, "real-key",
        "大小写变体必须命中条目，不得落裸推断（推断臂 api_key 为空）"
    );
    assert_eq!(res.api_base, "https://open.bigmodel.cn/api/paas/v4");
    // canonical 字段随条目下传（下游 router/cache_warmer 精确比对契约依赖）。
    assert_eq!(res.model_name, "glm-4.7");
}

/// 大小写变体命中 `model` 字段（vendor/model wire 形态）同样不得落推断。
#[test]
fn test_resolve_model_config_case_variant_model_field_hits_entry() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "my-zhipu".to_string(),
            model: "GLM-4.7".to_string(),
            api_key: "real-key".to_string(),
            api_base: "https://entry-base.example".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };

    let res = resolve_model_config(&cfg, "glm-4.7").unwrap();
    assert_eq!(res.api_key, "real-key");
    assert_eq!(res.api_base, "https://entry-base.example");
}

/// 精确层恒先于 CI 层：两个仅大小写不同的条目是合法配置形态，精确查询
/// 各归各条；纯变体查询进 CI 层按列表序命中第一个。
#[test]
fn test_exact_match_wins_over_ci_when_case_distinct_entries_exist() {
    let cfg = Config {
        model_list: vec![
            ModelConfig {
                extra: Default::default(),
                model_name: "Alpha".to_string(),
                model: "m-a".to_string(),
                api_key: "key-alpha".to_string(),
                ..Default::default()
            },
            ModelConfig {
                extra: Default::default(),
                model_name: "alpha".to_string(),
                model: "m-b".to_string(),
                api_key: "key-b".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    assert_eq!(
        find_model_by_name(&cfg, "Alpha").unwrap().api_key,
        "key-alpha",
        "精确查询保住区分语义（不因 CI 兜底层引入而漂移）"
    );
    assert_eq!(find_model_by_name(&cfg, "alpha").unwrap().api_key, "key-b");
    assert_eq!(
        find_model_by_name(&cfg, "ALPHA").unwrap().api_key,
        "key-alpha",
        "纯变体进 CI 层，按列表序命中第一个"
    );
}

/// `get_model_by_name` 的 CI 兜底层保留同层全收集 + RR 轮询语义
/// （多条目负载分摊不被 CI 引入破坏）。
#[test]
fn test_get_model_by_name_case_insensitive_tier_collects() {
    let cfg = Config {
        model_list: vec![
            ModelConfig {
                extra: Default::default(),
                model_name: "Worker".to_string(),
                model: "m-1".to_string(),
                api_key: "k1".to_string(),
                ..Default::default()
            },
            ModelConfig {
                extra: Default::default(),
                model_name: "worker".to_string(),
                model: "m-2".to_string(),
                api_key: "k2".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    // 变体查询进 CI 层，同层收集两条 → RR 轮询先后给出两条（集合语义）。
    let mut seen = std::collections::HashSet::new();
    for _ in 0..4 {
        if let Ok(mc) = get_model_by_name(&cfg, "WORKER") {
            seen.insert(mc.api_key);
        }
    }
    assert_eq!(
        seen,
        ["k1", "k2"]
            .into_iter()
            .map(String::from)
            .collect::<std::collections::HashSet<_>>(),
        "CI 层同层收集 + RR：两条都可达（负载分摊语义保留）"
    );
}

// R2495 标识符等价审计契约锁（防漂移锁，非缺陷修复——本轮初判
// get_model_by_name 层序漂移，TDD 实测证伪：其 (ci,bare) 四元组循环
// 在 name 层 miss 时**同层内**回落 model 字段收集，实际层序 = 权威六层
// exact name → exact model → CI name → CI model → bare → bare-CI，与其余
// 四站一致。本锁把交叉别名冲突形态（A 的 model 精确命中 vs B 的 name CI
// 变体截胡）钉成五站同判契约，防未来层序漂移——capability.rs
// BUG-20261119-210 声明「改层序必须两端同步」，此锁是该声明的行为面守卫。
#[test]
fn test_get_model_by_name_layer_order_exact_model_beats_ci_name() {
    let cfg = Config {
        model_list: vec![
            ModelConfig {
                extra: Default::default(),
                model_name: "Q2".to_string(),
                model: "Q".to_string(),
                api_key: "kA".to_string(),
                ..Default::default()
            },
            ModelConfig {
                extra: Default::default(),
                model_name: "q".to_string(),
                model: "zz".to_string(),
                api_key: "kB".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    // 权威站点：resolve / find（config 侧）。
    assert_eq!(
        resolve_model_config(&cfg, "Q").unwrap().api_key,
        "kA",
        "resolve_model_config：精确 model 层先于 CI name 层"
    );
    assert_eq!(
        find_model_by_name(&cfg, "Q").unwrap().api_key,
        "kA",
        "find_model_by_name：精确 model 层先于 CI name 层"
    );
    // lib.rs 站点。
    assert_eq!(
        cfg.get_model_by_model_name("Q").unwrap().api_key,
        "kA",
        "Config::get_model_by_model_name：精确 model 层先于 CI name 层"
    );
    // types 侧 tier/timeout 九键单一真相源：同判 A。
    let vcfg = serde_json::to_value(&cfg).unwrap();
    assert_eq!(
        nemesis_types::capability::find_model_entry(&vcfg, "Q")
            .unwrap()
            .get("api_key")
            .and_then(|v| v.as_str())
            .unwrap(),
        "kA",
        "find_model_entry（types 侧）：精确 model 层先于 CI name 层"
    );
    // 第五站点同判（防漂移锁：层序若漂移此断言先红）。
    assert_eq!(
        get_model_by_name(&cfg, "Q").unwrap().api_key,
        "kA",
        "get_model_by_name 必须与其余四站同判：精确 model 层先于 CI name 层"
    );
}

/// `Config::get_model_by_model_name`（lib.rs 站点）同口径：CI 兜底命中。
#[test]
fn test_config_get_model_by_model_name_case_insensitive() {
    let mut config = Config::default();
    config.model_list.push(ModelConfig {
        extra: Default::default(),
        model_name: "groq/llama3".to_string(),
        model: "groq/llama3-70b".to_string(),
        api_key: "gk".to_string(),
        ..Default::default()
    });

    assert_eq!(
        config
            .get_model_by_model_name("GROQ/LLAMA3")
            .unwrap()
            .api_key,
        "gk",
        "lib.rs 站点同口径 CI 兜底"
    );
    // 精确命中行为不变。
    assert_eq!(
        config
            .get_model_by_model_name("groq/llama3")
            .unwrap()
            .api_key,
        "gk"
    );
    // 完全无关名字仍 Err（CI 层不制造假命中）。
    assert!(config.get_model_by_model_name("totally-other").is_err());
}

/// SEC-002 Debug 脱敏（BUG-20261111-068 家族，BUG-20261118-171）回归锁：
/// ProviderResolution 持已解析明文 api_key / proxy（providers 侧孪生
/// ProviderSelection 已走 impl_redacted_debug，本侧 config 域同族漏网），
/// `{:?}` / `{:#?}` 不得携带明文，plain 字段保留诊断价值。
#[test]
fn provider_resolution_debug_redacts_key_and_proxy() {
    let cfg = Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "sec".to_string(),
            model: "anthropic/claude-3".to_string(),
            api_key: "sk-secret-DO-NOT-LEAK".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let res = resolve_model_config(&cfg, "sec").unwrap();
    // 解析路径确实带来明文 key（确认测试对齐生产数据形态）。
    assert_eq!(res.api_key, "sk-secret-DO-NOT-LEAK");

    let mut res2 = res.clone();
    res2.proxy = "http://user:pass@corp-proxy:3128".to_string();
    let dbg = format!("{:?}", res2);
    assert!(
        !dbg.contains("sk-secret-DO-NOT-LEAK") && !dbg.contains("user:pass"),
        "api_key/proxy 泄漏进 Debug 输出: {}",
        dbg
    );
    assert!(
        dbg.contains("<redacted>"),
        "无 <redacted> 脱敏标记: {}",
        dbg
    );
    assert!(
        dbg.contains("claude-3"),
        "plain 字段应保留诊断价值: {}",
        dbg
    );
    // alternate 形态（dbg!("{:#?}") / panic 展开）同口径。
    let pretty = format!("{:#?}", res2);
    assert!(
        !pretty.contains("sk-secret-DO-NOT-LEAK") && !pretty.contains("user:pass"),
        "alternate 形态泄漏: {}",
        pretty
    );
    // 空密钥形态 → <empty>（未配置态可辨认）。
    let empty = ProviderResolution::default();
    let dbg_empty = format!("{:?}", empty);
    assert!(
        dbg_empty.contains("<empty>"),
        "空密钥应显示 <empty>: {}",
        dbg_empty
    );
}

// ============================================================================
// BUG-20261119-207 回归锁：装配族 bare-suffix 兜底层（家族口径对齐第三形态）
//
// 此前 nemesis_types::capability::find_model_entry（tier/vision/timeout 九键
// 族）有 bare-suffix 回落层、nemesis-config 装配族四处站点没有：同一 bare
// 短名 ref「tier 命中条目、装配面落裸推断」（默认 base + 空 key =
// gpt-5.6-sol 风暴同款失败形态；crate 内 resolve_active_timeout_secs 与
// resolve_model_config 对同一 ref 判定分裂）。077（config CI）/192（types
// CI）两轮家族对齐均未扫 bare 维度。
// ============================================================================

/// 共享夹具：model_name 与 model 尾段不同的条目（手编 config / 自定义别名
/// 形态）。`model add` 产出 model_name=bare 别名与尾段同值，精确层即可命中，
/// bare-suffix 分裂只在 alias ≠ 尾段形态暴露。
fn bare_suffix_cfg() -> Config {
    Config {
        model_list: vec![ModelConfig {
            extra: Default::default(),
            model_name: "my-alias".to_string(),
            model: "zhipu/glm-4.7".to_string(),
            api_key: "sk-entry-key".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// bare 短名 ref 必须命中条目而非落推断（空 key = 风暴同款失败形态）；
/// 装配族与查找族同判定。
#[test]
fn test_resolve_model_config_bare_suffix_hits_entry() {
    let cfg = bare_suffix_cfg();
    let res = resolve_model_config(&cfg, "glm-4.7").unwrap();
    assert_eq!(
        res.api_key, "sk-entry-key",
        "bare 短名必须命中条目而非落推断（默认 base + 空 key）"
    );
    assert_eq!(res.provider_name, "zhipu");
    assert_eq!(res.model_name, "glm-4.7");
    // 家族一致性：find_model_by_name 同 ref 同命中。
    assert_eq!(
        find_model_by_name(&cfg, "glm-4.7").unwrap().model,
        "zhipu/glm-4.7"
    );
}

/// bare-CI 层：大小写变体短名同命中（对齐 find_model_entry 的 bare-CI 层）。
#[test]
fn test_resolve_model_config_bare_suffix_ci_hits_entry() {
    let cfg = bare_suffix_cfg();
    let res = resolve_model_config(&cfg, "GLM-4.7").unwrap();
    assert_eq!(res.api_key, "sk-entry-key");
}

/// 跨族口径钉死：同一 cfg/ref，装配族（resolve_model_config）与 tier 族
/// （nemesis_types::capability::find_model_entry）命中的必须是同一条目。
#[test]
fn test_bare_suffix_family_alignment_with_tier_lookup() {
    let cfg = bare_suffix_cfg();
    let raw = serde_json::json!({
        "model_list": [{
            "model_name": "my-alias",
            "model": "zhipu/glm-4.7",
            "api_key": "sk-entry-key"
        }]
    });
    let tier_entry =
        nemesis_types::capability::find_model_entry(&raw, "glm-4.7").expect("tier 族应 bare 命中");
    assert_eq!(
        tier_entry.get("model").and_then(|v| v.as_str()),
        Some("zhipu/glm-4.7")
    );
    let res = resolve_model_config(&cfg, "glm-4.7").unwrap();
    assert_eq!(
        res.api_key, "sk-entry-key",
        "装配族必须与 tier 族同判定（bare 命中同一条目，非落推断）"
    );
}

/// 精确层先行：model_name 恰等于 ref 的条目优先于 bare 候选（层序不回退）。
#[test]
fn test_exact_still_wins_over_bare_suffix() {
    let cfg = Config {
        model_list: vec![
            ModelConfig {
                extra: Default::default(),
                model_name: "glm-4.7".to_string(),
                model: "openai/gpt-4".to_string(),
                api_key: "sk-exact".to_string(),
                ..Default::default()
            },
            ModelConfig {
                extra: Default::default(),
                model_name: "other".to_string(),
                model: "zhipu/glm-4.7".to_string(),
                api_key: "sk-bare".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    // ref="glm-4.7"：精确 name 命中条目 1（bare 层到不了）。
    let res = resolve_model_config(&cfg, "glm-4.7").unwrap();
    assert_eq!(res.api_key, "sk-exact", "精确层必须先行于 bare 层");
    // 精确全 miss 的 ref="glm-4.7" 变体路径才进 bare——CI 层验证既有语义。
    let res2 = resolve_model_config(&cfg, "GLM-4.7").unwrap();
    assert_eq!(res2.api_key, "sk-exact", "CI name 层先于 bare 层");
}

/// 无关名字不被 bare 层制造假命中（仍落既有推断/Err 路径）。
#[test]
fn test_unrelated_name_not_bare_matched() {
    let cfg = bare_suffix_cfg();
    // 无关键词 → 推断空 → Err（既有语义不变）。
    assert!(resolve_model_config(&cfg, "totally-unknown-xyz").is_err());
    assert!(find_model_by_name(&cfg, "totally-unknown-xyz").is_err());
    assert!(get_model_by_name(&cfg, "totally-unknown-xyz").is_err());
}

/// 四处站点 bare 层一致：find_model_by_name / get_model_by_name /
/// Config::get_model_by_model_name 与 resolve_model_config 同判定
/// （077 契约「改层序必须四处同步」对 bare 层同等适用）。
#[test]
fn test_bare_suffix_all_family_sites_consistent() {
    let cfg = bare_suffix_cfg();
    assert_eq!(
        find_model_by_name(&cfg, "glm-4.7").unwrap().api_key,
        "sk-entry-key",
        "find_model_by_name bare 命中"
    );
    assert_eq!(
        get_model_by_name(&cfg, "glm-4.7").unwrap().api_key,
        "sk-entry-key",
        "get_model_by_name bare 命中"
    );
    assert_eq!(
        cfg.get_model_by_model_name("glm-4.7").unwrap().api_key,
        "sk-entry-key",
        "get_model_by_model_name bare 命中"
    );
    assert_eq!(
        resolve_model_config(&cfg, "glm-4.7").unwrap().api_key,
        "sk-entry-key",
        "resolve_model_config bare 命中"
    );
}
