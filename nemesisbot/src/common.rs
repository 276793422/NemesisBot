//! Shared helpers for CLI commands.
//!
//! Provides path resolution, version info, logger initialization,
//! directory copy, and other common utilities.

use std::path::{Path, PathBuf};
use tracing_subscriber::prelude::*;

/// Ensure the directory containing the current executable is in PATH.
///
/// When users launch nemesisbot from a different working directory,
/// the shell tools invoked by the LLM cannot find `nemesisbot.exe`.
/// This function adds the exe's parent to the process PATH if missing.
///
/// Returns `true` if PATH was modified, `false` if already present.
pub fn ensure_exe_in_path() -> bool {
    let exe_dir = match std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        Some(d) => d,
        None => return false,
    };

    let canonical_exe_dir = match std::fs::canonicalize(&exe_dir) {
        Ok(c) => c,
        Err(_) => exe_dir,
    };

    // var_os 而非 var：PATH 存在但含非 UTF-8 字节（Unix 合法；Windows 为
    // 未配对代理对经 WTF-8）时 var() 报 NotUnicode——若与 NotPresent 同臂
    // 处理，下面会把整条用户 PATH 清成只剩 exe 目录（工具解析面静默塌缩，
    // 且与本分支注释「No PATH at all」的前提矛盾）。var_os + lossy：存在
    // 的 PATH 永不进此臂；病态字节降级为 U+FFFD 只损失该条目自身。
    let path_var = match std::env::var_os("PATH") {
        Some(v) => v.to_string_lossy().into_owned(),
        None => {
            // No PATH at all — just set it
            // SAFETY: This runs during gateway startup, single-threaded init phase.
            // No other threads are reading or writing the PATH environment variable.
            unsafe { std::env::set_var("PATH", &canonical_exe_dir) };
            return true;
        }
    };

    let separator = if cfg!(windows) { ';' } else { ':' };

    for entry in path_var.split(separator) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let canonical_entry = std::fs::canonicalize(trimmed);
        if canonical_entry.as_ref().ok() == Some(&canonical_exe_dir) {
            return false;
        }
        // Fallback: direct comparison (canonicalize may fail for missing dirs)
        if Path::new(trimmed) == canonical_exe_dir {
            return false;
        }
    }

    let new_path = if path_var.is_empty() {
        canonical_exe_dir.to_string_lossy().to_string()
    } else {
        format!("{}{}{}", path_var, separator, canonical_exe_dir.display())
    };
    // SAFETY: This runs during gateway startup, single-threaded init phase.
    // No other threads are reading or writing the PATH environment variable.
    unsafe { std::env::set_var("PATH", &new_path) };
    true
}

/// Resolve the NemesisBot home directory.
///
/// 收敛：非 `--local` 分支委托
/// [`nemesis_path::resolve_home_dir`]——此前此处是一份平行
/// 实现，与 crate 侧三处分叉：env 值不展开 `~/`（`NEMESISBOT_HOME=~` 按
/// 字面量落 cwd 下 `~` 目录）、`{exe_dir,cwd}/.nemesisbot` 用 `exists()`
/// 判定（文件占位也误认 home），doc 优先级序还与代码写反。crate 侧版本
/// 修复过 `~<多字节>` panic 且有测试锁，主入口链（CLI/gateway 全部 72 处
/// `resolve_home(` 调用）统一走它。`--local` 分支保留显式传参语义（与
/// 进程级 LOCAL_MODE 全局标志解耦——main.rs 靠它把 `--local` 缝进单例，
/// 见 main.rs set_home_dir 注释）。
pub fn resolve_home(local: bool) -> PathBuf {
    // Priority 1: --local flag
    if local {
        return std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".nemesisbot");
    }
    nemesis_path::resolve_home_dir().unwrap_or_else(nemesis_path::fallback_home_dir)
}

/// Get the config file path.
pub fn config_path(home: &Path) -> PathBuf {
    home.join("config.json")
}

/// Get the workspace directory path.
pub fn workspace_path(home: &Path) -> PathBuf {
    home.join("workspace")
}

/// Get the MCP config file path.
pub fn mcp_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点（CLI / web / forge 三方共用）。
    nemesis_path::resolve_mcp_config_path_in_workspace(&workspace_path(home))
}

/// Get the scanner config file path.
pub fn scanner_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_scanner_config_path_in_workspace(&workspace_path(home))
}

/// Get the security config file path.
pub fn security_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_security_config_path_in_workspace(&workspace_path(home))
}

/// Get the skills config file path.
pub fn skills_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_skills_config_path_in_workspace(&workspace_path(home))
}

/// Get the cluster config file path.
pub fn cluster_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点（CLI / web / cluster 三方共用）。
    nemesis_path::resolve_cluster_config_path_in_workspace(&workspace_path(home))
}

/// Get the QUIC relay config file path（config.quic.json——QUIC 自身全部配置，
/// 与集群解耦）。
pub fn quic_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点（与 cluster_config_path 同款纪律）。
    nemesis_path::resolve_quic_config_path_in_workspace(&workspace_path(home))
}

