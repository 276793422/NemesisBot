//! Log command - configure LLM and general logging.

use crate::common;
use anyhow::Result;

// ---------------------------------------------------------------------------
// CLI action enums
// ---------------------------------------------------------------------------

#[derive(clap::Subcommand)]
pub enum LogAction {
    /// Manage LLM request/response logging
    Llm {
        #[command(subcommand)]
        action: LlmAction,
    },
    /// Manage general application logging
    General {
        #[command(subcommand)]
        action: GeneralAction,
    },
    /// Enable logging (backward compat alias for llm enable)
    Enable,
    /// Disable logging (backward compat alias for llm disable)
    Disable,
    /// Show all logging status
    Status,
    /// Configure LLM logging detail level and directory
    Config {
        /// Detail level: full, truncated
        #[arg(long)]
        detail_level: Option<String>,
        /// Log directory for LLM request/response files
        #[arg(long)]
        log_dir: Option<String>,
    },
    /// Set log level
    SetLevel {
        /// Log level: DEBUG, INFO, WARN, ERROR
        level: String,
    },
    /// Enable file logging
    EnableFile {
        /// Log file path
        #[arg(long)]
        path: Option<String>,
    },
    /// Disable file logging
    DisableFile,
    /// Enable console logging
    EnableConsole,
    /// Disable console logging
    DisableConsole,
}

#[derive(clap::Subcommand)]
pub enum LlmAction {
    /// Enable LLM logging
    Enable,
    /// Disable LLM logging
    Disable,
    /// Show LLM logging status
    Status,
    /// Configure LLM logging detail level and directory
    Config {
        /// Detail level: full, truncated
        #[arg(long)]
        detail_level: Option<String>,
        /// Log directory for LLM request/response files
        #[arg(long)]
        log_dir: Option<String>,
    },
    /// Set LLM log type: raw (original JSON) or default (Markdown summaries)
    Type {
        /// Log type: raw or default
        log_type: String,
    },
}

#[derive(clap::Subcommand)]
pub enum GeneralAction {
    /// Enable general logging
    Enable,
    /// Disable general logging
    Disable,
    /// Show general logging status
    Status,
    /// Set general log level
    Level {
        /// Log level: DEBUG, INFO, WARN, ERROR, FATAL
        level: String,
    },
    /// Set log file path
    File {
        /// Path to log file
        path: String,
    },
    /// Toggle console logging
    Console,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Expand tilde (~) in paths to home directory.
fn expand_tilde(path: &str) -> String {
    if path.starts_with("~/") || path.starts_with("~\\") {
        if let Some(home) = dirs::home_dir() {
            return format!("{}{}", home.display(), &path[1..]);
        }
    } else if path == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home.to_string_lossy().to_string();
    }
    path.to_string()
}

/// Resolve a path: if not absolute, resolve relative to workspace.
fn resolve_path(path: &str, workspace: &std::path::Path) -> String {
    let expanded = expand_tilde(path);
    let p = std::path::Path::new(&expanded);
    if p.is_absolute() {
        expanded
    } else {
        workspace.join(p).to_string_lossy().to_string()
    }
}

