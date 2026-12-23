//! Scanner command - manage virus scanner engines.
//!
//! Mirrors Go command/scanner.go with subcommand support:
//! list, add, remove, enable, disable, check, install, clamav (install/update/test/info).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use crate::common;

// ---------------------------------------------------------------------------
// Scanner config helpers
// ---------------------------------------------------------------------------

/// Scanner full config (matches Go config.ScannerFullConfig).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ScannerFullConfig {
    #[serde(default)]
    pub enabled: Vec<String>,
    #[serde(default)]
    pub engines: serde_json::Map<String, Value>,
}

impl Default for ScannerFullConfig {
    fn default() -> Self {
        Self {
            enabled: vec![],
            engines: serde_json::Map::new(),
        }
    }
}

/// ClamAV engine config (matches Go config.ClamAVEngineConfig).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClamAVEngineConfig {
    #[serde(default = "default_address")]
    pub address: String,
    #[serde(default)]
    pub url: String,
    #[serde(default, rename = "clamav_path")]
    pub clamav_path: String,
    #[serde(default)]
    pub data_dir: String,
    #[serde(default)]
    pub scan_on_write: bool,
    #[serde(default)]
    pub scan_on_download: bool,
    #[serde(default)]
    pub scan_on_exec: bool,
    #[serde(default = "default_max_file_size")]
    pub max_file_size: u64,
    #[serde(default = "default_update_interval")]
    pub update_interval: String,
    #[serde(default = "default_skip_extensions")]
    pub skip_extensions: Vec<String>,
    #[serde(default)]
    pub state: EngineState,
}

fn default_address() -> String {
    "127.0.0.1:3310".to_string()
}
fn default_max_file_size() -> u64 {
    52428800
}
fn default_update_interval() -> String {
    "24h".to_string()
}
fn default_skip_extensions() -> Vec<String> {
    vec![
        ".txt", ".md", ".json", ".yaml", ".yml", ".toml", ".log", ".css", ".html",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

impl Default for ClamAVEngineConfig {
    fn default() -> Self {
        Self {
            address: default_address(),
            url: String::new(),
            clamav_path: String::new(),
            data_dir: String::new(),
            scan_on_write: true,
            scan_on_download: false,
            scan_on_exec: true,
            max_file_size: default_max_file_size(),
            update_interval: default_update_interval(),
            skip_extensions: default_skip_extensions(),
            state: EngineState::default(),
        }
    }
}

/// Engine state (matches Go config.EngineState).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct EngineState {
    #[serde(default)]
    pub install_status: String,
    #[serde(default)]
    pub install_error: String,
    #[serde(default)]
    pub db_status: String,
    #[serde(default)]
    pub last_install_attempt: String,
    #[serde(default)]
    pub last_db_update: String,
}

/// Load scanner config from file.
fn load_scanner_config(path: &std::path::Path) -> Result<ScannerFullConfig> {
    if path.exists() {
        // read_config_string 剥 BOM（记事本保存的 scanner 配置，BUG-20261103-334 同族）。
        let data = nemesis_utils::fsutil::read_config_string(path)?;
        let cfg: ScannerFullConfig = serde_json::from_str(&data)?;
        Ok(cfg)
    } else {
        Ok(ScannerFullConfig::default())
    }
}

/// Save scanner config to file.
fn save_scanner_config(path: &std::path::Path, cfg: &ScannerFullConfig) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_string_pretty(cfg)?;
    // 统一原子写入（config.scanner.json）。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), data.as_bytes(), 0o600)
        .map_err(anyhow::Error::msg)?;
    Ok(())
}

/// Check if engine name is valid.
fn is_valid_engine(name: &str) -> bool {
    nemesis_security::scanner::available_engines().contains(&name)
}

/// Parse ClamAV engine config from JSON value.
fn parse_engine_config(raw: &Value) -> ClamAVEngineConfig {
    serde_json::from_value(raw.clone()).unwrap_or_default()
}

/// Resolve default tools directory: {workspace}/tools/
fn resolve_tools_dir(security_cfg: &std::path::Path) -> PathBuf {
    // scanner config is at {home}/config/config.scanner.json
    // workspace is {home}/workspace/
    let config_dir = security_cfg.parent().unwrap_or(security_cfg);
    let home_dir = config_dir.parent().unwrap_or(config_dir);
    home_dir.join("workspace").join("tools")
}

/// Look up ClamAV in system PATH, returns directory containing executable.
fn lookup_system_clamav() -> Option<String> {
    // Check common names
    for name in &["clamd", "clamscan", "clamd.exe", "clamscan.exe"] {
        if let Ok(path) = which::which(name)
            && let Some(parent) = path.parent()
        {
            return Some(parent.to_string_lossy().to_string());
        }
    }
    None
}

/// Check if ClamAV executable exists at the given path.
fn check_executables_at_path(dir: &str) -> bool {
    let path = std::path::Path::new(dir);
    for exe in &["clamd", "clamd.exe", "clamscan", "clamscan.exe"] {
        if path.join(exe).exists() {
            return true;
        }
    }
    false
}

/// Re-serialize engine config with updated state and paths.
fn marshal_engine_config(
    raw: &Value,
    state: &EngineState,
    clamav_path: &str,
    data_dir: &str,
) -> Option<Value> {
    let mut cfg = parse_engine_config(raw);
    cfg.state = state.clone();
    if !clamav_path.is_empty() {
        cfg.clamav_path = clamav_path.to_string();
    }
    if !data_dir.is_empty() {
        cfg.data_dir = data_dir.to_string();
    }
    serde_json::to_value(cfg).ok()
}