/// Get the mail infrastructure config file path（config.mail.json——enabled
/// 总闸 + smtp/pop3/client 各段；forge 分文件先例）。
pub fn mail_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点（与 quic_config_path 同款纪律）。
    nemesis_path::resolve_mail_config_path_in_workspace(&workspace_path(home))
}

/// Get the enhanced memory config file path.
pub fn enhanced_memory_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_enhanced_memory_config_path_in_workspace(&workspace_path(home))
}

/// Get the chat config file path.
pub fn chat_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_chat_config_path_in_workspace(&workspace_path(home))
}

/// Get the Forge self-learning config file path.
pub fn forge_config_path(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_forge_config_path_in_workspace(&workspace_path(home))
}

/// Get the CORS config file path.
///
/// 收编：落位 `<workspace>/config/cors.json`（nemesis-path 真相源）。
/// 一次性迁移 legacy `<home>/config/cors.json`（copy-once：新位已存在则不动，
/// legacy 保留——与 hooks.json 迁移同款先例）。
pub fn cors_config_path(home: &Path) -> PathBuf {
    let new_path = nemesis_path::resolve_cors_config_path_in_workspace(&workspace_path(home));
    let legacy = home.join("config").join("cors.json");
    if legacy.is_file() && !new_path.exists() {
        if let Some(parent) = new_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::copy(&legacy, &new_path);
    }
    new_path
}

/// Get the cluster data directory path (`{home}/workspace/cluster/`).
///
/// This is where `peers.toml` and `state.toml` live, matching Go's
/// `workspace/cluster/` layout (NOT `home/cluster/`).
pub fn cluster_dir(home: &Path) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点（集群身份/拓扑/续行快照根目录）。
    nemesis_path::cluster_dir_in_workspace(&workspace_path(home))
}

/// Get the cron store path.
pub fn cron_store_path(home: &Path) -> PathBuf {
    home.join("workspace").join("cron").join("jobs.json")
}

/// Get the sessions directory path (`{home}/workspace/sessions/`).
pub fn sessions_dir(home: &Path) -> PathBuf {
    home.join("workspace").join("sessions")
}

/// Print a check mark or cross.
// Only used by the forge + memory status commands; exclude from builds where
// both are off (e.g. minimal-iot). `, test` keeps it available for its unit
// tests regardless of feature组合 — mirrors `constant_time_eq` below.
#[cfg(any(feature = "forge", feature = "memory", test))]
pub fn status_icon(ok: bool) -> &'static str {
    if ok { "OK" } else { "MISSING" }
}

/// Constant-time comparison to prevent timing attacks.
#[cfg(any(feature = "cluster", test))]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut result: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        result |= x ^ y;
    }
    result == 0
}

/// Format a token for display (show first/last 4 chars).
pub fn format_token(token: &str) -> String {
    if token.is_empty() {
        return "(not set)".to_string();
    }
    if token.len() > 8 {
        let end = nemesis_types::utils::floor_char_boundary(token, 4);
        let start = nemesis_types::utils::ceil_char_boundary(token, token.len() - 4);
        format!("{}...{}", &token[..end], &token[start..])
    } else {
        "***".to_string()
    }
}

/// Version info filled in by build script environment variables.
pub struct VersionInfo {
    pub version: &'static str,
    pub git_commit: &'static str,
    pub build_time: &'static str,
    pub rust_version: &'static str,
}

pub static VERSION_INFO: VersionInfo = VersionInfo {
    // 发布版本真相源：构建脚本 NEMESISBOT_VERSION 注入（git describe tag），
    // 缺席/空 = 回落 cargo 包版本（本地 dev 构建常态）。
    // BUG-20261212-043：此前无条件读 CARGO_PKG_VERSION，脚本注入通道死信
    // （build-android.bat 设了 env 但 build.rs 从不转发，版本恒显包版本）。
    version: match option_env!("NEMESISBOT_VERSION") {
        Some(v) if !v.is_empty() => v,
        _ => env!("CARGO_PKG_VERSION"),
    },
    git_commit: env!("NEMESISBOT_GIT_COMMIT"),
    build_time: env!("NEMESISBOT_BUILD_TIME"),
    rust_version: env!("NEMESISBOT_RUSTC_VERSION"),
};

/// Format the version string with optional git commit.
pub fn format_version() -> String {
    let mut v = VERSION_INFO.version.to_string();
    if !VERSION_INFO.git_commit.is_empty() {
        v = format!("{} (git: {})", v, VERSION_INFO.git_commit);
    }
    v
}

/// Print version (matching Go's PrintVersion output).
#[allow(dead_code)]
pub fn print_version() {
    println!("nemesisbot {}", format_version());
    if !VERSION_INFO.build_time.is_empty() {
        println!("  Build: {}", VERSION_INFO.build_time);
    }
    if !VERSION_INFO.rust_version.is_empty() {
        println!("  Rust: {}", VERSION_INFO.rust_version);
    }
}

/// Print full version and build info (matching Go's PrintVersionInfo).
pub fn print_version_info() {
    println!("nemesisbot {}", format_version());
    if !VERSION_INFO.build_time.is_empty() {
        println!("  Build: {}", VERSION_INFO.build_time);
    }
    if !VERSION_INFO.rust_version.is_empty() {
        println!("  Rust: {}", VERSION_INFO.rust_version);
    }
}