/// Read or create the logging section of config.json.
fn read_logging_config(cfg_path: &std::path::Path) -> Result<serde_json::Value> {
    if cfg_path.exists() {
        let data = nemesis_utils::fsutil::read_config_string(cfg_path)?;
        let cfg: serde_json::Value = serde_json::from_str(&data)?;
        // BUG-20261123-038 同族：`"logging": "x"`/`[]` 等非对象段不回传——
        // 回传会让 cmd_llm_* 的 `logging["llm"] = ...` 补建 IndexMut panic。
        // 非对象段落默认段（读侧收敛）：写回 write_logging_config 时自愈
        // 覆盖坏段（写侧对非对象主配置 loud 拒，BUG-20261228-095）。
        Ok(match cfg.get("logging") {
            Some(v) if v.is_object() => {
                // BUG-20261201-112：对象段缺 general/llm 键时补默认段——
                // 下游全部 mutation 臂是 `get_mut("general").and_then(
                // as_object_mut())` 无 ensure 形态，缺键 = 静默跳过 → 原样
                // 写回 → 照印成功（`log general disable` 假成功，而运行时
                // 缺段按 parse_general_logging 默认 enabled——关日志永远
                // 关不掉）。读侧漏斗单点补齐，写回即自愈落盘。
                let mut v = v.clone();
                if let Some(obj) = v.as_object_mut() {
                    let defaults = default_logging_config();
                    // 缺键补默认段；同族：段存在但非对象（"general":"x" /
                    // [] / null）同样替换为默认段——mutation 臂的
                    // as_object_mut() 对非对象段照旧静默跳过，漏斗若只补
                    // 缺键会漏掉这形态。既有对象段原样保留（子键不补——
                    // mutation 臂在段级操作，对象段必达）。
                    for key in ["general", "llm"] {
                        let slot = obj.entry(key).or_insert_with(|| defaults[key].clone());
                        if !slot.is_object() {
                            *slot = defaults[key].clone();
                        }
                    }
                }
                v
            }
            _ => default_logging_config(),
        })
    } else {
        Ok(default_logging_config())
    }
}

/// Default logging configuration.
fn default_logging_config() -> serde_json::Value {
    serde_json::json!({
        "llm": {
            "enabled": false,
            // 出厂裁拍 = 精简档（BUG-20261209-027，与模板/typed 缺省同值）。
            "detail_level": "truncated",
            "log_dir": "logs/request_logs"
        },
        "general": {
            "enabled": true,
            "level": "INFO",
            // 与出厂模板同值：CLI 物化 logging 段不得让文件层缺席（模板
            // 显式装配——迁移/CLI 路径与 onboard 不得分叉，BUG-20261209-027）。
            "file": "logs/gateway/nemesisbot.log",
            "console": true,
            "enable_console": true
        }
    })
}

/// Persist the logging section back into config.json. BUG-20261228-095：
/// 顶层 null 升格；非对象 loud 拒——此前 if-let 静默跳过写键却照常重写
/// 文件并返回 Ok（「已启用/已禁用」假成功）。
fn write_logging_config(cfg_path: &std::path::Path, logging: &serde_json::Value) -> Result<()> {
    let mut cfg: serde_json::Value = if cfg_path.exists() {
        let data = nemesis_utils::fsutil::read_config_string(cfg_path)?;
        serde_json::from_str(&data)?
    } else {
        serde_json::json!({})
    };
    if cfg.is_null() {
        cfg = serde_json::json!({});
    }
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("config.json 顶层不是 JSON 对象（写拒绝，文件未动）"))?;
    obj.insert("logging".to_string(), logging.clone());

    let dir = cfg_path.parent().unwrap();
    let _ = std::fs::create_dir_all(dir);
    // 统一原子写入（logging 段在主配置）。
    nemesis_utils::write_file_atomic(
        &cfg_path.to_string_lossy(),
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        0o600,
    )
    .map_err(anyhow::Error::msg)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// LLM logging sub-commands
// ---------------------------------------------------------------------------

