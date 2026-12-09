//! Status command - show nemesisbot system status.

use crate::common;
use anyhow::Result;

pub fn run(local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let cfg_path = common::config_path(&home);
    let workspace = common::workspace_path(&home);

    println!("nemesisbot Status");
    println!("=================");
    println!("Version: {}", common::format_version());
    if !common::VERSION_INFO.build_time.is_empty() {
        println!("  Build: {}", common::VERSION_INFO.build_time);
    }
    if !common::VERSION_INFO.rust_version.is_empty() {
        println!("  Rust: {}", common::VERSION_INFO.rust_version);
    }
    println!();

    // Config file
    if cfg_path.exists() {
        println!("  Config: {} [found]", cfg_path.display());
    } else {
        println!("  Config: {} [not found]", cfg_path.display());
    }

    // Workspace
    if workspace.exists() {
        println!("  Workspace: {} [found]", workspace.display());
    } else {
        println!("  Workspace: {} [not found]", workspace.display());
    }

    // Model info
    if cfg_path.exists() {
        let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
        // 坏配置必须 loud 显示而不是静默省略（BUG-20261125-009）：此处是只读
        // 诊断命令，不拒绝运行，但 gateway load_config 对同一文件 fail-fast
        // 拒绝启动（形状闸 ensure_object，BUG-20261120-030 家族）——status
        // 若静默跳过整段，用户看到的是「全部默认」假象，与真实运行态矛盾。
        // 形状文案单一真相源 = nemesis_utils::json_shape（与 gateway 同源）。
        match serde_json::from_str::<serde_json::Value>(&data) {
            Err(e) => {
                println!();
                println!(
                    "  Warning: config failed to parse as JSON ({}). Gateway will refuse to start with this config; model/security/forge sections omitted.",
                    e
                );
            }
            Ok(cfg) => match nemesis_utils::json_shape::ensure_object(&cfg, "config") {
                Err(e) => {
                    println!();
                    println!(
                        "  Warning: {} (gateway will refuse to start with this config); model/security/forge sections omitted.",
                        e
                    );
                }
                Ok(()) => {
                    let summary = summary(&cfg);

                    // Default model
                    if let Some(model) = &summary.default_model {
                        println!("  Default model: {}", model);
                    }

                    // Count models
                    if let Some(models) = cfg.get("model_list").and_then(|v| v.as_array())
                        && !models.is_empty()
                    {
                        println!();
                        println!("  Configured Models:");
                        // BTreeMap（非 HashMap）：provider 分组聚合按字典序输出——
                        // user-visible listings must be deterministic（BUG-20261114-050，
                        // 与 AuthStore list_providers 排序约定同源；HashMap 迭代序
                        // 逐进程漂移，同机两次 status 输出顺序不同）。聚合逻辑
                        // 单一真相源 = aggregate_provider_stats。
                        for (provider, (count, has_key)) in &aggregate_provider_stats(models) {
                            println!(
                                "    {}: {} model(s), API key: {}",
                                provider,
                                count,
                                if *has_key { "configured" } else { "not set" }
                            );
                        }
                    }

                    // Security（off 档批：raw resolver 单点——level=off 恒关，
                    // 非 off 档显式键照读、缺席 true）
                    println!();
                    println!(
                        "  Security: {}",
                        if summary.security_enabled {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    );

                    // Forge
                    println!(
                        "  Forge: {}",
                        if summary.forge_enabled {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    );
                }
            },
        }
    }

    // Authentication
    println!();
    println!("  Authentication:");
    #[cfg(feature = "auth")]
    {
        let auth_path = home.join("auth.json");
        if auth_path.exists() {
            let store = nemesis_auth::AuthStore::new(&auth_path.to_string_lossy());
            let providers = store.list_providers();
            if providers.is_empty() {
                println!("    No credentials stored.");
            } else {
                for provider in &providers {
                    if let Some(cred) = store.get(provider) {
                        let status = if cred.is_expired() {
                            "expired"
                        } else if cred.needs_refresh() {
                            "needs refresh"
                        } else {
                            "active"
                        };
                        let display = nemesis_auth::provider_display_name(provider);
                        println!("    {}: {} ({})", display, cred.auth_method, status);
                    }
                }
            }
        } else {
            println!("    No credentials stored.");
        }
    }
    #[cfg(not(feature = "auth"))]
    {
        println!("    (auth feature disabled in this build)");
    }

    println!();
    println!("  Home directory: {}", home.display());

    Ok(())
}

/// 「模型/安全/Forge」摘要段（run() 打印，测试直测真函数而非影子复制）。
///
/// BUG-20261206-085：三个开关/引用全部经 resolver 取**生效值**（env 钉住 >
/// 文件键）——旧实现裸读 raw：默认模型读顶层 `default_model` 死键（装配层
/// 从不消费，真默认 `agents.defaults.llm` 不显示、残留死键反被当真），
/// Forge 对 `NEMESISBOT_FORGE_ENABLED` 钉住值盲显示。
#[derive(Debug, PartialEq, Eq)]
struct Summary {
    /// 生效默认模型引用（`agents.defaults.llm`，env 可钉）；未设 = None。
    default_model: Option<String>,
    security_enabled: bool,
    forge_enabled: bool,
}

fn summary(cfg: &serde_json::Value) -> Summary {
    let default_model = nemesis_config::resolve_default_llm_ref(Some(cfg));
    Summary {
        default_model: (!default_model.is_empty()).then_some(default_model),
        security_enabled: nemesis_config::resolve_security_enabled_raw(Some(cfg)),
        forge_enabled: nemesis_config::resolve_forge_enabled_raw(Some(cfg)),
    }
}

/// model_list → provider 分组聚合（模型数 + 是否有任一 API key）。
/// BTreeMap 保证输出序确定性（BUG-20261114-050：HashMap 迭代序逐进程
/// 漂移，违反 user-visible listings 确定性约定）；provider 段小写归一
/// （大小写形态归并同组）；无 slash 前缀的模型名不计入任何 provider
/// （与既有行为一致）。单一真相源：run() 与测试直测同一函数。
fn aggregate_provider_stats(
    models: &[serde_json::Value],
) -> std::collections::BTreeMap<String, (usize, bool)> {
    let mut provider_counts: std::collections::BTreeMap<String, (usize, bool)> =
        std::collections::BTreeMap::new();
    for m in models {
        let model = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
        let parts: Vec<&str> = model.splitn(2, '/').collect();
        if parts.len() == 2 {
            let provider = parts[0].to_lowercase();
            let has_key = m
                .get("api_key")
                .and_then(|v| v.as_str())
                .map(|k| !k.is_empty())
                .unwrap_or(false);
            let entry = provider_counts.entry(provider).or_insert((0, false));
            entry.0 += 1;
            entry.1 = entry.1 || has_key;
        }
    }
    provider_counts
}

#[cfg(test)]
mod tests;