/// Database file name for ClamAV.
const DATABASE_FILE: &str = "daily.cvd";

// ---------------------------------------------------------------------------
// ScannerAction / ClamavAction - clap subcommands
// ---------------------------------------------------------------------------

#[derive(clap::Subcommand)]
pub enum ScannerAction {
    /// List all scanner engines and their status
    List,
    /// Add or update a scanner engine configuration
    Add {
        /// Engine name (e.g., clamav)
        name: String,
        /// Download URL for the engine
        #[arg(long)]
        url: Option<String>,
        /// Installation directory
        #[arg(long)]
        path: Option<String>,
        /// Connection address (e.g., 127.0.0.1:3310)
        #[arg(long)]
        address: Option<String>,
    },
    /// Remove a scanner engine
    Remove {
        /// Engine name
        name: String,
    },
    /// Enable a scanner engine (deprecated: use `scanner <engine> enable`)
    #[command(hide = true)]
    Enable {
        /// Engine name (e.g., clamav)
        name: String,
    },
    /// Disable a scanner engine (deprecated: use `scanner <engine> disable`)
    #[command(hide = true)]
    Disable {
        /// Engine name
        name: String,
    },
    /// Check install and database status of engines
    Check,
    /// Install all pending enabled engines
    Install {
        /// Installation directory
        #[arg(long)]
        dir: Option<String>,
    },
    /// ClamAV engine operations
    Clamav {
        #[command(subcommand)]
        action: ClamavAction,
    },
}

#[derive(clap::Subcommand)]
pub enum ClamavAction {
    /// Install ClamAV engine (download + configure + database)
    Install {
        /// Force re-install even if already installed
        #[arg(long)]
        force: bool,
        /// Override download URL (default: read from config)
        #[arg(long)]
        url: Option<String>,
        /// Installation directory
        #[arg(long)]
        dir: Option<String>,
    },
    /// Enable ClamAV engine (requires installed)
    Enable,
    /// Disable ClamAV engine
    Disable,
    /// Update ClamAV virus database (run freshclam)
    Update,
    /// Test scan a file
    Test {
        /// File path to scan
        path: String,
    },
    /// Show ClamAV engine information
    Info,
}

// ---------------------------------------------------------------------------
// Command dispatch
// ---------------------------------------------------------------------------

pub async fn run(action: ScannerAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let security_cfg = common::scanner_config_path(&home);

    match action {
        ScannerAction::List => cmd_list(&security_cfg),
        ScannerAction::Add {
            name,
            url,
            path,
            address,
        } => cmd_add(
            &security_cfg,
            &name,
            url.as_deref(),
            path.as_deref(),
            address.as_deref(),
        ),
        ScannerAction::Remove { name } => cmd_remove(&security_cfg, &name),
        ScannerAction::Enable { name } => cmd_enable(&security_cfg, &name),
        ScannerAction::Disable { name } => cmd_disable(&security_cfg, &name),
        ScannerAction::Check => cmd_check(&security_cfg),
        ScannerAction::Install { dir } => cmd_install(&security_cfg, dir.as_deref()).await,
        ScannerAction::Clamav { action } => cmd_clamav(action, &security_cfg).await,
    }
}

// ---------------------------------------------------------------------------
// Subcommand implementations
// ---------------------------------------------------------------------------

/// List all scanner engines and their status (matches Go cmdScannerList).
fn cmd_list(security_cfg: &std::path::Path) -> Result<()> {
    let cfg = load_scanner_config(security_cfg)?;

    let enabled_set: std::collections::HashSet<&str> =
        cfg.enabled.iter().map(|s| s.as_str()).collect();

    println!("\n🔍 Scanner Engines:");
    println!("{}", "-".repeat(70));

    if cfg.engines.is_empty() {
        println!("  No scanner engines configured.");
        println!("  Use 'nemesisbot scanner add <engine>' to add one.");
        return Ok(());
    }

    for (name, raw_cfg) in &cfg.engines {
        let status = if enabled_set.contains(name.as_str()) {
            "enabled"
        } else {
            "disabled"
        };

        let mut parts = Vec::new();
        let engine_cfg = parse_engine_config(raw_cfg);
        if !engine_cfg.address.is_empty() {
            parts.push(format!("address={}", engine_cfg.address));
        }
        if !engine_cfg.state.install_status.is_empty() {
            parts.push(format!("install={}", engine_cfg.state.install_status));
        }
        if !engine_cfg.state.db_status.is_empty() {
            parts.push(format!("db={}", engine_cfg.state.db_status));
        }

        let summary = parts.join(", ");
        println!("  {:<15}  {:<10}  {}", name, status, summary);
    }

    println!("{}", "-".repeat(70));
    println!("  Enabled order: {:?}", cfg.enabled);
    Ok(())
}