fn cmd_llm_enable(cfg_path: &std::path::Path, workspace: &std::path::Path) -> Result<()> {
    let mut logging = read_logging_config(cfg_path)?;

    // Ensure llm section exists with defaults
    if logging.get("llm").is_none() {
        logging["llm"] = serde_json::json!({
            "enabled": false,
            // 缺席填充 = 出厂精简档（BUG-20261209-027）：enable 不等于
            // 显式选全量档，缺席键不逬 full。
            "detail_level": "truncated",
            "log_dir": "logs/request_logs"
        });
    }

    if let Some(llm) = logging.get_mut("llm").and_then(|v| v.as_object_mut()) {
        llm.insert("enabled".to_string(), serde_json::Value::Bool(true));
        // Set defaults if empty
        if llm
            .get("log_dir")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty()
        {
            llm.insert(
                "log_dir".to_string(),
                serde_json::Value::String("logs/request_logs".to_string()),
            );
        }
        if llm
            .get("detail_level")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty()
        {
            llm.insert(
                "detail_level".to_string(),
                serde_json::Value::String("truncated".to_string()),
            );
        }
    }

    write_logging_config(cfg_path, &logging)?;

    let log_dir = logging
        .get("llm")
        .and_then(|l| l.get("log_dir"))
        .and_then(|v| v.as_str())
        .unwrap_or("logs/request_logs");
    let detail = logging
        .get("llm")
        .and_then(|l| l.get("detail_level"))
        .and_then(|v| v.as_str())
        .unwrap_or("truncated");

    let display_dir = resolve_path(log_dir, workspace);

    // Create log directory
    let _ = std::fs::create_dir_all(&display_dir);

    println!("📋 LLM request logging enabled");
    println!("  Log directory: {}", display_dir);
    println!("  Detail level:  {}", detail);
    Ok(())
}

fn cmd_llm_disable(cfg_path: &std::path::Path) -> Result<()> {
    let mut logging = read_logging_config(cfg_path)?;
    if let Some(llm) = logging.get_mut("llm").and_then(|v| v.as_object_mut()) {
        llm.insert("enabled".to_string(), serde_json::Value::Bool(false));
    }
    write_logging_config(cfg_path, &logging)?;
    println!("🔇 LLM logging disabled.");
    Ok(())
}

fn cmd_llm_status(cfg_path: &std::path::Path, workspace: &std::path::Path) -> Result<()> {
    let logging = read_logging_config(cfg_path)?;
    let llm = logging.get("llm");

    println!("📋 LLM Request Logging Status:");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

    if let Some(llm) = llm {
        let enabled = llm
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut log_dir = llm
            .get("log_dir")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut detail = llm
            .get("detail_level")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Apply defaults if empty
        if log_dir.is_empty() {
            log_dir = "logs/request_logs".to_string();
        }
        if detail.is_empty() {
            // 展示面与 typed 缺席语义同值（BUG-20261209-027 精简档裁拍）。
            detail = "truncated".to_string();
        }

        let resolved_dir = resolve_path(&log_dir, workspace);

        println!(
            "  Status:        {}",
            if enabled { "Enabled" } else { "Disabled" }
        );
        println!("  Log Directory: {}", resolved_dir);
        println!("  Detail Level:  {}", detail);
        println!("  Config File:   {}", cfg_path.display());
        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

        // Show recent log directories if enabled
        if enabled {
            let dir_path = std::path::Path::new(&resolved_dir);
            if dir_path.exists() {
                let mut entries: Vec<_> = std::fs::read_dir(dir_path)?
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                    .collect();
                entries.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
                let recent: Vec<_> = entries.iter().take(5).collect();

                if !recent.is_empty() {
                    println!();
                    println!("  Recent Logs:");
                    for entry in &recent {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if let Ok(files) = std::fs::read_dir(entry.path()) {
                            let file_list: Vec<_> = files
                                .filter_map(|f| f.ok())
                                .filter(|f| f.file_type().map(|t| t.is_file()).unwrap_or(false))
                                .collect();
                            let count = file_list.len();
                            let total_size: u64 = file_list
                                .iter()
                                .filter_map(|f| f.metadata().ok().map(|m| m.len()))
                                .sum();
                            let size_kb = total_size as f64 / 1024.0;
                            println!("    {} ({} files, {:.1} KB)", name, count, size_kb);
                        }
                    }
                }
            }
        }
    } else {
        println!("  Status:        Disabled");
        println!("  Using defaults: detail_level=truncated, log_dir=logs/request_logs");
        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    }
    Ok(())
}