/// Print the main help banner.
///
/// Mirrors Go's `PrintHelp()` with detailed descriptions and sections.
#[allow(dead_code)]
pub fn print_help() {
    println!(
        "nemesisbot - Personal AI Assistant v{}",
        VERSION_INFO.version
    );
    println!();
    println!("Usage: nemesisbot [OPTIONS] <COMMAND>");
    println!();
    println!("Commands:");
    println!("  onboard       Initialize nemesisbot configuration and workspace");
    println!("  agent         Interact with the agent directly");
    println!("  auth          Manage authentication (login, logout, status)");
    println!("  gateway       Start nemesisbot gateway");
    println!("  status        Show nemesisbot status");
    println!("  channel       Manage communication channels (list, enable, disable, status)");
    println!("  cluster       Manage bot cluster (status, config, enable, disable)");
    println!("  cors          Manage CORS configuration (list, add, remove, validate)");
    println!("  model         Manage LLM models (list, add, remove)");
    println!("  cron          Manage scheduled tasks");
    println!("  mcp           Manage MCP servers (list, add, remove, test)");
    println!("  security      Manage security settings (enable, disable, status, config, audit)");
    println!("  log           Manage LLM request logging");
    println!("  migrate       Migrate from OpenClaw to NemesisBot");
    println!("  skills        Manage skills (install, list, remove)");
    println!("  forge         Manage self-learning module (status, reflect, list, evaluate)");
    println!("  workflow      Manage DAG workflows (list, run, status, template)");
    println!("  scanner       Manage virus scanner (enable, check, install)");
    println!("  shutdown      Graceful shutdown");
    println!("  daemon        Run as a background daemon");
    println!("  version       Show version information");
    println!();
    println!("Options:");
    println!("      --local   Use .nemesisbot in current directory");
    println!("  -h, --help    Show help");
    println!("  -V, --version Show version");
    println!();
    println!("Quick Start:");
    println!("  nemesisbot onboard default          # Out-of-box setup (recommended)");
    println!("  nemesisbot onboard default --local  # Out-of-box setup, config in current dir");
    println!("  nemesisbot onboard                  # Step-by-step guided setup");
    println!("  nemesisbot onboard --local          # Step-by-step setup, config in current dir");
    println!();
    println!("  nemesisbot model add --model zhipu/glm-4.7 --key YOUR_KEY --default");
    println!("  nemesisbot gateway                  # Start service");
    println!();
    println!("Scanner Setup:");
    println!("  nemesisbot security scanner enable clamav    # Enable ClamAV engine");
    println!("  nemesisbot security scanner check            # Check installation status");
    println!("  nemesisbot security scanner install          # Download install + virus database");
    println!("  nemesisbot gateway                           # Scanner engines auto-load on start");
    println!();
    println!("Docs: https://github.com/276793422/NemesisBot");
}

// =========================================================================
// Logger initialization
// =========================================================================

/// Install a global panic hook that routes panic information through
/// `tracing::error!` (file log + SSE dashboard + console) in addition to
/// the default stderr output.
///
/// Why: panics don't go through tracing — the default hook only writes to
/// stderr, which is lost when the gateway runs with a hidden window. Worse,
/// a panic inside a `tokio::spawn` task only kills that task (the process
/// keeps running), so the crash would otherwise be invisible in the
/// persistent logs. Real precedent: an axum router build panic in the web
/// task left only a stderr trace (test-case-library).
///
/// The previous hook is preserved and invoked after the tracing record, so
/// stderr behaviour is unchanged. Idempotent via `OnceLock` — both logger
/// init paths call this; the first one wins.
fn install_panic_hook() {
    use std::sync::OnceLock;

    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.set(()).is_err() {
        return;
    }

    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_string();
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_string()
        };
        let location = match info.location() {
            Some(loc) => format!("{}:{}:{}", loc.file(), loc.line(), loc.column()),
            None => "<unknown location>".to_string(),
        };
        tracing::error!(
            "[Panic] thread '{}' panicked at {}: {}",
            thread_name,
            location,
            payload
        );
        prev_hook(info);
    }));
}

/// Initialize a default console logger for simple CLI commands.
///
/// Uses `std::sync::OnceLock` to ensure the subscriber is only installed once.
/// Commands like gateway/agent/daemon call `init_logger_from_config()` instead,
/// which reads the logging section from config.json. This function is for all
/// other commands (status, model, cron, etc.) that just need basic console output.
pub fn ensure_default_logger() {
    use std::sync::OnceLock;

    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        install_panic_hook();
        let _ = tracing_subscriber::fmt()
            .event_format(nemesis_logger::GoStyleFormatter)
            .with_max_level(tracing::Level::INFO)
            .with_writer(std::io::stderr)
            .try_init();
    });
}

/// Bitmask flags returned by `init_logger_from_config`.
pub const LOG_DEBUG: u32 = 1;
pub const LOG_QUIET: u32 = 2;
pub const LOG_NO_CONSOLE: u32 = 4;