/// Add or update a scanner engine (matches Go cmdScannerAdd).
fn cmd_add(
    security_cfg: &std::path::Path,
    name: &str,
    url: Option<&str>,
    path: Option<&str>,
    address: Option<&str>,
) -> Result<()> {
    if !is_valid_engine(name) {
        eprintln!("Unknown engine: {}", name);
        eprintln!(
            "Available: {:?}",
            nemesis_security::scanner::available_engines()
        );
        std::process::exit(1);
    }

    let mut cfg = load_scanner_config(security_cfg)?;

    // If engine already exists, merge new flags into existing config
    if let Some(existing) = cfg.engines.get(name) {
        let mut engine_cfg = parse_engine_config(existing);
        if let Some(v) = url {
            engine_cfg.url = v.to_string();
        }
        if let Some(v) = path {
            engine_cfg.clamav_path = v.to_string();
        }
        if let Some(v) = address {
            engine_cfg.address = v.to_string();
        }
        if let Ok(updated) = serde_json::to_value(engine_cfg) {
            cfg.engines.insert(name.to_string(), updated);
        }
        save_scanner_config(security_cfg, &cfg)?;
        println!("✅ Scanner engine '{}' updated.", name);
        return Ok(());
    }

    // New engine: use defaults + provided flags
    let mut engine_cfg = ClamAVEngineConfig::default();
    if let Some(v) = url {
        engine_cfg.url = v.to_string();
    }
    if let Some(v) = path {
        engine_cfg.clamav_path = v.to_string();
    }
    if let Some(v) = address {
        engine_cfg.address = v.to_string();
    }

    if let Ok(raw) = serde_json::to_value(engine_cfg) {
        cfg.engines.insert(name.to_string(), raw);
    }

    save_scanner_config(security_cfg, &cfg)?;
    println!("✅ Scanner engine '{}' added.", name);
    println!("Configuration saved to: {}", security_cfg.display());
    println!("Use 'nemesisbot scanner enable {}' to enable it.", name);
    Ok(())
}

/// Remove a scanner engine (matches Go cmdScannerRemove).
fn cmd_remove(security_cfg: &std::path::Path, name: &str) -> Result<()> {
    let mut cfg = load_scanner_config(security_cfg)?;

    if !cfg.engines.contains_key(name) {
        eprintln!("Engine '{}' not found in configuration.", name);
        std::process::exit(1);
    }

    cfg.engines.remove(name);
    cfg.enabled.retain(|n| n != name);

    save_scanner_config(security_cfg, &cfg)?;
    println!("🗑️ Scanner engine '{}' removed.", name);
    Ok(())
}

/// Enable a scanner engine (matches Go cmdScannerEnable).
fn cmd_enable(security_cfg: &std::path::Path, name: &str) -> Result<()> {
    let mut cfg = load_scanner_config(security_cfg)?;

    if !cfg.engines.contains_key(name) {
        eprintln!(
            "Engine '{}' not found. Add it first with 'scanner add {}'.",
            name, name
        );
        std::process::exit(1);
    }

    // Check if already enabled
    if cfg.enabled.iter().any(|n| n == name) {
        println!("Engine '{}' is already enabled.", name);
        return Ok(());
    }

    cfg.enabled.push(name.to_string());

    // Set install_status to pending if not already set
    if let Some(raw) = cfg.engines.get(name) {
        let mut engine_cfg = parse_engine_config(raw);
        if engine_cfg.state.install_status.is_empty() {
            engine_cfg.state.install_status = "pending".to_string();
            if let Ok(updated) = serde_json::to_value(engine_cfg) {
                cfg.engines.insert(name.to_string(), updated);
            }
        }
    }

    save_scanner_config(security_cfg, &cfg)?;
    println!("✅ Scanner engine '{}' enabled.", name);
    println!("Enabled engines: {:?}", cfg.enabled);
    Ok(())
}

/// Disable a scanner engine (matches Go cmdScannerDisable).
fn cmd_disable(security_cfg: &std::path::Path, name: &str) -> Result<()> {
    let mut cfg = load_scanner_config(security_cfg)?;

    let original_len = cfg.enabled.len();
    cfg.enabled.retain(|n| n != name);

    if cfg.enabled.len() == original_len {
        println!("Engine '{}' is not enabled.", name);
        return Ok(());
    }

    save_scanner_config(security_cfg, &cfg)?;
    println!("🔓 Scanner engine '{}' disabled.", name);
    println!("Enabled engines: {:?}", cfg.enabled);
    Ok(())
}

/// Check install and database status (matches Go cmdScannerCheck).
/// URL 列展示截断：>40 字节时取前 37 字节加省略号。截断点必须落在
/// char boundary —— URL 允许用户配置非 ASCII（IDN/中文参数），裸 `[..37]`
/// 会 panic（str-slice-multibyte 家族，BUG 台账 #35）。
fn url_display_truncated(url: &str) -> String {
    if url.len() > 40 {
        let cut = nemesis_types::utils::floor_char_boundary(url, 37);
        format!("{}...", &url[..cut])
    } else {
        url.to_string()
    }
}

