//! Agent command - interact with the agent directly.
//!
//! Mirrors Go CmdAgent:
//! 1. Load config, resolve default LLM model
//! 2. Create provider via factory
//! 3. Wrap provider in adapter for AgentLoop
//! 4. Register default tools
//! 5. For single message: call process_direct() and print response
//! 6. For interactive mode: rustyline-based loop calling process_direct()

use std::sync::Arc;

use anyhow::Result;

use crate::common;

use nemesis_agent::session::SessionManager;

// ===========================================================================
// CLI enums
// ===========================================================================

#[derive(clap::Subcommand)]
pub enum AgentSetCommand {
    /// Set agent configuration
    Set {
        #[command(subcommand)]
        action: AgentSetAction,
    },
}

#[derive(clap::Subcommand)]
pub enum AgentSetAction {
    /// Set default LLM model
    Llm {
        /// Model reference (vendor/model or model_name)
        model: String,
    },
    /// Set concurrent request mode
    ConcurrentMode {
        /// Mode: reject, queue, or steer
        mode: String,
        /// Queue size (only for queue/steer mode)
        #[arg(long)]
        queue_size: Option<usize>,
    },
}

// ===========================================================================
// Main entry point
// ===========================================================================

/// Run the agent command.
pub async fn run(
    subcommand: Option<AgentSetCommand>,
    message: Option<String>,
    session: String,
    debug: bool,
    quiet: bool,
    no_console: bool,
    local: bool,
) -> Result<()> {
    let home = common::resolve_home(local);

    match subcommand {
        None => {
            // Default: run agent (interactive or single-message mode)
            // Initialize logger with CLI overrides
            let cfg_path = common::config_path(&home);
            let mut log_args: Vec<String> = Vec::new();
            if debug {
                log_args.push("--debug".to_string());
            }
            if quiet {
                log_args.push("--quiet".to_string());
            }
            if no_console {
                log_args.push("--no-console".to_string());
            }
            let _flags = common::init_logger_from_config(&cfg_path, &log_args);

            // Load configuration
            if !cfg_path.exists() {
                anyhow::bail!(
                    "Configuration not found: {}. Run 'nemesisbot onboard default' first.",
                    cfg_path.display()
                );
            }
            let cfg = nemesis_config::load_config(&cfg_path)
                .map_err(|e| anyhow::anyhow!("Error loading config: {}", e))?;

            if debug {
                println!("  Debug mode enabled");
            }
            if quiet {
                println!("  Quiet mode enabled");
            }
            println!("  Session: {}", session);
            println!("  Home: {}", home.display());

            // D-3（复核）：会话日志平化迁移（SAN-01）——REPL
            // 入口与 gateway 同源执行（幂等 best-effort）：process_direct 的
            // 持久化路径读写 session_logs，旧嵌套目录历史先平化再服务。
            nemesis_agent::chat_log::migrate_nested_session_logs();

            // ASM-05（横扫存量加固）：迁移到 agent_factory 工厂装配
            // （run.rs headless 同范式）——手写装配是安全矩阵的空洞：无
            // security_plugin（8 层管线整体旁路）、无 estop、无 workspace_root
            // （路径重写静默失效）、无 tier/pricing/config_path。ASM-08 启动
            // 断言在工厂内兜底。 credentials 全局路径一并补齐（与 run.rs
            // 同源；此前手写路径漏设，credentials.yaml 的 key 解析不到）。
            nemesis_config::credentials::set_global_credentials_path(
                nemesis_config::credentials::credentials_path_for_home(&home),
            );
            // vault：`vault:<alias>` 解析器同点注入。
            #[cfg(feature = "security")]
            crate::security::vault_runtime::install(&home);
            // 主闸裁决已内聚（off 档批）：内部读 raw config.json。
            let security_plugin =
                crate::security::security_setup::build_security_plugin(&home).await;
            // RequestLoggerObserver（logging.llm.enabled）——与 gateway Step 9d
            // 同一 helper（ASM-05 收敛；原手写装配里的第三份逐字拷贝删除）。
            // manager 先建好经 SharedResources 传入（工厂原生路径，Arc 化前
            // 在工厂内部 set，不经 &mut）。
            let observer_mgr = Arc::new(nemesis_observer::Manager::new());
            let has_request_logger =
                crate::agent_factory::register_request_logger_observer(&observer_mgr, &cfg, &home);
            // C-（复核）：恢复 ASM-05 工厂化时丢失的 minimal 装配
            // ——HEAD 手写装配原有 skills_loader/skills_registry/forge(+executor)
            // /workflow_engine/cron_service，工厂化改写时 `..Default::default()`
            // 把四件静默归 None（skills/forge/workflow_run/cron 工具组从 REPL
            // 消失）。全部 minimal 构造（无后台任务）：REPL 短会话只要求工具
            // 注册齐全，不复刻 gateway 的全量初始化。
            let workspace_dir = common::workspace_path(&home);
            let workspace_str = workspace_dir.to_string_lossy().to_string();
            // BUG-20261230-011：skills.enabled 总闸（REPL 最小装配同闸；
            // false = 技能族不装配，与 gateway/agent_factory 漏斗同语义）。
            let skills_enabled = nemesis_config::resolve_skills_enabled(&cfg);
            let skills_loader = if skills_enabled {
                Some(Arc::new(nemesis_skills::loader::SkillsLoader::new(
                    &workspace_str,
                    &workspace_dir.join("skills").to_string_lossy(),
                    "",
                )))
            } else {
                eprintln!(
                    "[agent] Skills subsystem disabled (config.json: skills.enabled = false) — \
                     skills tools not registered"
                );
                None
            };
            // Skills registry from config (light; network only on actual search/install).
            let skills_registry = if skills_enabled {
                let p = nemesis_path::resolve_skills_config_path_in_workspace(&workspace_dir);
                if p.exists() {
                    std::fs::read_to_string(&p)
                        .ok()
                        .and_then(|c| {
                            serde_json::from_str::<nemesis_skills::types::RegistryConfig>(&c).ok()
                        })
                        // BUG-20261230-012：config.skills.json 顶层 enabled 总闸
                        //（gateway/agent_factory 同语义；false = registry 不装配）。
                        .and_then(|rc| {
                            if rc.enabled {
                                Some(rc)
                            } else {
                                eprintln!(
                                    "[agent] Skills registry disabled (config.skills.json: \
                                     enabled = false) — find_skills/install_skill not registered"
                                );
                                None
                            }
                        })
                        .map(|rc| {
                            std::sync::Arc::new(
                                nemesis_skills::registry::RegistryManager::from_config(rc),
                            )
                        })
                } else {
                    None
                }
            } else {
                None
            };
            // Minimal forge — Forge::new only; no init_reflector/pipeline/learning/start
            // (those spawn background work). The forge tools still register.
            #[cfg(feature = "forge")]
            let forge = Arc::new(nemesis_forge::forge::Forge::new(
                nemesis_forge::config::ForgeConfig::default(),
                workspace_dir.clone(),
            ));
            #[cfg(feature = "forge")]
            let forge_executor = Arc::new(nemesis_forge::forge_tools::ForgeToolExecutor::new(
                forge.clone(),
            ));
            // Minimal workflow engine — no load_workflows/spawn_cron (no
            // background). new_arc（非 new）：注册真实 sub_workflow 执行器，
            // workflow 工具（action=run）触发的含子工作流节点的 workflow
            // 可真实执行（new() 的 stub 会让该类节点恒 Failed "no engine
            // configured"）。new_arc_strict（BUG-20261229-014）：生产裸引擎
            // llm 诚实闸——默认 llm 执行器是测试 mock，含 llm 节点拒绝启动。
            #[cfg(feature = "workflow")]
            let workflow_engine = nemesis_workflow::engine::WorkflowEngine::new_arc_strict();
            let cron_service = Arc::new(std::sync::Mutex::new(
                nemesis_cron::service::CronService::new(
                    &common::cron_store_path(&home).to_string_lossy(),
                ),
            ));
            let shared = Arc::new(crate::agent_factory::SharedResources {
                home: home.clone(),
                // bot 资产锚定根（BUG-20261226-027）：跟随 workspace（空值
                // fallback 等价，形态对齐显式风格）。
                asset_workspace: workspace_dir.clone(),
                workspace: workspace_dir,
                config_store: Arc::new(nemesis_config::ConfigStore::from_config(
                    cfg.clone(),
                    cfg_path,
                )),
                security_plugin,
                mcp_enabled: cfg.mcp.as_ref().map(|m| m.enabled).unwrap_or(false),
                mcp_config_path: common::mcp_config_path(&home),
                observer_manager: if has_request_logger {
                    Some(observer_mgr)
                } else {
                    None
                },
                cron_service,
                skills_loader,
                skills_registry,
                #[cfg(feature = "forge")]
                forge: Some(forge),
                #[cfg(not(feature = "forge"))]
                forge: None,
                #[cfg(feature = "forge")]
                forge_executor: Some(forge_executor),
                #[cfg(not(feature = "forge"))]
                forge_executor: None,
                #[cfg(feature = "workflow")]
                workflow_engine: Some(workflow_engine),
                #[cfg(not(feature = "workflow"))]
                workflow_engine: None,
                ..Default::default()
            });
            let agent_loop = match crate::agent_factory::build_agent_loop(&shared) {
                Ok(al) => {
                    println!("  OK Agent loop initialized");
                    if has_request_logger {
                        println!("  OK Request logger attached (logging.llm.enabled)");
                    }
                    al
                }
                Err(e) => {
                    eprintln!("  Failed to initialize agent: {}", e);
                    eprintln!();
                    eprintln!("  Note: Agent mode requires a configured LLM model.");
                    eprintln!(
                        "  Run 'nemesisbot model add --model <provider/model> --key YOUR_KEY --default'"
                    );
                    eprintln!("  or start the gateway for full agent functionality.");
                    return Err(e);
                }
            };

            match message {
                Some(msg) => {
                    // Single message mode
                    println!("  Message: {}", msg);
                    println!();

                    match agent_loop.process_direct(&msg, &session).await {
                        Ok(response) => {
                            println!("Agent: {}", response);
                        }
                        Err(e) => {
                            eprintln!("Agent error: {}", e);
                        }
                    }
                }
                None => {
                    // Interactive mode with rustyline
                    let session_mgr = SessionManager::new(std::time::Duration::from_secs(3600));
                    println!("  OK Session manager ready");
                    println!();
                    println!("Interactive mode. Type 'exit' or 'quit' to stop.");
                    println!("  Commands: /history, /clear, /status");
                    println!();

                    let session_key = session.clone();
                    let history_dir = common::workspace_path(&home).join("logs");
                    let _ = std::fs::create_dir_all(&history_dir);
                    let history_path = history_dir.join("agent_history");
                    let mut rl = rustyline::Editor::<(), _>::new()?;
                    // Load history
                    if history_path.exists() {
                        let _ = rl.load_history(&history_path);
                    }

                    loop {
                        let readline = rl.readline("You: ");
                        match readline {
                            Ok(line) => {
                                let input = line.trim().to_string();
                                if input.is_empty() {
                                    continue;
                                }
                                let _ = rl.add_history_entry(input.as_str());

                                if input == "exit" || input == "quit" {
                                    println!("Goodbye!");
                                    let _ = rl.save_history(&history_path);
                                    return Ok(());
                                }

                                // Handle slash commands
                                if input.starts_with('/') {
                                    match input.as_str() {
                                        "/history" => {
                                            // 从真相源（session store）读。registry 里的
                                            // instance 是 AgentLoop 构造期一次性对象，对话
                                            // 路径每回合经 get_or_create_instance 新建并从
                                            // store 恢复历史——registry 对象从不参与对话
                                            // （BUG-20261116-032：旧实现读死对象，恒显空）。
                                            match agent_loop.session_store() {
                                                Some(store) => {
                                                    let msgs = store.get_history(&session_key);
                                                    if msgs.is_empty() {
                                                        println!("  No conversation history.");
                                                    } else {
                                                        println!(
                                                            "  Conversation history ({} messages):",
                                                            msgs.len()
                                                        );
                                                        for (i, m) in msgs.iter().enumerate() {
                                                            let preview = if m.content.len() > 80 {
                                                                let cut = nemesis_types::utils::floor_char_boundary(&m.content, 77);
                                                                format!("{}...", &m.content[..cut])
                                                            } else {
                                                                m.content.clone()
                                                            };
                                                            println!(
                                                                "    [{}] {}: {}",
                                                                i, m.role, preview
                                                            );
                                                        }
                                                    }
                                                }
                                                None => println!("  No session store available."),
                                            }
                                            println!();
                                            continue;
                                        }
                                        "/clear" => {
                                            // 走 AgentLoop::clear_session 完整闭环（chat_log
                                            // jsonl 清空 + session store 清除 + provider 锚
                                            // 作废，chat.clear WSAPI 同源）。旧实现清的是
                                            // registry 死对象——真实会话历史原封不动，下一
                                            // 回合从 store 全量复活却谎报已清空
                                            // （BUG-20261116-032）。
                                            match agent_loop.clear_session(&session_key).await {
                                                Ok(receipt) => println!("  {}", receipt),
                                                Err(e) => eprintln!("  Clear failed: {}", e),
                                            }
                                            println!();
                                            continue;
                                        }
                                        "/status" => {
                                            // 状态从 loop 运行态（busy/队列长度）与 store
                                            // 消息数取真相。旧实现读 registry 死对象，恒显
                                            // Idle (0 messages)（BUG-20261116-032）。
                                            let (busy, queued) =
                                                agent_loop.get_session_busy_state(&session_key);
                                            let msg_count = agent_loop
                                                .session_store()
                                                .map(|s| s.get_history(&session_key).len())
                                                .unwrap_or(0);
                                            println!("  Session: {}", session_key);
                                            println!(
                                                "  State: {} ({} queued)",
                                                if busy { "Busy" } else { "Idle" },
                                                queued
                                            );
                                            println!("  Messages: {}", msg_count);
                                            println!();
                                            continue;
                                        }
                                        _ => {
                                            println!("  Unknown command: {}", input);
                                            println!("  Available: /history, /clear, /status");
                                            println!();
                                            continue;
                                        }
                                    }
                                }

                                // Process message through agent loop
                                match agent_loop.process_direct(&input, &session_key).await {
                                    Ok(response) => {
                                        println!("\nAgent: {}\n", response);
                                    }
                                    Err(e) => {
                                        eprintln!("\nAgent error: {}\n", e);
                                    }
                                }

                                // Record session activity
                                session_mgr.get_or_create(&session_key, "cli", "direct");
                            }
                            Err(rustyline::error::ReadlineError::Interrupted) => {
                                // Ctrl+C: graceful exit
                                println!();
                                println!("Goodbye!");
                                let _ = rl.save_history(&history_path);
                                return Ok(());
                            }
                            Err(rustyline::error::ReadlineError::Eof) => {
                                println!("Goodbye!");
                                let _ = rl.save_history(&history_path);
                                return Ok(());
                            }
                            Err(e) => {
                                eprintln!("Readline error: {}", e);
                                let _ = rl.save_history(&history_path);
                                return Err(e.into());
                            }
                        }
                    }
                }
            }
        }
        Some(AgentSetCommand::Set { action }) => match action {
            AgentSetAction::Llm { model } => {
                let cfg_path = common::config_path(&home);
                if !cfg_path.exists() {
                    anyhow::bail!(
                        "Configuration not found. Run 'nemesisbot onboard default' first."
                    );
                }

                // Validate the model against configured models
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let typed_cfg: nemesis_config::Config = serde_json::from_str(&data)
                    .map_err(|e| anyhow::anyhow!("Failed to parse config: {}", e))?;

                let resolution = nemesis_config::resolve_model_config(&typed_cfg, &model);
                if resolution.is_err() {
                    println!(
                        "  WARNING: Model '{}' not found in configured model_list.",
                        model
                    );
                    println!(
                        "  Available models can be added with: nemesisbot model add --model <vendor/model> --key YOUR_KEY"
                    );
                    println!();
                    print!("  Set anyway? (y/N): ");
                    use std::io::{self, Write};
                    io::stdout().flush().ok();
                    let mut answer = String::new();
                    io::stdin().read_line(&mut answer).ok();
                    if answer.trim().to_lowercase() != "y" {
                        println!("  Cancelled.");
                        return Ok(());
                    }
                }

                // Write the model to config
                let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                // BUG-20261201-112：ensure 收敛到 ensure_agents_defaults
                // 单一真相源（原内联 ensure 对 agents/defaults 非对象静默
                // 跳过 → 写回未变配置 → 照印成功假成功）。
                let defaults = ensure_agents_defaults(&mut cfg).map_err(anyhow::Error::msg)?;
                defaults.insert("llm".to_string(), serde_json::Value::String(model.clone()));
                // 统一原子写入（主 config.json）。
                nemesis_utils::write_file_atomic(
                    &cfg_path.to_string_lossy(),
                    serde_json::to_string_pretty(&cfg)
                        .unwrap_or_default()
                        .as_bytes(),
                    0o600,
                )
                .map_err(anyhow::Error::msg)?;
                println!("Default LLM set to: {}", model);
                println!("Restart agent/gateway to apply changes.");
            }
            AgentSetAction::ConcurrentMode { mode, queue_size } => {
                // steer accepted — the runtime has supported it since;
                // this gate just forgot to allow it (loop.rs parses all three).
                if mode != "reject" && mode != "queue" && mode != "steer" {
                    anyhow::bail!(
                        "Invalid mode '{}'. Must be 'reject', 'queue', or 'steer'.",
                        mode
                    );
                }
                let cfg_path = common::config_path(&home);
                if !cfg_path.exists() {
                    // BUG-20261205-062 同族第二处：无 config 时旧形态
                    // exists 守卫跳写后照印 "Concurrent mode set to"（假
                    // 成功）——对齐 LLM 臂同款 bail。
                    anyhow::bail!(
                        "Configuration not found. Run 'nemesisbot onboard default' first."
                    );
                }
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                // BUG-20261201-112 同族：缺 agents/defaults 键补建 +
                // 非对象诚实拒绝（旧形态无 ensure，缺键 = 静默跳过 →
                // 原样写回 → 照印「Concurrent mode set to: ...」假成功，
                // 运行时缺段回落 steer——用户显式设 reject/queue 静默
                // 不生效）。
                let defaults = ensure_agents_defaults(&mut cfg).map_err(anyhow::Error::msg)?;
                defaults.insert(
                    "concurrent_request_mode".to_string(),
                    serde_json::Value::String(mode.clone()),
                );
                // Inbox capacity applies to queue AND steer (both use
                // the per-session inbox; reject bounces, no inbox).
                if mode == "queue" || mode == "steer" {
                    defaults.insert(
                        "queue_size".to_string(),
                        serde_json::json!(queue_size.unwrap_or(8)),
                    );
                }
                // 统一原子写入（主 config.json）。
                nemesis_utils::write_file_atomic(
                    &cfg_path.to_string_lossy(),
                    serde_json::to_string_pretty(&cfg)
                        .unwrap_or_default()
                        .as_bytes(),
                    0o600,
                )
                .map_err(anyhow::Error::msg)?;
                if mode == "queue" || mode == "steer" {
                    println!(
                        "Concurrent mode set to: {} (queue size: {})",
                        mode,
                        queue_size.unwrap_or(8)
                    );
                } else {
                    println!("Concurrent mode set to: {}", mode);
                }
                println!("Restart agent/gateway to apply changes.");
            }
        },
    }
    Ok(())
}

