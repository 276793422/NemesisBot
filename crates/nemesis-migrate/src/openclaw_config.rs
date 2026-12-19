//! OpenClaw config migration: load, convert, and merge OpenClaw configs to NemesisBot format.
//!
//! Mirrors Go migrate/config.go.

use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

/// Supported providers for OpenClaw -> NemesisBot migration.
const SUPPORTED_PROVIDERS: &[&str] = &[
    "anthropic",
    "openai",
    "openrouter",
    "groq",
    "zhipu",
    "vllm",
    "gemini",
];

/// Supported channels for migration.
const SUPPORTED_CHANNELS: &[&str] = &[
    "telegram", "discord", "whatsapp", "feishu", "qq", "dingtalk", "maixcam",
];

/// Find OpenClaw config file in the given home directory.
pub fn find_openclaw_config(openclaw_home: &Path) -> Result<String, String> {
    let candidates = [
        openclaw_home.join("openclaw.json"),
        openclaw_home.join("config.json"),
    ];
    for p in &candidates {
        if p.exists() {
            return Ok(p.to_string_lossy().to_string());
        }
    }
    Err(format!(
        "no config file found in {} (tried openclaw.json, config.json)",
        openclaw_home.display()
    ))
}

/// Load an OpenClaw config file and convert keys to snake_case.
pub fn load_openclaw_config(config_path: &Path) -> Result<HashMap<String, Value>, String> {
    let data = nemesis_utils::fsutil::read_config_string(config_path)
        .map_err(|e| format!("reading OpenClaw config: {}", e))?;
    let raw: Value =
        serde_json::from_str(&data).map_err(|e| format!("parsing OpenClaw config: {}", e))?;
    let converted = convert_keys_to_snake(&raw);
    let result = converted
        .as_object()
        .ok_or_else(|| "unexpected config format".to_string())?
        .clone()
        .into_iter()
        .collect();
    Ok(result)
}