fn cmd_check(security_cfg: &std::path::Path) -> Result<()> {
    let mut cfg = load_scanner_config(security_cfg)?;

    if cfg.enabled.is_empty() {
        println!("No engines enabled. Use 'scanner <engine> enable' first.");
        return Ok(());
    }

    let enabled_set: std::collections::HashSet<&str> =
        cfg.enabled.iter().map(|s| s.as_str()).collect();

    // Collect all engines (enabled + disabled with config)
    let mut all_names: Vec<String> = cfg.engines.keys().cloned().collect();
    // Sort: enabled first, then alphabetically
    all_names.sort_by(|a, b| {
        let a_en = enabled_set.contains(a.as_str());
        let b_en = enabled_set.contains(b.as_str());
        b_en.cmp(&a_en).then(a.cmp(b))
    });

    println!("\nScanner Engine Status:");
    println!("{}", "-".repeat(90));
    println!(
        "  {:<10} {:<10} {:<12} {:<10} {:<20} URL",
        "Engine", "Status", "Install", "Database", "Address"
    );
    println!("{}", "-".repeat(90));

    let mut changed = false;
    let mut operational = 0u32;

    for name in &all_names {
        let raw = match cfg.engines.get(name) {
            Some(v) => v,
            None => continue,
        };

        let engine_cfg = parse_engine_config(raw);
        let mut state = engine_cfg.state.clone();
        let is_enabled = enabled_set.contains(name.as_str());

        let mut resolved_path = engine_cfg.clamav_path.clone();
        let mut persist_path = String::new();

        if is_enabled {
            if !resolved_path.is_empty() {
                if check_executables_at_path(&resolved_path) {
                    state.install_status = "installed".to_string();
                    state.install_error = String::new();
                } else {
                    state.install_status = "failed".to_string();
                    state.install_error = format!("executable not found at {}", resolved_path);
                }
            } else {
                if let Some(sys_path) = lookup_system_clamav() {
                    resolved_path = sys_path.clone();
                    persist_path = sys_path;
                    state.install_status = "installed".to_string();
                    state.install_error = String::new();
                } else if state.install_status.is_empty() {
                    state.install_status = "pending".to_string();
                }
            }

            // Check database status
            let data_dir = if !engine_cfg.data_dir.is_empty() {
                engine_cfg.data_dir.clone()
            } else if !resolved_path.is_empty() {
                resolved_path.clone()
            } else {
                String::new()
            };

            if !data_dir.is_empty() {
                let db_file = std::path::Path::new(&data_dir)
                    .join("database")
                    .join(DATABASE_FILE);
                if db_file.exists() {
                    state.db_status = "ready".to_string();
                } else {
                    state.db_status = "missing".to_string();
                }
            }

            // Update config
            if let Some(updated) = marshal_engine_config(raw, &state, &persist_path, "") {
                cfg.engines.insert(name.clone(), updated);
                changed = true;
            }
        }

        let status_str = if is_enabled { "enabled" } else { "disabled" };
        let install_str = if state.install_status.is_empty() {
            "-"
        } else {
            &state.install_status
        };
        let db_str = if state.db_status.is_empty() {
            "-"
        } else {
            &state.db_status
        };
        let addr_str = if engine_cfg.address.is_empty() {
            "-"
        } else {
            &engine_cfg.address
        };
        let url_display = url_display_truncated(&engine_cfg.url);

        println!(
            "  {:<10} {:<10} {:<12} {:<10} {:<20} {}",
            name, status_str, install_str, db_str, addr_str, url_display
        );

        if !state.install_error.is_empty() {
            println!("             ^-- error: {}", state.install_error);
        }

        if is_enabled && state.install_status == "installed" && state.db_status == "ready" {
            operational += 1;
        }
    }

    println!("{}", "-".repeat(90));
    println!(
        "{} engine(s), {} operational.",
        all_names.len(),
        operational
    );

    // Save if state changed
    if changed && let Err(e) = save_scanner_config(security_cfg, &cfg) {
        eprintln!("Warning: failed to save updated state: {}", e);
    }

    // Print recommendations
    let mut recommendations = Vec::new();
    for name in &all_names {
        if !enabled_set.contains(name.as_str()) {
            continue;
        }
        if let Some(raw) = cfg.engines.get(name) {
            let engine_cfg = parse_engine_config(raw);
            match engine_cfg.state.install_status.as_str() {
                "pending" => {
                    recommendations.push(format!(
                        "  - Run 'scanner {} install' to install {}",
                        name, name
                    ));
                }
                "failed" => {
                    recommendations.push(format!(
                        "  - Re-run 'scanner {} install' to fix {} installation",
                        name, name
                    ));
                }
                "installed" if engine_cfg.state.db_status == "missing" => {
                    recommendations.push(format!(
                        "  - Run 'scanner {} update' to download virus database",
                        name
                    ));
                }
                _ => {}
            }
        }
    }

    if !recommendations.is_empty() {
        println!("\nRecommendations:");
        for r in &recommendations {
            println!("{}", r);
        }
    }

    Ok(())
}

/// PowerShell 单引号字面量包裹：' → ''（同族先例
/// installer/windows/src/ops.rs ps_quote、nemesis-board backup.rs SQL 同形态）。
/// 含 ' 的路径（Windows 文件名合法字符）裸拼会提前闭合字符串——命令解析
/// 错乱/功能必败。纯字符串逻辑不 cfg 门控，跨平台可测。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn ps_sq(s: &std::ffi::OsStr) -> String {
    format!("'{}'", s.to_string_lossy().replace('\'', "''"))
}

/// Download an engine from a URL and extract it.
/// Returns the path to the directory containing the extracted files.
///
/// (, quality-hardening goal 冲刺) 这里必须用【异步】reqwest
/// Client：本函数唯一调用方 cmd_clamav_install_inner 是 async fn，在
/// run_command 的 tokio runtime 上下文里执行。reqwest::blocking:Client
/// 内部持有一个嵌套 runtime，其 drop 会走 tokio blocking-pool shutdown 的
/// wait() → try_enter_blocking_region() 在 Entered 上下文返回 None →
/// panic "Cannot drop a runtime in a context where blocking is not allowed"
/// （已在同拓扑探针测试中实证：multi_thread rt + block_on + blocking client
/// drop → 必 panic）。旧实现 `scanner clamav install --url...` 会在下载
/// 完成后崩溃。改成异步 client 后无嵌套 runtime，drop 安全。
/// 引擎归档下载客户端：connect 30s + read stall 60s（BUG-20261213-009，
/// 对齐 sandbox download.rs 278 修复的同族形态）。旧 300s 总超时在慢速
/// 网络上被合法慢速流（ClamAV 引擎归档 MB 级）撞死——read_timeout 只
/// 惩罚分片间隔超窗的半死源，不误杀慢速流；体积不设帽的取舍与本 CLI
/// 落盘式下载一致（流式写文件不进内存）。
#[cfg(not(test))]
fn download_engine_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .expect("download engine http client")
}