/// config.json 的 agents.defaults 链 ensure（BUG-20261201-112：set llm 与
/// set concurrent-mode 两臂单一真相源，抽函数供测试直测）——缺
/// agents/defaults 键补建空对象；根/agents/defaults 非对象 = Err 诚实拒绝
/// （typed gateway 侧同样拒绝该文件；静默跳过曾产出「写回未变配置 +
/// 照印成功」的假成功）。
fn ensure_agents_defaults(
    cfg: &mut serde_json::Value,
) -> Result<&mut serde_json::Map<String, serde_json::Value>, String> {
    let Some(obj) = cfg.as_object_mut() else {
        return Err(
            "config 根不是 JSON 对象（gateway 同样拒绝该文件）；请修复或重建 config.json 后重试"
                .to_string(),
        );
    };
    if !obj.contains_key("agents") {
        obj.insert("agents".to_string(), serde_json::json!({"defaults": {}}));
    }
    let Some(agents) = obj.get_mut("agents").and_then(|v| v.as_object_mut()) else {
        return Err(
            "config.agents 段不是 JSON 对象（gateway 同样拒绝该文件）；请修复后重试".to_string(),
        );
    };
    if !agents.contains_key("defaults") {
        agents.insert("defaults".to_string(), serde_json::json!({}));
    }
    let Some(defaults) = agents.get_mut("defaults").and_then(|v| v.as_object_mut()) else {
        return Err(
            "config.agents.defaults 段不是 JSON 对象（gateway 同样拒绝该文件）；请修复后重试"
                .to_string(),
        );
    };
    Ok(defaults)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests;