/// `logging.general` 段的解析结果（BUG-20261107-007：解析提为纯函数——
/// 装配侧与测试共用同一真相源。此前写侧（log.rs）与读侧（init 装配）各自
/// 维护键表/值表：`enabled` 键写而不读（`log general disable` 宣称生效
/// 实际无效）；`FATAL` 写侧接受、读侧不识（静默落 INFO，宽松方向）。
#[derive(Debug, PartialEq)]
pub(crate) struct GeneralLoggingSettings {
    /// 总开关（`enabled` 键；缺省 true。false = 不装配任何日志层，
    /// 与 `--quiet` 同款早退语义）。
    pub enabled: bool,
    pub enable_console: bool,
    pub level: tracing::Level,
    /// 文件路径（已解析：相对路径锚定 home/workspace）。None = 不装文件层。
    pub file: Option<String>,
}

impl Default for GeneralLoggingSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            enable_console: true,
            level: tracing::Level::INFO,
            file: None,
        }
    }
}

/// 日志级别字符串 → tracing 级别（lenient：未识别落 INFO）。
///
/// `FATAL` 映射 ERROR：tracing 无 FATAL 级，而 CLI（`log general level`）
/// 接受 FATAL 写盘——此前读侧映射表不识该值，静默落 INFO（比 ERROR 宽松
/// 两级，与用户「只要致命错」意图完全相反）。ERROR 是 tracing 可表达的
/// 最严档。
pub(crate) fn resolve_general_level(s: &str) -> tracing::Level {
    match s.to_uppercase().as_str() {
        "DEBUG" | "TRACE" => tracing::Level::DEBUG,
        "INFO" => tracing::Level::INFO,
        "WARN" | "WARNING" => tracing::Level::WARN,
        "ERROR" | "FATAL" => tracing::Level::ERROR,
        _ => tracing::Level::INFO,
    }
}

/// 解析 config 的 `logging.general` 段成 [`GeneralLoggingSettings`]。
///
/// 文件不存在 / 读取失败 / JSON 损坏 / `logging.general` 缺席时整体保持
/// 缺省（与既有 if-let 链语义一致）；单键类型不符时该键跳过（as_bool/
/// as_str 失败 = 保留缺省值）。纯解析：不装 subscriber、不碰全局状态。
pub(crate) fn parse_general_logging(config_path: &Path) -> GeneralLoggingSettings {
    let mut settings = GeneralLoggingSettings::default();
    if !config_path.exists() {
        return settings;
    }
    let Ok(data) = nemesis_utils::fsutil::read_config_string(config_path) else {
        return settings;
    };
    let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&data) else {
        return settings;
    };
    let Some(logging) = cfg.get("logging").and_then(|v| v.get("general")) else {
        return settings;
    };

    if let Some(enabled) = logging.get("enabled").and_then(|v| v.as_bool()) {
        settings.enabled = enabled;
    }
    if let Some(console) = logging.get("enable_console").and_then(|v| v.as_bool()) {
        settings.enable_console = console;
    }
    if let Some(lvl) = logging.get("level").and_then(|v| v.as_str()) {
        settings.level = resolve_general_level(lvl);
    }
    // File path — resolve relative paths against the workspace directory
    // (config_path's parent is the home dir; workspace is home/workspace).
    // This keeps logs in `.nemesisbot/workspace/logs/` regardless of CWD.
    // （BUG-20261201-154）`~` 形态先经 nemesis_config::expand_tilde 展开：
    // `log general file ~/x`（Windows cmd/PowerShell 无 shell 波浪号展开）
    // 此前 `~` 不被识别，按相对路径落 `<home>/workspace/~/x` 字面波浪号
    // 目录——CLI 写侧原样存 `~`、读侧只认绝对/相对两形态的契约缺口。与
    // llm 段运行期解析（request_logger.rs resolve_log_path）同族同修。
    if let Some(fp) = logging.get("file").and_then(|v| v.as_str())
        && !fp.is_empty()
    {
        let expanded = nemesis_config::expand_tilde(fp);
        let p = expanded.as_path();
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            config_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("workspace")
                .join(p)
        };
        settings.file = Some(resolved.to_string_lossy().into_owned());
    }
    settings
}