fn cmd_llm_config(
    cfg_path: &std::path::Path,
    workspace: &std::path::Path,
    detail_level: Option<&str>,
    log_dir: Option<&str>,
) -> Result<()> {
    let mut logging = read_logging_config(cfg_path)?;
    let mut changed = false;

    // Ensure llm section exists
    if logging.get("llm").is_none() {
        logging["llm"] = serde_json::json!({
            "enabled": false,
            // 缺席填充 = 出厂精简档（BUG-20261209-027）。
            "detail_level": "truncated",
            "log_dir": "logs/request_logs"
        });
    }

    if let Some(detail_level) = detail_level {
        // 校验+解析同一真相源：typed LlmDetailLevel::parse（手写 valid 表退役）。
        let level = match nemesis_config::LlmDetailLevel::parse(detail_level) {
            Ok(v) => v,
            Err(msg) => {
                println!("{msg}");
                std::process::exit(1);
            }
        };
        if let Some(llm) = logging.get_mut("llm").and_then(|v| v.as_object_mut()) {
            llm.insert(
                "detail_level".to_string(),
                serde_json::Value::String(level.as_str().to_string()),
            );
        }
        changed = true;
    }

    if let Some(log_dir) = log_dir {
        let resolved = resolve_path(log_dir, workspace);
        if let Some(llm) = logging.get_mut("llm").and_then(|v| v.as_object_mut()) {
            llm.insert(
                "log_dir".to_string(),
                serde_json::Value::String(resolved.clone()),
            );
        }
        // Create directory if it doesn't exist
        let _ = std::fs::create_dir_all(&resolved);
        changed = true;
    }

    if changed {
        write_logging_config(cfg_path, &logging)?;

        let current_detail = logging
            .get("llm")
            .and_then(|l| l.get("detail_level"))
            .and_then(|v| v.as_str())
            .unwrap_or("truncated");
        let current_dir = logging
            .get("llm")
            .and_then(|l| l.get("log_dir"))
            .and_then(|v| v.as_str())
            .unwrap_or("logs/request_logs");

        println!("⚙️ Configuration updated");
        println!("  Detail level: {}", current_detail);
        println!("  Log directory: {}", current_dir);
    } else {
        println!("No changes specified. Use --detail-level or --log-dir.");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// General logging sub-commands
// ---------------------------------------------------------------------------

fn cmd_llm_type(cfg_path: &std::path::Path, log_type: &str) -> Result<()> {
    match log_type {
        "raw" => {
            let mut logging = read_logging_config(cfg_path)?;
            if logging.get("llm").is_none() {
                logging["llm"] = serde_json::json!({
                    "enabled": false,
                    // 缺席填充 = 出厂精简档（BUG-20261209-027）。
                    "detail_level": "truncated",
                    "log_dir": "logs/request_logs",
                    "save_raw": true
                });
            }
            if let Some(llm) = logging.get_mut("llm").and_then(|v| v.as_object_mut()) {
                llm.insert("save_raw".to_string(), serde_json::Value::Bool(true));
            }
            write_logging_config(cfg_path, &logging)?;
            println!("LLM log type: raw (original JSON)");
        }
        "default" => {
            let mut logging = read_logging_config(cfg_path)?;
            if let Some(llm) = logging.get_mut("llm").and_then(|v| v.as_object_mut()) {
                llm.insert("save_raw".to_string(), serde_json::Value::Bool(false));
            }
            write_logging_config(cfg_path, &logging)?;
            println!("LLM log type: default (Markdown summaries)");
        }
        other => {
            anyhow::bail!("Unknown log type: {}. Valid: raw, default", other);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// General logging sub-commands (continued)
// ---------------------------------------------------------------------------

fn cmd_general_enable(cfg_path: &std::path::Path) -> Result<()> {
    let mut logging = read_logging_config(cfg_path)?;
    if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
        general.insert("enabled".to_string(), serde_json::Value::Bool(true));
    }
    write_logging_config(cfg_path, &logging)?;
    println!("✅ General logging enabled.");
    Ok(())
}

fn cmd_general_disable(cfg_path: &std::path::Path) -> Result<()> {
    let mut logging = read_logging_config(cfg_path)?;
    if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
        general.insert("enabled".to_string(), serde_json::Value::Bool(false));
    }
    write_logging_config(cfg_path, &logging)?;
    println!("🔇 General logging disabled.");
    Ok(())
}

fn cmd_general_status(cfg_path: &std::path::Path) -> Result<()> {
    let logging = read_logging_config(cfg_path)?;
    let general = logging.get("general");

    println!("📋 General Logging Status:");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    if let Some(g) = general {
        let enabled = g.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
        let level = g.get("level").and_then(|v| v.as_str()).unwrap_or("INFO");
        let file = g.get("file").and_then(|v| v.as_str()).unwrap_or("");
        let console = g
            .get("enable_console")
            .and_then(|v| v.as_bool())
            .or_else(|| g.get("console").and_then(|v| v.as_bool()))
            .unwrap_or(true);
        println!(
            "  Status:  {}",
            if enabled { "Enabled" } else { "Disabled" }
        );
        println!("  Level:   {}", level);
        println!(
            "  Console: {}",
            if console { "enabled" } else { "disabled" }
        );
        println!(
            "  File:    {}",
            if file.is_empty() { "(none)" } else { file }
        );
    } else {
        println!("  Status:  Enabled");
        println!("  Level:   INFO");
        println!("  Console: enabled");
        println!("  File:    (none)");
    }
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    Ok(())
}

fn cmd_general_level(cfg_path: &std::path::Path, level: &str) -> Result<()> {
    let valid_levels = ["DEBUG", "INFO", "WARN", "ERROR", "FATAL", "TRACE"];
    let upper = level.to_uppercase();
    if !valid_levels.contains(&upper.as_str()) {
        // （BUG-20261201-155）非法输入诚实失败退码 1——同文件 cmd_llm_type
        // （bail）与 cmd_llm_config（exit(1)）两兄弟臂都是退码 1，本臂此前
        // print+Ok(()) 退码 0：自动化按退码判成败时非法输入被当成功。
        anyhow::bail!("Invalid level: {}. Valid levels: {:?}", level, valid_levels);
    }
    let mut logging = read_logging_config(cfg_path)?;
    if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
        general.insert(
            "level".to_string(),
            serde_json::Value::String(upper.clone()),
        );
    }
    write_logging_config(cfg_path, &logging)?;
    println!("General log level set to: {}", upper);
    Ok(())
}

fn cmd_general_file(cfg_path: &std::path::Path, path: &str) -> Result<()> {
    let mut logging = read_logging_config(cfg_path)?;
    if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
        general.insert(
            "file".to_string(),
            serde_json::Value::String(path.to_string()),
        );
    }
    write_logging_config(cfg_path, &logging)?;
    println!("General log file set to: {}", path);
    Ok(())
}

fn cmd_general_console(cfg_path: &std::path::Path) -> Result<()> {
    let mut logging = read_logging_config(cfg_path)?;
    let current = logging
        .get("general")
        .and_then(|g| g.get("enable_console").and_then(|v| v.as_bool()))
        .or_else(|| {
            logging
                .get("general")
                .and_then(|g| g.get("console").and_then(|v| v.as_bool()))
        })
        .unwrap_or(true);
    let new_val = !current;

    if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
        general.insert(
            "enable_console".to_string(),
            serde_json::Value::Bool(new_val),
        );
        general.insert("console".to_string(), serde_json::Value::Bool(new_val));
    }
    write_logging_config(cfg_path, &logging)?;
    println!(
        "Console logging {}.",
        if new_val { "enabled" } else { "disabled" }
    );
    Ok(())
}