/// 测试态 400ms：stall 回归测试秒级内完成（download.rs 同款缝）。
#[cfg(test)]
fn download_engine_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(200))
        .read_timeout(Duration::from_millis(400))
        .build()
        .expect("download engine http client")
}

/// 归档解压工具 spawn（unzip / tar）：Windows 挂 CREATE_NO_WINDOW
/// （BUG-20261223-025：release 镜像无 console，console 子进程需抑制新窗口）。
/// 按 cfg 分面成块做尾表达式——外层绑定免 `mut`（Linux 面无 CommandExt
/// 变更路径，外层 `mut` 会被 -D warnings 判 unused_mut）。
fn extract_cmd(program: &str) -> std::process::Command {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        let mut cmd = std::process::Command::new(program);
        cmd.creation_flags(0x0800_0000);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new(program)
    }
}

async fn download_engine(url: &str, target_dir: &std::path::Path) -> Result<String> {
    let file_name = url.split('/').next_back().unwrap_or("engine.zip");
    let archive_path = target_dir.join(file_name);
    let client = download_engine_client();

    let mut response = client
        .get(url)
        .header("User-Agent", "nemesisbot")
        .send()
        .await?;

    if !response.status().is_success() {
        anyhow::bail!("HTTP {}", response.status());
    }

    {
        let mut file = std::fs::File::create(&archive_path)?;
        let mut total_bytes: u64 = 0;
        while let Some(chunk) = response.chunk().await? {
            use std::io::Write;
            file.write_all(&chunk)?;
            total_bytes += chunk.len() as u64;
        }
        println!("    Downloaded {} bytes", total_bytes);
    }

    // Try to extract if it's a zip archive
    let extracted_dir = if file_name.ends_with(".zip") {
        // Try using system unzip command
        let output = extract_cmd("unzip")
            .arg("-o")
            .arg(&archive_path)
            .arg("-d")
            .arg(target_dir)
            .output();

        match output {
            Ok(out) if out.status.success() => {
                let _ = nemesis_utils::fsutil::remove_file_resilient(&archive_path);
                target_dir.to_string_lossy().to_string()
            }
            _ => {
                // Try PowerShell on Windows
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    let ps_cmd = format!(
                        "Expand-Archive -Path {} -DestinationPath {} -Force",
                        ps_sq(archive_path.as_os_str()),
                        ps_sq(target_dir.as_os_str())
                    );
                    // PS 5.1 对坏 zip 的 quirk：异常进 error 流但进程 rc=0
                    // （前手工实证；vs2026 CI 镜像起已改非零退出）
                    // → 退出码不可信，以「目标目录真被解压出内容」为成功判据
                    //（归档本身也落在 target_dir 里，必须排除）：
                    // 静默失败时保留归档走失败分支（用户才有手工解压的退路），
                    // 而不是删掉归档留下一头雾水。
                    let ps_extracted = match std::process::Command::new("powershell")
                        .raw_arg(format!("-NoProfile -Command {}", ps_cmd))
                        // BUG-20261223-025：release 镜像无 console，抑制新窗口
                        .creation_flags(0x0800_0000)
                        .output()
                    {
                        Ok(o) if o.status.success() => std::fs::read_dir(target_dir)
                            .map(|rd| rd.filter_map(Result::ok).any(|e| e.path() != archive_path))
                            .unwrap_or(false),
                        _ => false,
                    };
                    if ps_extracted {
                        let _ = nemesis_utils::fsutil::remove_file_resilient(&archive_path);
                    } else {
                        // Leave as-is, user can extract manually
                        println!(
                            "    Could not auto-extract. Archive at: {}",
                            archive_path.display()
                        );
                    }
                    target_dir.to_string_lossy().to_string()
                }
                #[cfg(not(target_os = "windows"))]
                {
                    println!(
                        "    Could not auto-extract. Archive at: {}",
                        archive_path.display()
                    );
                    target_dir.to_string_lossy().to_string()
                }
            }
        }
    } else if file_name.ends_with(".tar.gz") || file_name.ends_with(".tgz") {
        let output = extract_cmd("tar")
            .args([
                "xzf",
                &archive_path.to_string_lossy(),
                "-C",
                &target_dir.to_string_lossy(),
            ])
            .output();
        if output.is_ok_and(|o| o.status.success()) {
            let _ = nemesis_utils::fsutil::remove_file_resilient(&archive_path);
        }
        target_dir.to_string_lossy().to_string()
    } else {
        // Not an archive, just the downloaded file
        target_dir.to_string_lossy().to_string()
    };

    // Detect actual install path by recursively searching for the executable
    let detected_dir = detect_executable_dir(
        std::path::Path::new(&extracted_dir),
        &["clamd.exe", "clamd", "clamscan.exe", "clamscan"],
    )
    .unwrap_or(extracted_dir);

    Ok(detected_dir)
}