/// Initialize the logger based on configuration and CLI overrides.
///
/// Reads log configuration from the main config file, then applies
/// CLI argument overrides (`--debug`, `--quiet`, `--no-console`).
///
/// Returns a bitmask of what was overridden:
/// - bit 0 (`LOG_DEBUG`): `--debug` was used
/// - bit 1 (`LOG_QUIET`): `--quiet` was used
/// - bit 2 (`LOG_NO_CONSOLE`): `--no-console` was used
pub fn init_logger_from_config(config_path: &Path, check_args: &[String]) -> u32 {
    // Panic hook first (idempotent): even the --quiet early-return below
    // should not leave panics unwired — the hook degrades to the default
    // stderr behaviour when no subscriber is present.
    install_panic_hook();

    let settings = parse_general_logging(config_path);
    let mut level = settings.level;
    let mut enable_console = settings.enable_console;
    let file_path = settings.file.clone();

    // Check CLI argument overrides
    let mut override_flags: u32 = 0;

    for arg in check_args {
        match arg.as_str() {
            "--quiet" | "-q" => {
                // Completely disable logging
                override_flags |= LOG_QUIET;
            }
            "--no-console" => {
                enable_console = false;
                override_flags |= LOG_NO_CONSOLE;
            }
            "--debug" | "-d" => {
                level = tracing::Level::DEBUG;
                override_flags |= LOG_DEBUG;
            }
            _ => {}
        }
    }

    // Apply configuration
    if override_flags & LOG_QUIET != 0 || !settings.enabled {
        // Quiet mode（CLI --quiet 显式，或 config general.enabled=false——
        // BUG-20261107-007：此前该键写而不读，`log general disable` 宣称
        // 生效实际无效）: use no-op subscriber
        return override_flags;
    }

    // Build the layered subscriber.
    //
    // Architecture:
    //   - GlobalSseLogLayer: always on, forwards every event to the SSE EventHub callback
    //     (installed later by the gateway once the EventHub exists).
    //   - Console layer: stderr + GoStyleFormatter (human-readable text). Enabled when
    //     `enable_console` is true.
    //   - File layer: ResilientRollingWriter (daily rotation) + JsonLinesFormatter. Produces
    //     `nemesisbot.YYYY-MM-DD.log` files where each line is a JSON-serialized SseLogEvent,
    //     byte-identical to what SSE pushes to the dashboard. This is what enables history
    //     loading + seq-based dedup.
    //
    // Layers are collected into a Vec<Box<dyn Layer<Registry>>> so the if/else combinations
    // above don't produce incompatible types.
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::Layer;

    let mut layers: Vec<Box<dyn Layer<Registry> + Send + Sync + 'static>> =
        vec![Box::new(nemesis_logger::GlobalSseLogLayer)];

    if enable_console {
        layers.push(Box::new(
            tracing_subscriber::fmt::layer()
                .event_format(nemesis_logger::GoStyleFormatter)
                .with_writer(std::io::stderr),
        ));
    }

    if let Some(fp) = &file_path {
        let path = std::path::Path::new(fp);
        let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
        // tracing-appender 0.2 only supports (rotation, dir, prefix) — no suffix.
        // Use the file stem as prefix; resulting files are `{stem}.YYYY-MM-DD` (no `.log`
        // extension). Dashboard matches via regex `^{stem}\.\d{4}-\d{2}-\d{2}$` to avoid
        // colliding with any legacy unrotated file.
        let prefix = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("nemesisbot");

        // (, quality-hardening goal 冲刺) 根因：tracing-appender
        // 0.2.5 的 RollingFileAppender::new 内部对日志目录创建失败直接
        // .expect panic（rolling.rs:156）——原先 create_dir_all 失败只 warn
        // 想继续，随后却无条件构造 appender，进程照样 panic（warn-and-
        // continue 意图落空，gateway 启动即崩）。修复：目录创建失败时跳过
        // 文件层，降级为 console-only（文件日志只是增强，不应致命）。
        match std::fs::create_dir_all(dir) {
            Err(e) => {
                eprintln!(
                    "[Logger] Warning: failed to create log directory '{}': {} — file logging disabled, console only",
                    dir.display(),
                    e
                );
            }
            Ok(()) => {
                eprintln!(
                    "[Logger] Logging to file (daily rotation): {}/{}<YYYY-MM-DD>",
                    dir.display(),
                    prefix
                );

                // BUG-2（2026-11-25 远程 home 取证）：tracing-appender 的
                // RollingFileAppender 写失败完全静默且内部 writer 私有不可
                // 恢复——一次 I/O 故障（11-25 20:46 半行截断现场）后日志
                // 管线永久静默、观测全盲。换 nemesis-logger 自带的
                // ResilientRollingWriter：文件形态一致（{prefix}.{YYYY-MM-DD}），
                // 写失败自动 reopen 重试、连续失败转降级（限频 stderr 告警
                // + 定期探活），恢复后写中断标记行（Dashboard 历史可见）。
                let appender = nemesis_logger::ResilientRollingWriter::new(dir, prefix);

                layers.push(Box::new(
                    tracing_subscriber::fmt::layer()
                        .event_format(nemesis_logger::JsonLinesFormatter)
                        .with_writer(appender),
                ));
            }
        }
    }

    let layered = tracing_subscriber::registry()
        .with(layers)
        .with(max_level_filter(level));
    if tracing::subscriber::set_global_default(layered).is_err() {
        // Global subscriber already set (e.g. by a previous call or default logger).
        // This is non-fatal: the existing subscriber will handle logs at whatever
        // level it was configured with.
        eprintln!("[Logger] Warning: global subscriber already set, config-based init skipped");
    }

    override_flags
}