/// Show all logging status (top-level `log status` command).
fn cmd_all_status(cfg_path: &std::path::Path, workspace: &std::path::Path) -> Result<()> {
    cmd_llm_status(cfg_path, workspace)?;
    println!();
    cmd_general_status(cfg_path)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Main dispatch
// ---------------------------------------------------------------------------

pub fn run(action: LogAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let cfg_path = common::config_path(&home);
    let workspace = common::workspace_path(&home);

    match action {
        LogAction::Llm { action } => match action {
            LlmAction::Enable => cmd_llm_enable(&cfg_path, &workspace)?,
            LlmAction::Disable => cmd_llm_disable(&cfg_path)?,
            LlmAction::Status => cmd_llm_status(&cfg_path, &workspace)?,
            LlmAction::Config {
                detail_level,
                log_dir,
            } => cmd_llm_config(
                &cfg_path,
                &workspace,
                detail_level.as_deref(),
                log_dir.as_deref(),
            )?,
            LlmAction::Type { log_type } => cmd_llm_type(&cfg_path, &log_type)?,
        },
        LogAction::General { action } => match action {
            GeneralAction::Enable => cmd_general_enable(&cfg_path)?,
            GeneralAction::Disable => cmd_general_disable(&cfg_path)?,
            GeneralAction::Status => cmd_general_status(&cfg_path)?,
            GeneralAction::Level { level } => cmd_general_level(&cfg_path, &level)?,
            GeneralAction::File { path } => cmd_general_file(&cfg_path, &path)?,
            GeneralAction::Console => cmd_general_console(&cfg_path)?,
        },
        // Backward compat aliases
        LogAction::Enable => cmd_llm_enable(&cfg_path, &workspace)?,
        LogAction::Disable => cmd_llm_disable(&cfg_path)?,
        // Top-level status shows everything
        LogAction::Status => cmd_all_status(&cfg_path, &workspace)?,
        // Top-level config mutates LLM settings
        LogAction::Config {
            detail_level,
            log_dir,
        } => cmd_llm_config(
            &cfg_path,
            &workspace,
            detail_level.as_deref(),
            log_dir.as_deref(),
        )?,
        LogAction::SetLevel { level } => cmd_general_level(&cfg_path, &level)?,
        LogAction::EnableFile { path } => {
            let file_path = path.unwrap_or_else(|| "logs/gateway/nemesisbot.log".to_string());
            let mut logging = read_logging_config(&cfg_path)?;
            if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
                general.insert(
                    "file".to_string(),
                    serde_json::Value::String(file_path.clone()),
                );
            }
            write_logging_config(&cfg_path, &logging)?;
            let _ = std::fs::create_dir_all(
                std::path::Path::new(&file_path)
                    .parent()
                    .unwrap_or(std::path::Path::new(".")),
            );
            println!("📝 File logging enabled: {}", file_path);
        }
        LogAction::DisableFile => {
            let mut logging = read_logging_config(&cfg_path)?;
            if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
                general.insert("file".to_string(), serde_json::Value::String(String::new()));
            }
            write_logging_config(&cfg_path, &logging)?;
            println!("🔇 File logging disabled.");
        }
        LogAction::EnableConsole => {
            let mut logging = read_logging_config(&cfg_path)?;
            if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
                general.insert("enable_console".to_string(), serde_json::Value::Bool(true));
                general.insert("console".to_string(), serde_json::Value::Bool(true));
            }
            write_logging_config(&cfg_path, &logging)?;
            println!("🖥️ Console logging enabled.");
        }
        LogAction::DisableConsole => {
            let mut logging = read_logging_config(&cfg_path)?;
            if let Some(general) = logging.get_mut("general").and_then(|v| v.as_object_mut()) {
                general.insert("enable_console".to_string(), serde_json::Value::Bool(false));
                general.insert("console".to_string(), serde_json::Value::Bool(false));
            }
            write_logging_config(&cfg_path, &logging)?;
            println!("🔇 Console logging disabled.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