/// Convert an OpenClaw config (as HashMap<String, Value>) into a NemesisBot Config JSON value.
/// Returns (config_json, warnings).
pub fn convert_config(data: &HashMap<String, Value>) -> (Value, Vec<String>) {
    let mut warnings = Vec::new();

    // 骨架 = fresh-write 迁移路径的整份 config，必须与出厂缺省收敛同值
    // （onboard 走 config.default.json 模板，迁移走本骨架——两条全新安装
    // 路径不得分叉）。max_tokens / max_tool_iterations 引 capability 单一
    // 真相源；security/mcp 显式落出厂值：缺段会让消费方缺席语义
    // （unwrap_or(true) / unwrap_or(false)）各自漂移（BUG-20261120-016——
    // 8192 是 d083e51e 已定性的撞顶截断形态、安全管线被缺席语义点亮、
    // MCP 子系统被静默关）。BUG-20261125-045：max_tool_iterations 旧值
    // 100 在 2026-11-23 拍板（缺省改 0=不限）后漏同步，迁移装机独享已被
    // 废除的撞顶暂停形态；gateway 的 legacy 迁移器只认旧模板值 20，100
    // 会被当用户显式值永久保留。
    let mut config = serde_json::json!({
        "agents": {
            "defaults": {
                "workspace": "",
                "restrict_to_workspace": true,
                "llm": "zhipu/glm-4.7-flash",
                "max_tokens": nemesis_types::capability::DEFAULT_MAX_TOKENS,
                "temperature": 0.7,
                "max_tool_iterations":
                    nemesis_types::capability::DEFAULT_MAX_TOOL_ITERATIONS,
                "concurrent_request_mode": "steer",
                "queue_size": 8
            }
        },
        "channels": {
            "whatsapp": {"enabled": false, "bridge_url": "ws://localhost:3001"},
            "telegram": {"enabled": false},
            "feishu": {"enabled": false},
            "discord": {"enabled": false},
            // port 8888 = MaixCamConfig 类型缺省；旧值 18790 与 gateway 出厂
            // 端口撞号（BUG-20261107-015），迁移落到的新工作区不带入冲突。
            "maixcam": {"enabled": false, "host": "0.0.0.0", "port": 8888},
            "qq": {"enabled": false},
            "dingtalk": {"enabled": false},
            "web": {"enabled": true, "host": "0.0.0.0", "port": 8080, "path": "/ws", "heartbeat_interval": 30, "session_timeout": 3600}
        },
        "model_list": [],
        "gateway": {"host": "0.0.0.0", "port": 18790},
        // 出厂姿态镜像：security=false（default_config() 与模板一致）/
        // mcp=true（模板显式值）——显式落键而非依赖缺席语义（见上注释）。
        "security": {"enabled": false},
        "mcp": {"enabled": true},
        // logging 段显式落键 = 模板出厂值（BUG-20261209-027）：缺段时
        // general.file 走缺席语义（None = 不装文件层）与模板效果面分叉，
        // 迁移装机丢 Dashboard 日志历史文件层；llm.detail_level 同批缺席
        // 漏同步（typed 默认残留 Full，与出厂精简档裁拍相反）。
        "logging": {
            "llm": {"enabled": false, "log_dir": "logs/request_logs", "detail_level": "truncated", "save_raw": false},
            "general": {"enabled": true, "enable_console": true, "level": "INFO", "file": "logs/gateway/nemesisbot.log"}
        }
    });

    // Process agents.defaults
    if let Some(agents) = data.get("agents").and_then(|v| v.as_object())
        && let Some(defaults) = agents.get("defaults").and_then(|v| v.as_object())
    {
        if let Some(llm) = defaults.get("llm").and_then(|v| v.as_str()) {
            config["agents"]["defaults"]["llm"] = Value::String(llm.to_string());
        } else if let Some(model) = defaults.get("model").and_then(|v| v.as_str()) {
            let provider = infer_provider_from_model(model);
            let llm = if provider.is_empty() {
                format!("zhipu/{}", model)
            } else {
                format!("{}/{}", provider, model)
            };
            config["agents"]["defaults"]["llm"] = Value::String(llm);
        }
        if let Some(max_tokens) = defaults.get("max_tokens").and_then(|v| v.as_i64()) {
            config["agents"]["defaults"]["max_tokens"] = Value::Number(max_tokens.into());
        }
        if let Some(temperature) = defaults.get("temperature").and_then(|v| v.as_f64()) {
            config["agents"]["defaults"]["temperature"] = serde_json::json!(temperature);
        }
        if let Some(max_tool_iter) = defaults.get("max_tool_iterations").and_then(|v| v.as_i64()) {
            config["agents"]["defaults"]["max_tool_iterations"] =
                Value::Number(max_tool_iter.into());
        }
        if let Some(workspace) = defaults.get("workspace").and_then(|v| v.as_str()) {
            let rewritten = workspace.replace(".openclaw", ".nemesisbot");
            config["agents"]["defaults"]["workspace"] = Value::String(rewritten);
        }
    }

    // BUG-20261202-025：defaults.model 推断形态优先。agents.defaults.llm
    // 推断自 defaults.model（上方同源 infer_provider_from_model），而下方
    // providers→model_list 固定表是硬编码预设名；用户实际模型 ≠ 预设名时
    // （如 defaults.model="glm-4.7" vs 固定表 "zhipu/glm-4.7-flash"），llm
    // 引用在 model_name 精确 / model 精确 / CI / bare-suffix 四层查表全不
    // 命中 → 首启静默换模型或落无 key inference fallback。provider 匹配时
    // 条目与 llm 同源取值；缺省 / provider 不匹配维持固定表预设。
    // BUG-20261205-041（025 的横向漏修位点）：defaults.llm 形态同源对齐
    // ——OpenClaw 上游 agent-create.ts 真实写的是 defaults.llm，只有
    // defaults.model 的旧配置走 025 原臂。llm 带 provider/ 前缀时拆
    // (provider, bare)；裸名时按名推断 provider。判定与取值同源。
    let defaults_model = data
        .get("agents")
        .and_then(|v| v.get("defaults"))
        .and_then(|v| v.get("model"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let defaults_llm = data
        .get("agents")
        .and_then(|v| v.get("defaults"))
        .and_then(|v| v.get("llm"))
        .and_then(|v| v.as_str());
    // BUG-20261219-006：双字段并存时优先级必须与上方 llm 重写同序（llm
    // first、model 兜底）——旧实现替换臂 model-first，llm 引用与替换出的
    // 条目分家，首启不命中 model_list。取值函数两侧同形。
    let (effective_provider, effective_bare): (String, String) = if let Some(llm) = defaults_llm {
        match llm.split_once('/') {
            Some((p, b)) => (p.to_string(), b.to_string()),
            None => (infer_provider_from_model(llm).to_string(), llm.to_string()),
        }
    } else if !defaults_model.is_empty() {
        (
            infer_provider_from_model(defaults_model).to_string(),
            defaults_model.to_string(),
        )
    } else {
        (String::new(), String::new())
    };

    // Process providers
    if let Some(providers) = data.get("providers").and_then(|v| v.as_object()) {
        for (name, val) in providers {
            let p_map = match val.as_object() {
                Some(m) => m,
                None => continue,
            };
            let api_key = p_map.get("api_key").and_then(|v| v.as_str()).unwrap_or("");
            let api_base = p_map.get("api_base").and_then(|v| v.as_str()).unwrap_or("");

            if !SUPPORTED_PROVIDERS.contains(&name.as_str()) {
                if !api_key.is_empty() || !api_base.is_empty() {
                    warnings.push(format!(
                        "Provider '{}' not supported in NemesisBot, skipping",
                        name
                    ));
                }
                continue;
            }

            let (model_identifier, model_name) = match name.as_str() {
                "anthropic" => ("anthropic/claude-sonnet-4-20250514", "claude-sonnet-4"),
                "openai" => ("openai/gpt-4o", "gpt-4o"),
                "openrouter" => ("openrouter/gpt-4", "openrouter-model"),
                "groq" => ("groq/llama-3.3-70b-versatile", "groq-model"),
                "zhipu" => ("zhipu/glm-4.7-flash", "glm-4.7"),
                "vllm" => ("vllm/local", "vllm-local"),
                "gemini" => ("gemini/gemini-2.0-flash-exp", "gemini-2.0-flash"),
                _ => continue,
            };
            let (model_identifier, model_name) =
                if !effective_bare.is_empty() && effective_provider == name.as_str() {
                    (
                        format!("{}/{}", name, effective_bare),
                        effective_bare.clone(),
                    )
                } else {
                    (model_identifier.to_string(), model_name.to_string())
                };

            if !api_key.is_empty() || !api_base.is_empty() {
                let mc = serde_json::json!({
                    "model_name": model_name,
                    "model": model_identifier,
                    "api_key": api_key,
                    "api_base": api_base
                });

                if let Some(model_list) = config["model_list"].as_array_mut() {
                    let exists = model_list.iter().any(|m| {
                        m.get("model_name").and_then(|v| v.as_str()) == Some(model_name.as_str())
                    });
                    if !exists {
                        model_list.push(mc);
                    }
                }
            }
        }
    }

    // Process channels
    if let Some(channels) = data.get("channels").and_then(|v| v.as_object()) {
        for (name, val) in channels {
            let c_map = match val.as_object() {
                Some(m) => m,
                None => continue,
            };
            if !SUPPORTED_CHANNELS.contains(&name.as_str()) {
                warnings.push(format!(
                    "Channel '{}' not supported in NemesisBot, skipping",
                    name
                ));
                continue;
            }

            let enabled = c_map
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            match name.as_str() {
                "telegram" | "discord" | "whatsapp" | "feishu" | "qq" | "dingtalk" | "maixcam" => {
                    if let Some(channel) = config["channels"].get_mut(name) {
                        channel["enabled"] = Value::Bool(enabled);
                        // Copy known fields
                        for (key, value) in c_map {
                            if key != "enabled" {
                                // maixcam port=18790 是 OpenClaw 旧默认撞号值
                                // （BUG-20261107-015：与 gateway 出厂 18790 冲突，
                                // 骨架特意落 8888）——原样回填会让骨架修复失效，
                                // 迁移产物首启 gateway bind 失败。旧默认非用户
                                // 显式意图，回填时替换为骨架值并警告；其余值
                                // （用户真显式改过）尊重。
                                if name == "maixcam"
                                    && key == "port"
                                    && value.as_i64() == Some(18790)
                                {
                                    warnings.push(
                                        "maixcam port 18790 conflicts with gateway default, \
                                         using 8888"
                                            .to_string(),
                                    );
                                    continue;
                                }
                                channel[key.clone()] = value.clone();
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Process gateway
    if let Some(gateway) = data.get("gateway").and_then(|v| v.as_object()) {
        if let Some(host) = gateway.get("host").and_then(|v| v.as_str()) {
            config["gateway"]["host"] = Value::String(host.to_string());
        }
        if let Some(port) = gateway.get("port").and_then(|v| v.as_i64()) {
            config["gateway"]["port"] = Value::Number(port.into());
        }
    }

    // Migrate old "tools.web.search" config to "tools.web.brave" (mirrors Go lines 256-272)
    if let Some(tools) = data.get("tools").and_then(|v| v.as_object())
        && let Some(web) = tools.get("web").and_then(|v| v.as_object())
        && let Some(search) = web.get("search").and_then(|v| v.as_object())
    {
        // Ensure tools.web.brave exists in config
        if config["tools"].is_null() {
            config["tools"] = serde_json::json!({});
        }
        if config["tools"]["web"].is_null() {
            config["tools"]["web"] = serde_json::json!({});
        }
        if config["tools"]["web"]["brave"].is_null() {
            config["tools"]["web"]["brave"] = serde_json::json!({});
        }

        if let Some(api_key) = search.get("api_key").and_then(|v| v.as_str()) {
            config["tools"]["web"]["brave"]["api_key"] = Value::String(api_key.to_string());
            if !api_key.is_empty() {
                config["tools"]["web"]["brave"]["enabled"] = Value::Bool(true);
            }
        }
        if let Some(max_results) = search.get("max_results").and_then(|v| v.as_i64()) {
            config["tools"]["web"]["brave"]["max_results"] = Value::Number(max_results.into());
            // Also set DuckDuckGo max_results, matching Go behavior
            if config["tools"]["web"]["duck_duck_go"].is_null() {
                config["tools"]["web"]["duck_duck_go"] = serde_json::json!({});
            }
            config["tools"]["web"]["duck_duck_go"]["max_results"] =
                Value::Number(max_results.into());
        }
    }

    (config, warnings)
}

/// merge_config 的 model_list 去重键（BUG-20261205-038）：
/// model_name 优先、model 字段回退（CLI fallback 条目只有 model）。
fn model_dedup_key(m: &Value) -> Option<&str> {
    m.get("model_name")
        .and_then(|v| v.as_str())
        .or_else(|| m.get("model").and_then(|v| v.as_str()))
}

/// Merge an incoming NemesisBot config into an existing one.
/// Models are added only if not present. Channels: enabled existing wins,
/// disabled/missing existing is filled from incoming (three-branch contract
/// in the function body).
pub fn merge_config(existing: &mut Value, incoming: &Value) {
    // Merge model_list（契约：只并入既有结构，不补建缺失键——
    // test_merge_config_existing_without_model_list / coverage 279 钉死；
    // 「最小化既有配置补模型」是调用方的迁移策略，不在这层）
    if let (Some(existing_models), Some(incoming_models)) = (
        existing
            .get_mut("model_list")
            .and_then(|v| v.as_array_mut()),
        incoming.get("model_list").and_then(|v| v.as_array()),
    ) {
        // 去重键双字段同源（BUG-20261205-038）：CLI fallback 从 models.yaml
        // 生成的条目只有 "model" 字段（无 model_name），旧实现双边
        // .get("model_name") 恒 None——None==None 命中让同批无键条目只活
        // 第一条，其余静默丢失。键 = model_name 优先、model 回退；两侧键都
        // 拿不到（畸形条目）不去重直接追加——宁多勿丢。
        for model in incoming_models {
            let model_name = model_dedup_key(model);
            let exists = model_name.is_some()
                && existing_models
                    .iter()
                    .any(|m| model_dedup_key(m) == model_name);
            if !exists {
                existing_models.push(model.clone());
            }
        }
    }

    // Merge channels - 契约三分支：
    // ① 同名且既有 enabled → 保留既有（用户在用的通道不被迁移覆盖）；
    // ② 同名且既有 disabled/缺 enabled → incoming 替换（把 OpenClaw 的
    //    通道配置带过来）；
    // ③ 既有缺失 → 插入 incoming（BUG-20261117-082：与 model_list 的
    //    absent-insert 对齐——同名 disabled 都能被补，absent 是更明确的
    //    「不在使用中」，旧实现却静默丢弃：旧版 NemesisBot 配置缺新通道族
    //    / 用户手删过通道段时，re-migrate 会把 OpenClaw 通道配置无声丢掉
    //    且报告迁移成功）。
    if let (Some(existing_channels), Some(incoming_channels)) = (
        existing.get_mut("channels").and_then(|v| v.as_object_mut()),
        incoming.get("channels").and_then(|v| v.as_object()),
    ) {
        for (name, incoming_ch) in incoming_channels {
            let existing_enabled = existing_channels
                .get(name)
                .and_then(|ch| ch.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if existing_enabled {
                continue;
            }
            existing_channels.insert(name.clone(), incoming_ch.clone());
        }
    }
}

/// Infer provider name from model name.
fn infer_provider_from_model(model: &str) -> String {
    let m = model.to_lowercase();
    if m.contains("claude") {
        return "anthropic".to_string();
    }
    if m.contains("gpt") {
        return "openai".to_string();
    }
    if m.contains("llama") {
        return "groq".to_string();
    }
    if m.contains("gemini") {
        return "gemini".to_string();
    }
    if m.contains("glm") {
        return "zhipu".to_string();
    }
    String::new()
}

/// Convert all JSON object keys from camelCase to snake_case.
fn convert_keys_to_snake(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let converted: serde_json::Map<String, Value> = map
                .iter()
                .map(|(k, v)| (camel_to_snake(k), convert_keys_to_snake(v)))
                .collect();
            Value::Object(converted)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(convert_keys_to_snake).collect()),
        other => other.clone(),
    }
}

/// Convert a camelCase string to snake_case.
fn camel_to_snake(s: &str) -> String {
    let mut result = String::with_capacity(s.len() + 4);
    for (i, c) in s.chars().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                let prev = s.chars().nth(i - 1).unwrap();
                if prev.is_lowercase() || prev.is_ascii_digit() {
                    result.push('_');
                } else if prev.is_uppercase() {
                    // BUG-20261109-031：末字符判断不能用字节长度守卫
                    // （`i + 1 < s.len()`）——含多字节前缀的 key（如
                    // `下载URL`，末字符 R 的 i+1=4 < 字节 len 8 但已达
                    // 字符末尾）守卫通过而 nth 返回 None → unwrap panic。
                    // 改用 Option 直取：None = c 是末字符，无需看 next。
                    if s.chars().nth(i + 1).is_some_and(|next| next.is_lowercase()) {
                        result.push('_');
                    }
                }
            }
            result.extend(c.to_lowercase());
        } else {
            result.push(c);
        }
    }
    result
}

#[cfg(test)]
mod tests;