/// Map a `tracing::Level` to its `LevelFilter` equivalent for layered subscriber setup.
fn max_level_filter(level: tracing::Level) -> tracing_subscriber::filter::LevelFilter {
    use tracing_subscriber::filter::LevelFilter;
    match level {
        tracing::Level::TRACE => LevelFilter::TRACE,
        tracing::Level::DEBUG => LevelFilter::DEBUG,
        tracing::Level::INFO => LevelFilter::INFO,
        tracing::Level::WARN => LevelFilter::WARN,
        tracing::Level::ERROR => LevelFilter::ERROR,
    }
}

// =========================================================================
// Interactive mode
// =========================================================================
// [ 死码处置·已删除] run_interactive_mode（原 554-593 行）：
// 全仓库零生产调用方（#[allow(dead_code)] 工具函数，grep 实证仅自身定义），
// 且 stdin 循环在进程内测试无法注入。按用户裁决删除——
// 恢复方式：git 历史本提交前的版本。

// =========================================================================
// Directory copy
// =========================================================================

/// Copy a directory recursively from `src` to `dst`.
#[allow(dead_code)]
pub fn copy_directory(src: &Path, dst: &Path) -> std::io::Result<()> {
    if !src.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Source directory not found: {}", src.display()),
        ));
    }

    std::fs::create_dir_all(dst)?;

    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        // 目录链接环守卫（BUG-20261110-059 同源家族，BUG-20261116-024
        // 横扫补漏）：DirEntry::file_type() 不穿越链接，Path::is_dir()
        // 跟随链接——环下同子树以 loop/loop/... 假路径重复拷贝直到
        // OS 路径上限（届时 copy Err 炸整树）。跳过目录链接；普通
        // symlink 文件照常按内容拷贝。
        if entry.file_type()?.is_symlink() && src_path.is_dir() {
            continue;
        }

        if src_path.is_dir() {
            copy_directory(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }

    Ok(())
}

/// Check if BOOTSTRAP.md exists in the workspace (skip heartbeat).
#[allow(dead_code)]
pub fn should_skip_heartbeat_for_bootstrap(workspace: &Path) -> bool {
    workspace.join("BOOTSTRAP.md").exists()
}

/// ticker/interval 间隔上界（BUG-20261116-001）：config u64/i64 巨值直喂
/// tokio `interval()` 的 Instant 算术防护——missed-tick Delay 路径
/// `Instant + Duration` 对 ≥584 年量级秒数 panic（std time.rs「overflow
/// when adding duration to instant」，tick 线程死 = 兜底循环永久停摆），
/// 准点路径则落 far_future 静默永不 tick（fail-silent）。上界 30 天远低于
/// 算术界，语义 = 荒谬配置诚实退化；与 heartbeat `MAX_INTERVAL_MINUTES`
/// （BUG-20261114-057 同面先例，30 天）对齐。
pub(crate) const MAX_TICK_INTERVAL_SECS: u64 = 30 * 24 * 3600;

/// ticker 间隔收敛：下限 `floor`（防 tokio `interval(0)` panic，保留各位点
/// 既有语义）+ 上界 [`MAX_TICK_INTERVAL_SECS`]。消费点：gateway board 派发
/// sweep / 磁盘水位 watchdog / 广播间隔双臂 / ws ping 间隔。
pub(crate) fn bounded_tick_interval_secs(raw: u64, floor: u64) -> u64 {
    raw.max(floor).min(MAX_TICK_INTERVAL_SECS)
}

#[cfg(test)]
mod tests;

// =========================================================================
// 双击直启：无窗重生
// =========================================================================

/// env 标记：本进程是无窗重生出来的子进程（Windows 双击检测后
/// respawn_detached_and_exit 设置）。子进程据此跳过二次检测。
pub const BARE_CHILD_ENV: &str = "NEMESISBOT_BARE_CHILD";

/// env 标记：双击直启（无参启动）语义——gateway 启动完成后自动打开
/// Dashboard（plugin-ui webview 窗口，缺 dll 回落浏览器）。显式
/// `nemesisbot gateway` 不带此标记（server 语义，不弹窗口）。
pub const BARE_LAUNCH_ENV: &str = "NEMESISBOT_BARE_LAUNCH";

/// 读取并**焚毁**双击直启标记（消费即焚，BUG-20261126-135）。
///
/// 此前消费点只读不焚：标记常驻 gateway 进程 env 且被一切子进程继承
/// （shell 工具的 env sanitize 黑名单只剥凭据后缀族，BARE_LAUNCH 不在
/// 其列；executor 白名单通道虽剥 `NEMESISBOT_*` 但普通 exec 不走）——
/// 双击直启的 gateway 常驻期间，agent 用 exec 工具 spawn 的无参
/// `nemesisbot`（无参 = Gateway 语义）继承标记，其 gateway 装配完成后
/// 误判 bare launch 弹出 Dashboard 窗口，违反「显式 gateway = server
/// 语义不弹窗」的声明契约。焚毁后标记生命期收敛为「单进程消费一次」，
/// gateway 装配完成后 env 中不再存在，后代继承链断掉。
///
/// 返回 true = 本次启动是双击直启语义（调用方弹窗）。
pub fn take_bare_launch_flag() -> bool {
    if std::env::var(BARE_LAUNCH_ENV).is_ok() {
        // SAFETY: 本函数是该标记的唯一读者（消费点单点：gateway run_runtime
        // 装配尾段串行调用一次）；移除发生在读取成功之后，无并发读者可竞态。
        // 进程内其余 env 变更点同惯例（exec_worker console 标记、gateway
        // ctx.rs env 覆盖层均持 SAFETY 注释）。
        unsafe { std::env::remove_var(BARE_LAUNCH_ENV) };
        true
    } else {
        false
    }
}