/// Recursively search for a target executable and return its parent directory.
fn detect_executable_dir(dir: &std::path::Path, targets: &[&str]) -> Option<String> {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // Check this subdirectory for target executables
                for exe in targets {
                    if path.join(exe).exists() {
                        return Some(path.to_string_lossy().to_string());
                    }
                }
                // Recurse deeper
                if let Some(found) = detect_executable_dir(&path, targets) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Install all pending enabled engines (matches Go cmdScannerInstall).
async fn cmd_install(security_cfg: &std::path::Path, dir: Option<&str>) -> Result<()> {
    let cfg = load_scanner_config(security_cfg)?;

    if cfg.enabled.is_empty() {
        println!("No engines enabled. Use 'scanner enable <engine>' first.");
        return Ok(());
    }

    for name in &cfg.enabled {
        match name.as_str() {
            "clamav" => cmd_clamav_install_inner(false, None, dir, security_cfg).await?,
            _ => println!("  {} - install not implemented", name),
        }
    }

    println!();
    Ok(())
}

/// ClamAV engine subcommand dispatch.
async fn cmd_clamav(action: ClamavAction, security_cfg: &std::path::Path) -> Result<()> {
    match action {
        ClamavAction::Install { force, url, dir } => {
            cmd_clamav_install_inner(force, url.as_deref(), dir.as_deref(), security_cfg).await
        }
        ClamavAction::Enable => cmd_clamav_enable(security_cfg),
        ClamavAction::Disable => cmd_clamav_disable(security_cfg),
        ClamavAction::Update => cmd_clamav_update(security_cfg).await,
        ClamavAction::Test { path } => cmd_clamav_test(security_cfg, &path).await,
        ClamavAction::Info => cmd_clamav_info(security_cfg).await,
    }
}

/// Enable ClamAV engine with install check (via `scanner clamav enable`).
fn cmd_clamav_enable(security_cfg: &std::path::Path) -> Result<()> {
    let cfg = load_scanner_config(security_cfg)?;
    let raw = cfg
        .engines
        .get("clamav")
        .ok_or_else(|| anyhow::anyhow!("ClamAV not configured. Run 'scanner add clamav' first."))?;
    let engine_cfg = parse_engine_config(raw);

    if engine_cfg.state.install_status != "installed" {
        anyhow::bail!(
            "ClamAV is not installed (status: {}). Run 'scanner clamav install' first.",
            if engine_cfg.state.install_status.is_empty() {
                "none"
            } else {
                &engine_cfg.state.install_status
            }
        );
    }

    cmd_enable(security_cfg, "clamav")
}

/// Disable ClamAV engine (via `scanner clamav disable`).
fn cmd_clamav_disable(security_cfg: &std::path::Path) -> Result<()> {
    cmd_disable(security_cfg, "clamav")
}

/// Core ClamAV install logic, shared by `scanner clamav install` and `scanner install`.
async fn cmd_clamav_install_inner(
    force: bool,
    url_override: Option<&str>,
    dir: Option<&str>,
    security_cfg: &std::path::Path,
) -> Result<()> {
    let mut cfg = load_scanner_config(security_cfg)?;

    let raw = match cfg.engines.get("clamav") {
        Some(v) => v.clone(),
        None => {
            eprintln!("ClamAV engine not found in configuration.");
            eprintln!("Add it first with: nemesisbot scanner add clamav");
            std::process::exit(1);
        }
    };

    let engine_cfg = parse_engine_config(&raw);

    // Check if already installed
    if engine_cfg.state.install_status == "installed" && !force {
        println!(
            "ClamAV already installed (path: {}). Use --force to reinstall.",
            engine_cfg.clamav_path
        );
        return Ok(());
    }

    let mut state = engine_cfg.state.clone();
    state.last_install_attempt = chrono::Local::now().to_rfc3339();

    if force && state.install_status == "installed" {
        println!("Force reinstalling ClamAV...");
        state.install_status = String::new();
    }

    let install_dir = dir.map(String::from).unwrap_or_else(|| {
        resolve_tools_dir(security_cfg)
            .to_string_lossy()
            .to_string()
    });

    println!("Install directory: {}\n", install_dir);

    let mut detected_path = String::new();

    // Step 1: Use configured path if set
    if !engine_cfg.clamav_path.is_empty() {
        detected_path = engine_cfg.clamav_path.clone();
    }

    // Step 2: Check system PATH
    if detected_path.is_empty()
        && let Some(sys_path) = lookup_system_clamav()
    {
        detected_path = sys_path.clone();
        println!("  clamav           found in system PATH: {}", sys_path);
    }

    // Step 3: Download if still not found
    // URL priority: --url override > config url > error
    if detected_path.is_empty() {
        let download_url = url_override.map(String::from).or_else(|| {
            if !engine_cfg.url.is_empty() {
                Some(engine_cfg.url.clone())
            } else {
                None
            }
        });

        match download_url {
            Some(ref url) => {
                println!("  clamav           downloading from {}...", url);
                let download_dir = std::path::Path::new(&install_dir).join("clamav");
                let _ = std::fs::create_dir_all(&download_dir);

                match download_engine(url, &download_dir).await {
                    Ok(extracted_path) => {
                        detected_path = extracted_path;
                        println!("  clamav           downloaded to {}", detected_path);
                    }
                    Err(e) => {
                        println!("  clamav           download failed: {}", e);
                        state.install_status = "failed".to_string();
                        state.install_error = format!("download failed: {}", e);
                        if let Some(updated) = marshal_engine_config(&raw, &state, "", "") {
                            cfg.engines.insert("clamav".to_string(), updated);
                            save_scanner_config(security_cfg, &cfg)?;
                        }
                        return Ok(());
                    }
                }
            }
            None => {
                state.install_status = "failed".to_string();
                state.install_error =
                    "no download URL configured. Use --url or run 'scanner add clamav --url <URL>' first.".to_string();
                println!("  clamav           FAILED: {}", state.install_error);
                if let Some(updated) = marshal_engine_config(&raw, &state, "", "") {
                    cfg.engines.insert("clamav".to_string(), updated);
                    save_scanner_config(security_cfg, &cfg)?;
                }
                return Ok(());
            }
        }
    }

    // Step 4: Validate executables
    if detected_path.is_empty() {
        state.install_status = "failed".to_string();
        state.install_error =
            "no download URL, install path, or system installation found".to_string();
        println!("  clamav           FAILED: not found (no URL, path, or system PATH)");
    } else if !check_executables_at_path(&detected_path) {
        state.install_status = "failed".to_string();
        state.install_error = format!("executable not found at {}", detected_path);
        println!("  clamav           FAILED: {}", state.install_error);
    } else {
        state.install_status = "installed".to_string();
        state.install_error = String::new();
        println!("  clamav           OK (path: {})", detected_path);
    }

    // Step 5: Set DataDir
    let data_dir = if engine_cfg.data_dir.is_empty() && !detected_path.is_empty() {
        detected_path.clone()
    } else {
        engine_cfg.data_dir.clone()
    };

    // Step 6: Generate config files (freshclam.conf, clamd.conf)
    if state.install_status == "installed" && !detected_path.is_empty() {
        let clamav_dir = std::path::Path::new(&detected_path);
        let db_dir = clamav_dir.join("database");
        let log_dir = clamav_dir.join("logs");
        let _ = std::fs::create_dir_all(&log_dir);

        // Generate freshclam.conf
        let freshclam_conf = clamav_dir.join("freshclam.conf");
        match nemesis_security::clamav::config::generate_freshclam_config(
            &db_dir.to_string_lossy(),
            &freshclam_conf.to_string_lossy(),
            &log_dir.join("freshclam.log").to_string_lossy(),
        ) {
            Ok(()) => println!("  clamav           generated freshclam.conf"),
            Err(e) => println!(
                "  clamav           failed to generate freshclam.conf: {}",
                e
            ),
        }

        // Generate clamd.conf
        let clamd_conf = clamav_dir.join("clamd.conf");
        let daemon_config = nemesis_security::clamav::config::DaemonConfig {
            clamav_path: detected_path.clone(),
            config_file: clamd_conf.to_string_lossy().to_string(),
            database_dir: db_dir.to_string_lossy().to_string(),
            listen_addr: if engine_cfg.address.is_empty() {
                "127.0.0.1:3310".to_string()
            } else {
                engine_cfg.address.clone()
            },
            temp_dir: clamav_dir.join("tmp").to_string_lossy().to_string(),
            log_file: log_dir.join("clamd.log").to_string_lossy().to_string(),
            startup_timeout_secs: 120,
        };
        match nemesis_security::clamav::config::generate_clamd_config(&daemon_config) {
            Ok(()) => println!("  clamav           generated clamd.conf"),
            Err(e) => println!("  clamav           failed to generate clamd.conf: {}", e),
        }

        // Step 7: Download virus database using Updater
        if !freshclam_conf.exists() {
            state.db_status = "missing".to_string();
            println!("  clamav           skipped DB update (freshclam.conf not generated)");
        } else {
            println!("  clamav           downloading virus database...");
            let updater = nemesis_security::clamav::updater::Updater::new(
                nemesis_security::clamav::updater::UpdaterConfig {
                    clamav_path: detected_path.clone(),
                    database_dir: db_dir.to_string_lossy().to_string(),
                    config_file: freshclam_conf.to_string_lossy().to_string(),
                    update_interval: Duration::from_secs(0),
                    mirror_urls: vec![],
                },
            );

            match tokio::time::timeout(
                Duration::from_secs(120),
                updater.update(tokio_util::sync::CancellationToken::new(), None),
            )
            .await
            {
                Ok(Ok(())) => {
                    state.db_status = "ready".to_string();
                    state.last_db_update = chrono::Local::now().to_rfc3339();
                    println!("  clamav           virus database ready");
                }
                Ok(Err(e)) => {
                    state.db_status = "missing".to_string();
                    println!("  clamav           virus database download failed: {}", e);
                    println!("  clamav           run 'scanner clamav update' to retry");
                }
                Err(_) => {
                    state.db_status = "missing".to_string();
                    println!("  clamav           virus database download timed out (120s)");
                    println!("  clamav           run 'scanner clamav update' to retry");
                }
            }
        }
    }

    // Step 8: Persist
    if let Some(updated) = marshal_engine_config(&raw, &state, &detected_path, &data_dir) {
        cfg.engines.insert("clamav".to_string(), updated);
        save_scanner_config(security_cfg, &cfg)?;
    }

    println!();
    Ok(())
}

/// Update ClamAV virus database using freshclam (real implementation, fixes BUG).
async fn cmd_clamav_update(security_cfg: &std::path::Path) -> Result<()> {
    let cfg = load_scanner_config(security_cfg)?;

    let raw = match cfg.engines.get("clamav") {
        Some(v) => v,
        None => {
            eprintln!("ClamAV engine not found in configuration.");
            eprintln!("Add it first with: nemesisbot scanner add clamav");
            std::process::exit(1);
        }
    };

    let engine_cfg = parse_engine_config(raw);

    // Resolve clamav path
    let clamav_path = if !engine_cfg.clamav_path.is_empty() {
        engine_cfg.clamav_path.clone()
    } else if let Some(sys_path) = lookup_system_clamav() {
        sys_path
    } else {
        anyhow::bail!("ClamAV not found. Install it first with 'scanner clamav install'");
    };

    let _data_dir = if !engine_cfg.data_dir.is_empty() {
        engine_cfg.data_dir.clone()
    } else {
        clamav_path.clone()
    };

    let clamav_dir = std::path::Path::new(&clamav_path);
    let db_dir = clamav_dir.join("database");

    // Ensure freshclam.conf exists, generate if missing
    let freshclam_conf = clamav_dir.join("freshclam.conf");
    if !freshclam_conf.exists() {
        println!("  Generating freshclam.conf...");
        let log_dir = clamav_dir.join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        nemesis_security::clamav::config::generate_freshclam_config(
            &db_dir.to_string_lossy(),
            &freshclam_conf.to_string_lossy(),
            &log_dir.join("freshclam.log").to_string_lossy(),
        )
        .map_err(|e| anyhow::anyhow!(e))?;
    }

    // Create Updater and run freshclam
    let updater = nemesis_security::clamav::updater::Updater::new(
        nemesis_security::clamav::updater::UpdaterConfig {
            clamav_path: clamav_path.clone(),
            database_dir: db_dir.to_string_lossy().to_string(),
            config_file: freshclam_conf.to_string_lossy().to_string(),
            update_interval: Duration::from_secs(0),
            mirror_urls: vec![],
        },
    );

    println!("  Running freshclam to update virus database...");
    updater
        .update(tokio_util::sync::CancellationToken::new(), None)
        .await
        .map_err(|e| anyhow::anyhow!("freshclam failed: {}", e))?;
    println!("  Virus database updated.");

    // Update config.scanner.json
    let mut full_cfg = load_scanner_config(security_cfg)?;
    if let Some(raw_val) = full_cfg.engines.get("clamav").cloned() {
        let mut ec = parse_engine_config(&raw_val);
        ec.state.db_status = "ready".to_string();
        ec.state.last_db_update = chrono::Local::now().to_rfc3339();
        if ec.clamav_path.is_empty() {
            ec.clamav_path = clamav_path;
        }
        if let Ok(updated) = serde_json::to_value(ec) {
            full_cfg.engines.insert("clamav".to_string(), updated);
            // best-effort：病毒库文件已更新成功，config 状态回写失败不回滚
            // 也不假报失败——但必须留痕（db_status/last_db_update 未持久化，
            // 后续扫描链状态判定会拿旧值）。
            if let Err(e) = save_scanner_config(security_cfg, &full_cfg) {
                eprintln!(
                    "[scanner] WARN: 病毒库状态写回 config.scanner.json 失败（db_status/last_db_update 未持久化）：{e}"
                );
            }
        }
    }

    Ok(())
}

/// Show ClamAV engine information.
async fn cmd_clamav_info(security_cfg: &std::path::Path) -> Result<()> {
    let cfg = load_scanner_config(security_cfg)?;

    let raw = match cfg.engines.get("clamav") {
        Some(v) => v,
        None => {
            eprintln!("ClamAV engine not found in configuration.");
            std::process::exit(1);
        }
    };

    // Create engine instance for runtime info
    let engine = nemesis_security::scanner::create_engine("clamav", raw)
        .map_err(|e| anyhow::anyhow!("Error creating engine: {}", e))?;

    let info = engine.get_info().await;

    println!("\nEngine: {}", info.name);
    println!("{}", "-".repeat(40));
    if !info.version.is_empty() {
        println!("  Version:   {}", info.version);
    }
    if !info.address.is_empty() {
        println!("  Address:   {}", info.address);
    }
    println!("  Ready:     {}", info.ready);
    if !info.start_time.is_empty() {
        println!("  Started:   {}", info.start_time);
    }

    // Show parsed config
    let engine_cfg = parse_engine_config(raw);
    println!("\nConfiguration:");
    println!("  address:          {}", engine_cfg.address);
    println!("  clamav_path:      {}", engine_cfg.clamav_path);
    println!("  data_dir:         {}", engine_cfg.data_dir);
    println!("  url:              {}", engine_cfg.url);
    println!("  install_status:   {}", engine_cfg.state.install_status);
    println!("  db_status:        {}", engine_cfg.state.db_status);

    Ok(())
}

/// Test scan a file using ClamAV engine.
async fn cmd_clamav_test(security_cfg: &std::path::Path, file_path: &str) -> Result<()> {
    let cfg = load_scanner_config(security_cfg)?;

    let raw = match cfg.engines.get("clamav") {
        Some(v) => v,
        None => {
            eprintln!("ClamAV engine not found in configuration.");
            std::process::exit(1);
        }
    };

    let engine = nemesis_security::scanner::create_engine("clamav", raw)
        .map_err(|e| anyhow::anyhow!("Error creating engine: {}", e))?;

    // Start the engine for testing
    if let Err(e) = engine.start().await {
        eprintln!("Warning: Failed to start engine: {}", e);
        println!("Attempting scan anyway (may use existing daemon)...");
    }

    // Wait briefly for engine to be ready
    std::thread::sleep(Duration::from_secs(2));

    if !engine.is_ready().await {
        eprintln!("ClamAV engine is not ready. Make sure the daemon is running.");
        let _ = engine.stop().await;
        std::process::exit(1);
    }

    println!("Scanning: {}", file_path);
    let result = engine.scan_file(std::path::Path::new(file_path)).await;

    let _ = engine.stop().await;

    println!("{}", "-".repeat(40));
    println!("  Engine:   {}", result.engine);
    println!("  Path:     {}", result.path);
    if result.infected {
        println!("  Status:   INFECTED");
        println!("  Virus:    {}", result.virus);
    } else {
        println!("  Status:   CLEAN");
    }

    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests;