/// Windows：本进程是否「独占一个新控制台」——双击 exe 的典型形态。
///
/// GetConsoleProcessList == 1：控制台上只挂着本进程（无父 shell）。
/// 从既有终端（cmd/PowerShell/WT）启动时父 shell 也在列表里（≥2）→
/// 不算双击。无控制台（重定向/已 DETACHED/服务）返回 0 → 不算。
#[cfg(target_os = "windows")]
pub fn console_is_solo_fresh() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    let mut buf = [0u32; 16];
    // SAFETY: 传有效缓冲区指针与容量（win32 API 契约）。
    let count = unsafe { GetConsoleProcessList(buf.as_mut_ptr(), 16) };
    count == 1
}

#[cfg(not(target_os = "windows"))]
pub fn console_is_solo_fresh() -> bool {
    false
}

// 【BUG-20261125-074】原 `#[cfg(target_os = "windows")]` 门误位：插函数时
// 粘到了 args_os_to_lossy 头上（它属下方的 Windows 版 try_respawn_detached），
// Linux 面即 E0425（调用点找不到）+ E0428（Windows 版重生函数裸奔与 unix 版
// 重复）。门已归位到 try_respawn_detached；args 收集是跨平台面（Linux argv
// 任意字节正是其 doc 场景），无门。
/// panic-safe CLI 参数收集（核心映射，可注入迭代器供单测构造非 UTF-8 参数）。
///
/// `std::env::args()` 遇非 UTF-8 参数即 panic（Linux argv 是任意字节、
/// Windows UTF-16 可含未配对代理项）——而 main 入口在 clap 解析**之前**
/// 就要做 `--local` 预解析与角色短路检测，panic 发生在 clap 的 args_os
/// 安全解析之前，用户看到的是裸 panic 而非友好报错。统一 args_os +
/// `to_string_lossy` 降级（U+FFFD 替换，与仓库 env::var→var_os 既有
/// 口径同族）：ASCII flag 检测（--local/--multiple）与子命令分派不受
/// 非法字节影响。
pub fn args_os_to_lossy<I>(args: I) -> Vec<String>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    args.into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// 读当前进程 argv（panic-safe 版 `std::env::args().collect()`）。
pub fn collect_args_lossy() -> Vec<String> {
    args_os_to_lossy(std::env::args_os())
}

/// Windows：双击直启的无窗重生——spawn 同参数 DETACHED_PROCESS 子进程
/// （stdio 全 NUL，防 println! 断句柄 panic；env [`BARE_CHILD_ENV`]=1），
/// 返回 true 时调用方立即 exit(0)，父控制台（双击弹出的黑窗）随本进程
/// 退出即灭（~100ms 闪烁是 console 子系统固有，无法避免）。
///
/// 重生失败（极端：exe 被移走/句柄耗尽）返回 false：保留当前控制台继续
/// 跑，比「双击无反应」好——用户至少看得到 gateway 日志。
///
/// 只在「无参/gateway 语义 + 独占新控制台 + 非 BARE_CHILD」时调用
/// （调用方判定，见 main.rs）；其他子命令保持控制台输出（短命 CLI
/// 操作，双击场景下用户需要看到输出）。
// BUG-20261125-074：此门自 args_os_to_lossy 归位至此（见上）。
#[cfg(target_os = "windows")]
pub fn try_respawn_detached() -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return false,
    };
    // 用原始 argv（含 --local 等），子进程按同一套规则重新解析。
    let args: Vec<String> = collect_args_lossy().into_iter().skip(1).collect();

    match Command::new(&exe)
        .args(&args)
        .env(BARE_CHILD_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS)
        .spawn()
    {
        Ok(_) => true,
        Err(e) => {
            eprintln!(
                "[nemesisbot] detached respawn failed ({}): running in this console instead",
                e
            );
            false
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn try_respawn_detached() -> bool {
    false
}

/// vault（计划）：秘密字段引用解析统一 helper。
///
/// vault:/env:/yaml: 前缀经 nemesis-config 全局解析器现查（vault 解析器
/// 由 vault_runtime 在启动路径注入）；字面量原样返回。解析失败 error!
/// （带字段名与根因）并返回空串——消费方按"凭据缺失"响亮失败，绝不把
/// 引用字符串本身当值用。
pub fn resolve_secret_or_empty(raw: &str, field: &str) -> String {
    match nemesis_config::resolve_secret_field(raw, field) {
        // Zeroizing 在此边界解包（副本释放时点由 secure-alloc 兜底擦零）。
        Ok(v) => v.as_str().to_string(),
        Err(e) => {
            tracing::error!("[vault] {field}: 引用解析失败: {e}");
            String::new()
        }
    }
}

/// 鉴权/验证类凭据解析（web.auth_token、websocket.auth_token、line
/// channel_secret 等**用于校验入站请求**的字段）。
///
/// 与 [`resolve_secret_or_empty`] 的差别在失败分支：这类字段空串 =
/// 校验直通（`verify_token` 对空期望值放行任何人）——解析失败若也回
/// 空串，一条坏掉的 `vault:` 引用就把鉴权静默关掉了（fail-open）。这里
/// 失败时回**随机一次性 token**：校验保持开启但无人能匹配（fail-closed），
/// error! 日志带补救指引，用户修复别名重启即恢复。
///
/// 出站类凭据（line.channel_access_token、搜索 api_key）继续用
/// [`resolve_secret_or_empty`]——空值只会让出站失败，天然 fail-closed。
pub fn resolve_auth_token_or_random(raw: &str, field: &str) -> String {
    match nemesis_config::resolve_secret_field(raw, field) {
        // Zeroizing 在此边界解包（副本释放时点由 secure-alloc 兜底擦零）。
        Ok(v) => v.as_str().to_string(),
        Err(e) => {
            let throwaway = uuid::Uuid::new_v4().to_string();
            tracing::error!(
                "[vault] {field}: 引用解析失败——本次启动用一次性随机 token 保持鉴权开启\
                 （fail-closed，所有人都连不上）：{e}"
            );
            throwaway
        }
    }
}

// ---------------------------------------------------------------------------
// SEC-001：本机 → 远程可达模式的凭据引导状态机（隐式，无新增持久字段）
// ---------------------------------------------------------------------------

// BUG-20261130-093：`BOOTSTRAP_WEB_TOKEN` / `is_bootstrap_web_credential`
// 下沉 nemesis-utils `bootstrap` 模块（WS 升级 drive-by 闸需要
// nemesis-web / nemesis-channels 在不依赖主 crate 的前提下判同一引导集；
// 依赖方向 web/channels → utils 合法、→ 主 crate 非法）。`pub use`
// 保持本路径公共 API 与既有引用点零变化；语义文档随下沉迁至 utils。
pub use nemesis_utils::bootstrap::{BOOTSTRAP_WEB_TOKEN, is_bootstrap_web_credential};

/// SEC-001：绑定 host 是否只落回环。返回 `None` = 无法判定（主机名解析
/// 失败或零结果）——调用方放行：绑不上的地址不构成暴露面，让既有 bind
/// 流程自然报错。`0.0.0.0` / `:`（unspecified，绑所有网卡）按非回环处理。
pub fn bind_host_is_loopback(host: &str) -> Option<bool> {
    use std::net::ToSocketAddrs;
    let h = host.trim();
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return Some(ip.is_loopback());
    }
    let addrs: Vec<_> = match (h, 0u16).to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(_) => return None,
    };
    if addrs.is_empty() {
        return None;
    }
    Some(addrs.iter().all(|a| a.ip().is_loopback()))
}

/// SEC-001 网关启动闸（纯函数便于单测）：引导态凭据只允许守护回环控制面。
///
/// - 绑定 host 全回环 → Ok（bootstrap + 回环 = onboard 的合法初始形态）
/// - 绑定 host 非回环且凭据是引导值 → Err（附三条补救指引）
/// - 绑定 host 非回环且凭据已初始化 → Ok（集群/远程场景的正道）
/// - host 解析失败（[`bind_host_is_loopback`] 回 None）→ Ok
///
/// 消费点：gateway 正常启动路径对 `web_bind_and_display_hosts` 返回的
/// **绑定 host** 闸（统一覆盖 0.0.0.0/空/显式 LAN IP 三分支）。web 通道
/// （/ws）与 web server（/api）共用同一监听与同一原始 token 值，此处一闸
/// 双护。websocket 通道是独立监听面，单独过同一闸。`--relay` 纯中继豁免：
/// 不装配 /ws 与 /api/*，控制面闸无对象。
///
/// `field`：报错里如实指认来源配置键（如 `channels.web.auth_token` /
/// `channels.websocket.auth_token`）——两个闸共用本函数，文案不得硬编码
/// 通道名误导排障（真机验证：websocket 闸触发时旧文案错指 web）。
pub fn ensure_control_plane_credential(
    bind_host: &str,
    raw_auth_token: &str,
    field: &str,
) -> Result<(), String> {
    if !is_bootstrap_web_credential(raw_auth_token) {
        return Ok(());
    }
    match bind_host_is_loopback(bind_host) {
        Some(true) => Ok(()),
        Some(false) => Err(format!(
            "SEC-001 拒绝启动：{field} 所在控制面将绑定到非回环地址（{bind_host}），但\
             该 auth_token 仍是引导值（空或默认令牌）——同网段任何设备都能无凭据\
             操作本机 agent。三选一后重启：\n  \
             1) nemesisbot channel web auth-set <你的令牌>（web 通道）\n  \
             2) 手改 config.json 的 {field}\n  \
             3) 填入 vault:/env: 引用（如 vault:web_token）"
        )),
        None => Ok(()), // 解析失败不闸（见 bind_host_is_loopback）
    }
}
