//! Virus Scanner Interface
//!
//! Defines:
//! - `VirusScanner` trait and `ScanResult`
//! - `ScanChain` -- multi-engine scanner chain with extension-based filtering
//! - `ExtensionRules` -- file extension allow/deny lists
//! - `StubScanner` -- no-op placeholder
//! - Engine registry (`create_engine`, `available_engines`)
//! - `ScanChainResult` -- aggregated scan result from multiple engines
//! - `DatabaseStatus`, `EngineInfo` -- engine metadata types

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::RwLock;
use tracing::{debug, warn};

// ---------------------------------------------------------------------------
// Status constants
// ---------------------------------------------------------------------------

/// 引擎库下载 stall 检测窗（BUG-20261101-278）——见 ClamAVEngine::download
/// 内注释。测试态 400ms：stall 回归测试经真实 download() 跑，等待必须秒级。
#[cfg(not(test))]
const DOWNLOAD_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(test)]
const DOWNLOAD_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

/// 下载体硬上限（BUG-20261123-026）：官方 win x64 便携包 ~220MB 压缩，
/// 1GiB ≈ 4.5x 余量。`scanner add clamav --url` 允许任意第三方镜像
/// （国内镜像常态），镜像被劫持/恶意 URL 的「无限流」会把
/// `clamav-download.zip` 灌满整盘——家族纪律（BUG-20261114-059 同哲学）：
/// 网络来源必须有界，在撑爆磁盘**之前**拒绝，与 Content-Length 无关
/// （header 可撒谎/缺席）。测试态 64KB：回归锁用小封顶实测超限拒绝。
#[cfg(not(test))]
const DOWNLOAD_MAX_BYTES: u64 = 1024 * 1024 * 1024;
#[cfg(test)]
const DOWNLOAD_MAX_BYTES: u64 = 64 * 1024;

/// 解压总量硬上限：官方包解压 ~500-600MB，2GiB 足够任何真实发行版。
/// `enclosed_name` 只防路径穿越不防解压炸弹（42.zip 类：压缩体极小、
/// 解压后 TB 级灌盘）——逐块流式累计，超限在读入过程中断（同
/// clawhub 分块预算拷贝形态），部分文件清理后拒绝。
const EXTRACT_TOTAL_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Install status constants.
pub const INSTALL_STATUS_PENDING: &str = "pending";
pub const INSTALL_STATUS_INSTALLED: &str = "installed";
pub const INSTALL_STATUS_FAILED: &str = "failed";

/// Database status constants.
pub const DB_STATUS_MISSING: &str = "missing";
pub const DB_STATUS_READY: &str = "ready";
pub const DB_STATUS_STALE: &str = "stale";

// ---------------------------------------------------------------------------
// Engine state types (mirrored from nemesis-config for self-containment)
// ---------------------------------------------------------------------------

/// Engine state tracking for scanner engines.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineState {
    /// Install status: "pending", "installed", or "failed".
    #[serde(default)]
    pub install_status: String,
    /// Last install error message.
    #[serde(default)]
    pub install_error: String,
    /// Timestamp of last install attempt.
    #[serde(default)]
    pub last_install_attempt: String,
    /// Database status: "missing", "ready", or "stale".
    #[serde(default)]
    pub db_status: String,
    /// Timestamp of last database update.
    #[serde(default)]
    pub last_db_update: String,
}

/// ClamAV-specific engine configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClamAVEngineConfig {
    /// Download URL for ClamAV distribution.
    #[serde(default)]
    pub url: String,
    /// Path to ClamAV installation directory.
    #[serde(default)]
    pub clamav_path: String,
    /// TCP address for the ClamAV daemon.
    #[serde(default)]
    pub address: String,
    /// Whether to scan files on write.
    #[serde(default)]
    pub scan_on_write: bool,
    /// Whether to scan files on download.
    #[serde(default)]
    pub scan_on_download: bool,
    /// Whether to scan files on execution.
    #[serde(default)]
    pub scan_on_exec: bool,
    /// File extensions to scan (whitelist).
    #[serde(default)]
    pub scan_extensions: Vec<String>,
    /// File extensions to skip (blacklist).
    #[serde(default)]
    pub skip_extensions: Vec<String>,
    /// Maximum file size to scan in bytes.
    #[serde(default)]
    pub max_file_size: i64,
    /// Database update interval.
    #[serde(default)]
    pub update_interval: String,
    /// Data directory for ClamAV databases.
    #[serde(default)]
    pub data_dir: String,
    /// Engine state tracking.
    #[serde(default)]
    pub state: EngineState,
}
// ---------------------------------------------------------------------------

/// Result of a single scan operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    /// File path (if applicable).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// `true` if malware was detected.
    pub infected: bool,
    /// Name of the detected virus/threat.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub virus: String,
    /// Raw output from the scanner engine.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub raw: String,
    /// Name of the engine that produced this result.
    pub engine: String,
    /// Duration of the scan (human-readable).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub duration: String,
}

impl ScanResult {
    /// Convenience: create a clean result.
    pub fn clean() -> Self {
        Self {
            path: String::new(),
            infected: false,
            virus: String::new(),
            raw: String::new(),
            engine: String::new(),
            duration: String::new(),
        }
    }

    /// Create a clean result attributed to a specific engine.
    pub fn clean_from(engine: &str) -> Self {
        Self {
            path: String::new(),
            infected: false,
            virus: String::new(),
            raw: String::new(),
            engine: engine.to_string(),
            duration: String::new(),
        }
    }

    /// Create a clean result with a specific path.
    pub fn clean_with_path(engine: &str, path: &str) -> Self {
        Self {
            path: path.to_string(),
            infected: false,
            virus: String::new(),
            raw: String::new(),
            engine: engine.to_string(),
            duration: String::new(),
        }
    }

    /// Create a result with a detected threat.
    pub fn with_threats(engine: &str, virus: &str, path: &str) -> Self {
        Self {
            path: path.to_string(),
            infected: true,
            virus: virus.to_string(),
            raw: String::new(),
            engine: engine.to_string(),
            duration: String::new(),
        }
    }

    /// Returns true when the scanned subject is malware-free.
    pub fn is_clean(&self) -> bool {
        !self.infected
    }

    /// Merge another result into this one. If either has threats, the result is not clean.
    pub fn merge(&mut self, other: &ScanResult) {
        if other.infected {
            self.infected = true;
            if self.virus.is_empty() {
                self.virus = other.virus.clone();
            }
            if self.engine.is_empty() {
                self.engine = other.engine.clone();
            }
        }
        if self.path.is_empty() && !other.path.is_empty() {
            self.path = other.path.clone();
        }
    }
}

// ---------------------------------------------------------------------------
// ScanChainResult
// ---------------------------------------------------------------------------

/// Aggregated result from multiple engines in the scan chain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanChainResult {
    /// `true` when no threats were detected.
    pub clean: bool,
    /// `true` when a threat was detected and the operation should be blocked.
    pub blocked: bool,
    /// Engine that detected the threat.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub engine: String,
    /// Name of the detected virus.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub virus: String,
    /// File path scanned.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// Individual results from each engine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<ScanResult>,
}

impl ScanChainResult {
    /// Create a clean chain result.
    pub fn clean() -> Self {
        Self {
            clean: true,
            blocked: false,
            engine: String::new(),
            virus: String::new(),
            path: String::new(),
            results: Vec::new(),
        }
    }

    /// Create a blocked chain result.
    pub fn blocked(engine: &str, virus: &str, path: &str, results: Vec<ScanResult>) -> Self {
        Self {
            clean: false,
            blocked: true,
            engine: engine.to_string(),
            virus: virus.to_string(),
            path: path.to_string(),
            results,
        }
    }
}

// ---------------------------------------------------------------------------
// EngineInfo
// ---------------------------------------------------------------------------

/// Metadata about a scanner engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineInfo {
    /// Engine name.
    pub name: String,
    /// Engine version (if available).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// Engine address (e.g. TCP address for ClamAV).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub address: String,
    /// Whether the engine is ready.
    pub ready: bool,
    /// Start time of the engine.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub start_time: String,
}

// ---------------------------------------------------------------------------
// DatabaseStatus
// ---------------------------------------------------------------------------

/// Status of a scanner's virus definitions database.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DatabaseStatus {
    /// Whether a database is available.
    pub available: bool,
    /// Database version string.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// Last update timestamp.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_update: String,
    /// Path to the database file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// Size of the database in bytes.
    #[serde(default)]
    pub size_bytes: i64,
}

// ---------------------------------------------------------------------------
// VirusScanner trait
// ---------------------------------------------------------------------------

/// Trait that virus-scanner backends must implement.
#[async_trait]
pub trait VirusScanner: Send + Sync {
    /// Human-readable engine name.
    fn name(&self) -> &str;

    /// Get engine metadata.
    async fn get_info(&self) -> EngineInfo;

    /// Start the engine.
    async fn start(&self) -> Result<(), String>;

    /// Stop the engine.
    async fn stop(&self) -> Result<(), String>;

    /// Whether the engine is ready to scan.
    async fn is_ready(&self) -> bool;

    /// Scan a single file.
    async fn scan_file(&self, path: &Path) -> ScanResult;

    /// Scan raw bytes in memory.
    async fn scan_content(&self, content: &[u8]) -> ScanResult;

    /// Scan all files in a directory.
    async fn scan_directory(&self, dir: &Path) -> Vec<ScanResult>;

    /// Get database status.
    async fn get_database_status(&self) -> DatabaseStatus;

    /// Update virus database.
    async fn update_database(&self) -> Result<(), String>;

    /// Get engine-specific statistics.
    fn get_stats(&self) -> HashMap<String, serde_json::Value>;
}

// ---------------------------------------------------------------------------
// InstallableEngine trait
// ---------------------------------------------------------------------------

/// Extension of `VirusScanner` for engines that can be downloaded, installed,
/// and have their installation and database state detected.
///
/// Equivalent to Go's `InstallableEngine` interface.
#[async_trait]
pub trait InstallableEngine: VirusScanner {
    /// Returns the executable names to look for on the current OS.
    ///
    /// For example, ClamAV returns `["clamd.exe"]` on Windows and `["clamd"]` on Linux.
    fn target_executables(&self) -> Vec<String>;

    /// Recursively search `dir` for target executables, returning the directory
    /// containing the first match.
    fn detect_install_path(&self, dir: &Path) -> Result<String, String>;

    /// Returns the primary database file name (e.g. `"main.cvd"` for ClamAV).
    fn database_file_name(&self) -> String;

    /// Returns the current engine state (install status, db status, etc.).
    fn get_engine_state(&self) -> EngineState;

    /// Download the engine distribution to the given directory.
    ///
    /// `cancel_token` allows the caller to abort the download mid-stream.
    /// `on_progress` is called periodically with `(bytes_written, total_bytes)`
    /// where `total_bytes` is 0 if the server did not provide Content-Length.
    async fn download(
        &self,
        dir: &str,
        cancel_token: tokio_util::sync::CancellationToken,
        on_progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>>,
    ) -> Result<(), String>;

    /// Validate that the directory contains a valid installation.
    fn validate(&self, dir: &str) -> Result<(), String>;

    /// Set up the engine from raw JSON config.
    fn setup(&self, config: &serde_json::Value) -> Result<(), String>;
}

// ---------------------------------------------------------------------------
// ClamAVEngine (full InstallableEngine implementation)
// ---------------------------------------------------------------------------

/// ClamAV engine implementing both `VirusScanner` and `InstallableEngine`.
///
/// Equivalent to Go's `ClamAVEngine`.
pub struct ClamAVEngine {
    config: parking_lot::RwLock<ClamAVEngineConfig>,
    scanner: parking_lot::RwLock<Option<Arc<crate::clamav::scanner::Scanner>>>,
    started: AtomicBool,
}

impl ClamAVEngine {
    /// Create a new ClamAV engine from the given configuration.
    pub fn new(config: ClamAVEngineConfig) -> Self {
        Self {
            config: parking_lot::RwLock::new(config),
            scanner: parking_lot::RwLock::new(None),
            started: AtomicBool::new(false),
        }
    }

    /// Get the current ClamAV installation path.
    pub fn get_clamav_path(&self) -> String {
        self.config.read().clamav_path.clone()
    }

    /// Set the data directory path used by the engine.
    pub fn set_data_dir(&self, dir: &str) {
        self.config.write().data_dir = dir.to_string();
    }

    /// Get extension rules from the engine config.
    pub fn get_extension_rules(&self) -> ExtensionRules {
        let cfg = self.config.read();
        ExtensionRules::new(cfg.scan_extensions.clone(), cfg.skip_extensions.clone())
    }
}

#[async_trait]
impl VirusScanner for ClamAVEngine {
    fn name(&self) -> &str {
        "clamav"
    }

    async fn get_info(&self) -> EngineInfo {
        let address = self.config.read().address.clone();
        drop(self.config.read());
        let ready = self.is_ready().await;
        EngineInfo {
            name: "clamav".to_string(),
            version: String::new(),
            address,
            ready,
            start_time: String::new(),
        }
    }

    async fn start(&self) -> Result<(), String> {
        if self.started.load(Ordering::SeqCst) {
            return Ok(());
        }
        let address = {
            let cfg = self.config.read();
            if cfg.address.is_empty() {
                "127.0.0.1:3310".to_string()
            } else {
                cfg.address.clone()
            }
        };

        let scanner_config = crate::clamav::scanner::ScannerConfig {
            enabled: true,
            address: address.clone(),
            ..Default::default()
        };

        let scanner = crate::clamav::scanner::Scanner::new(scanner_config);
        // Verify connectivity
        scanner
            .ping()
            .await
            .map_err(|e| format!("ClamAV ping failed: {}", e))?;

        *self.scanner.write() = Some(Arc::new(scanner));
        self.started.store(true, Ordering::SeqCst);
        tracing::info!("[Scanner] ClamAV engine started at {}", address);
        Ok(())
    }

    async fn stop(&self) -> Result<(), String> {
        if !self.started.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        *self.scanner.write() = None;
        tracing::info!("[Scanner] ClamAV engine stopped");
        Ok(())
    }

    async fn is_ready(&self) -> bool {
        if !self.started.load(Ordering::SeqCst) {
            return false;
        }
        let scanner = self.scanner.read().clone();
        match scanner {
            Some(s) => s.ping().await.is_ok(),
            None => false,
        }
    }

    async fn scan_file(&self, path: &Path) -> ScanResult {
        let start = std::time::Instant::now();
        let scanner_opt = self.scanner.read().clone();
        match scanner_opt {
            None => ScanResult {
                path: path.to_string_lossy().to_string(),
                infected: false,
                virus: String::new(),
                raw: "engine not ready".to_string(),
                engine: "clamav".to_string(),
                duration: format!("{:?}", start.elapsed()),
            },
            Some(s) => match s.scan_file(path).await {
                Ok(result) => ScanResult {
                    path: result.path,
                    infected: result.infected,
                    virus: result.virus,
                    raw: result.raw,
                    engine: "clamav".to_string(),
                    duration: format!("{:?}", start.elapsed()),
                },
                Err(e) => ScanResult {
                    path: path.to_string_lossy().to_string(),
                    infected: false,
                    virus: String::new(),
                    raw: format!("scan error: {}", e),
                    engine: "clamav".to_string(),
                    duration: format!("{:?}", start.elapsed()),
                },
            },
        }
    }

    async fn scan_content(&self, content: &[u8]) -> ScanResult {
        let start = std::time::Instant::now();
        let scanner_opt = self.scanner.read().clone();
        match scanner_opt {
            None => ScanResult {
                path: String::new(),
                infected: false,
                virus: String::new(),
                raw: "engine not ready".to_string(),
                engine: "clamav".to_string(),
                duration: format!("{:?}", start.elapsed()),
            },
            Some(s) => match s.scan_content(content).await {
                Ok(result) => ScanResult {
                    path: result.path,
                    infected: result.infected,
                    virus: result.virus,
                    raw: result.raw,
                    engine: "clamav".to_string(),
                    duration: format!("{:?}", start.elapsed()),
                },
                Err(e) => ScanResult {
                    path: String::new(),
                    infected: false,
                    virus: String::new(),
                    raw: format!("scan error: {}", e),
                    engine: "clamav".to_string(),
                    duration: format!("{:?}", start.elapsed()),
                },
            },
        }
    }

    async fn scan_directory(&self, dir: &Path) -> Vec<ScanResult> {
        let mut results = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    results.push(self.scan_file(&path).await);
                }
            }
        }
        results
    }

    async fn get_database_status(&self) -> DatabaseStatus {
        DatabaseStatus::default()
    }

    async fn update_database(&self) -> Result<(), String> {
        if !self.is_ready().await {
            return Err("clamav engine not ready".to_string());
        }
        Ok(())
    }

    fn get_stats(&self) -> HashMap<String, serde_json::Value> {
        let mut stats = HashMap::new();
        stats.insert(
            "started".to_string(),
            serde_json::json!(self.started.load(Ordering::SeqCst)),
        );
        stats
    }
}

#[async_trait]
impl InstallableEngine for ClamAVEngine {
    fn target_executables(&self) -> Vec<String> {
        if cfg!(windows) {
            vec!["clamd.exe".to_string()]
        } else {
            vec!["clamd".to_string()]
        }
    }

    fn detect_install_path(&self, dir: &Path) -> Result<String, String> {
        let targets = self.target_executables();
        let mut found_path = None;

        if let Ok(entries) = walkdir(dir) {
            for path in entries {
                if let Some(name) = path.file_name()
                    && targets.iter().any(|t| name == t.as_str())
                {
                    found_path = Some(
                        path.parent()
                            .unwrap_or(Path::new("."))
                            .to_string_lossy()
                            .to_string(),
                    );
                    break;
                }
            }
        }

        match found_path {
            Some(p) => Ok(p),
            None => Err(format!(
                "target executable not found in {} (looked for: {:?})",
                dir.display(),
                targets
            )),
        }
    }

    fn database_file_name(&self) -> String {
        "main.cvd".to_string()
    }

    fn get_engine_state(&self) -> EngineState {
        self.config.read().state.clone()
    }

    async fn download(
        &self,
        dir: &str,
        cancel_token: tokio_util::sync::CancellationToken,
        on_progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>>,
    ) -> Result<(), String> {
        let url = {
            let cfg = self.config.read();
            if cfg.url.is_empty() {
                return Err("no download URL configured for clamav".to_string());
            }
            cfg.url.clone()
        };

        // Create target directory
        std::fs::create_dir_all(dir).map_err(|e| format!("failed to create directory: {}", e))?;

        // BUG-20261101-278：reqwest::get 内部 Client::new() 零超时——病毒库
        // CDN 半死（TCP 已建但不发数据）时这里永久挂死，且在下方 cancel
        // select 之外、取消令牌救不了。read_timeout 只惩罚响应分片间隔
        // （stall 形态），慢速但流动的合法大文件下载（~200MB 的 main.cvd）
        // 不被总超时误杀，故不设总超时。
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(30))
            .read_timeout(DOWNLOAD_READ_TIMEOUT)
            .build()
            .map_err(|e| format!("download client build failed: {}", e))?;
        let response = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("download failed: {}", e))?;

        if !response.status().is_success() {
            return Err(format!(
                "download failed with status: {}",
                response.status()
            ));
        }

        // BUG-20261205-070：Content-Length: 0 归一为未知——Some(0) 会让下方
        // 进度除零出 "inf%"（与 bootstrap::known_total_size 同族纪律）。
        let total_size = response.content_length().filter(|t| *t > 0);
        let dir_path = Path::new(dir);

        // Create temp file in target directory
        let tmp_path = dir_path.join("clamav-download.zip");
        let mut tmp_file = tokio::fs::File::create(&tmp_path)
            .await
            .map_err(|e| format!("failed to create temp file: {}", e))?;

        // Stream download with progress and cancellation support
        let mut stream = response.bytes_stream();
        use futures_util::StreamExt;
        let mut written: u64 = 0;
        let mut last_log = std::time::Instant::now();
        let mut last_progress = std::time::Instant::now();
        use tokio::io::AsyncWriteExt;

        loop {
            tokio::select! {
                _ = cancel_token.cancelled() => {
                    drop(tmp_file);
                    let _ = nemesis_utils::fsutil::remove_file_resilient(&tmp_path);
                    return Err("download cancelled".to_string());
                }
                chunk = stream.next() => {
                    match chunk {
                        Some(Ok(data)) => {
                            // 下载体硬上限（BUG-20261123-026）：超限即断流 +
                            // 清理临时文件（撑爆磁盘前拒绝）。
                            if written + data.len() as u64 > DOWNLOAD_MAX_BYTES {
                                drop(tmp_file);
                                let _ = nemesis_utils::fsutil::remove_file_resilient(&tmp_path);
                                return Err(format!(
                                    "download exceeds size limit (>{} bytes): 拒绝无界下载（疑似恶意镜像或非数据库载荷）",
                                    DOWNLOAD_MAX_BYTES
                                ));
                            }
                            tmp_file.write_all(&data)
                                .await
                                .map_err(|e| {
                                    // BUG-20261227-058:韧性删除含退避,offload(172 家族第五批)。
                                    let _ = nemesis_utils::blocking::run_off_worker(|| {
                                        nemesis_utils::fsutil::remove_file_resilient(&tmp_path)
                                    });
                                    format!("download write failed: {}", e)
                                })?;
                            written += data.len() as u64;

                            // Report progress via callback (throttled to ~500ms)
                            if let Some(ref cb) = on_progress
                                && last_progress.elapsed() >= std::time::Duration::from_millis(500) {
                                    cb(written, total_size.unwrap_or(0));
                                    last_progress = std::time::Instant::now();
                                }

                            // Log progress every 10 seconds
                            if last_log.elapsed() >= std::time::Duration::from_secs(10) {
                                match total_size {
                                    Some(total) => {
                                        let pct = written as f64 / total as f64 * 100.0;
                                        debug!(
                                            "Downloading ClamAV: {:.1}% ({}/{} bytes)",
                                            pct, format_bytes(written), format_bytes(total)
                                        );
                                    }
                                    None => {
                                        debug!("Downloading ClamAV: {} bytes", format_bytes(written));
                                    }
                                }
                                last_log = std::time::Instant::now();
                            }
                        }
                        Some(Err(e)) => {
                            // BUG-20261227-058:韧性删除含退避,offload(172 家族第五批)。
                            let _ = nemesis_utils::blocking::run_off_worker(|| {
                                nemesis_utils::fsutil::remove_file_resilient(&tmp_path)
                            });
                            return Err(format!("download read failed: {}", e));
                        }
                        None => break,
                    }
                }
            }
        }

        // Final progress report
        if let Some(ref cb) = on_progress {
            cb(written, total_size.unwrap_or(written));
        }

        tmp_file
            .flush()
            .await
            .map_err(|e| format!("flush failed: {}", e))?;
        drop(tmp_file);

        if let Some(total) = total_size {
            debug!("ClamAV download complete: {}", format_bytes(total));
        } else {
            debug!("ClamAV download complete: {} bytes", written);
        }

        // Extract zip
        // BUG-20261227-058:病毒库 zip 解压(上限 2GB,秒级),offload(172 家族第五批)。
        nemesis_utils::blocking::run_off_worker(|| extract_zip_archive(&tmp_path, dir_path))?;

        // Clean up temp file
        // BUG-20261227-058:韧性删除含退避,offload(172 家族第五批)。
        let _ = nemesis_utils::blocking::run_off_worker(|| {
            nemesis_utils::fsutil::remove_file_resilient(&tmp_path)
        });

        // Auto-detect install path
        let install_path = self.detect_install_path(dir_path)?;
        self.config.write().clamav_path = install_path.clone();

        debug!(
            "ClamAV downloaded and detected: url={}, dir={}, install_path={}",
            url, dir, install_path
        );
        Ok(())
    }

    fn validate(&self, dir: &str) -> Result<(), String> {
        let exe_name = if cfg!(windows) { "clamd.exe" } else { "clamd" };
        let exe_path = Path::new(dir).join(exe_name);
        if !exe_path.exists() {
            return Err(format!(
                "clamd executable not found at {}",
                exe_path.display()
            ));
        }
        Ok(())
    }

    fn setup(&self, config: &serde_json::Value) -> Result<(), String> {
        if config.is_null() {
            return Ok(());
        }
        let updated: ClamAVEngineConfig =
            serde_json::from_value(config.clone()).map_err(|e| format!("invalid config: {}", e))?;
        *self.config.write() = updated;
        Ok(())
    }
}

/// Format bytes into a human-readable string (e.g., "42.5 MB").
///
/// Matches Go's `formatBytes()`.
fn format_bytes(b: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if b < MB {
        format!("{} KB", b / KB)
    } else {
        format!("{:.1} MB", b as f64 / MB as f64)
    }
}

/// Walk a directory tree collecting all file paths.
fn walkdir(dir: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let mut paths = Vec::new();
    walkdir_recursive(dir, &mut paths)?;
    Ok(paths)
}

fn walkdir_recursive(dir: &Path, paths: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("read_dir failed: {}", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry failed: {}", e))?;
        let path = entry.path();
        // 链接条目不跟进（BUG-20261110-059 同族）：Path::is_dir() 跟随链接，
        // 工作区内链接环下无限递归栈溢出——扫描层被一个环目录打死。
        if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
            continue;
        }
        if path.is_dir() {
            walkdir_recursive(&path, paths)?;
        } else {
            paths.push(path);
        }
    }
    Ok(())
}

/// Extract a zip archive to the given directory.
fn extract_zip_archive(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    extract_zip_archive_capped(zip_path, dest_dir, EXTRACT_TOTAL_MAX_BYTES)
}

/// [`extract_zip_archive`] 的可注入总量上限变体（测试用小 cap 钉行为；
/// 生产包装传 [`EXTRACT_TOTAL_MAX_BYTES`]）。
///
/// 解压总量闸（BUG-20261123-026）：`enclosed_name` 只防路径穿越不防解压
/// 炸弹——单条目 `std::io::copy` 把整条写完才返回，TB 级灌盘在返回前
/// 已发生。改 16KB 分块预算拷贝（clawhub BUG-20261114-059 同形态）：
/// 累计超 `total_cap` 立即断（关闭句柄后清理部分文件——Windows 删打开中
/// 的文件会失败），「撑爆磁盘前拒绝」不变量成立。
fn extract_zip_archive_capped(
    zip_path: &Path,
    dest_dir: &Path,
    total_cap: u64,
) -> Result<(), String> {
    let file =
        std::fs::File::open(zip_path).map_err(|e| format!("failed to open zip file: {}", e))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("failed to read zip archive: {}", e))?;

    let mut total_uncompressed: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("failed to read zip entry {}: {}", i, e))?;

        let outpath = match entry.enclosed_name() {
            Some(path) => dest_dir.join(path),
            None => {
                // BUG-20261124-001：enclosed_name 在 Windows 对 ADS 冒号
                // 语法/保留设备名返回 None（zip 9.7
                // `is_windows_invalid_component`——rustc 实证 `a.txt:ads`
                // 落进备用数据流、`NUL` 写「成功」不产生文件），Unix 上只
                // 拒穿越类。直接 continue 会让坏名字条目的**内容逃过
                // ClamAV 扫描**（恶意归档可用 `virus/scan.txt:ads` 形态藏
                // 载荷）——对净化名过统一词法闸复判：穿越/绝对类仍不落
                // 盘（zip-slip 语义不变）；仅 Windows 怪癖类净化落盘
                // （`:`→`_`、保留名前缀 `_`），内容照扫、不进 ADS、不缺件。
                let raw = match entry.name() {
                    Ok(n) => n,
                    Err(_) => continue, // 名字不可解码：无法安全落盘，跳过
                };
                let sanitized = nemesis_utils::zip_util::sanitize_windows_entry_name(
                    std::path::Path::new(raw.as_ref()),
                );
                let sanitized_str = sanitized.to_string_lossy();
                if nemesis_utils::zip_util::is_unsafe_rel_path(sanitized_str.as_ref()) {
                    continue;
                }
                dest_dir.join(sanitized)
            }
        };

        if entry.is_dir() {
            std::fs::create_dir_all(&outpath)
                .map_err(|e| format!("failed to create dir {}: {}", outpath.display(), e))?;
        } else {
            if let Some(parent) = outpath.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create parent dir: {}", e))?;
            }
            let mut outfile = std::fs::File::create(&outpath)
                .map_err(|e| format!("failed to create file {}: {}", outpath.display(), e))?;
            use std::io::{Read as _, Write as _};
            let mut buf = [0u8; 16 * 1024];
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| format!("failed to extract file {}: {}", outpath.display(), e))?;
                if n == 0 {
                    break;
                }
                total_uncompressed += n as u64;
                if total_uncompressed > total_cap {
                    drop(outfile);
                    // 韧性删除（BUG-20261124-045）：刚 drop 写句柄的文件是
                    // Defender/索引器瞬时句柄的最高危窗口，裸单发 remove
                    // 失败 = 半写的疑似炸弹载荷静默残留磁盘且零留痕。
                    nemesis_utils::fsutil::remove_file_resilient(&outpath);
                    return Err(format!(
                        "解压总量超上限（>{total_cap} 字节）：疑似解压炸弹，已中止并清理部分文件"
                    ));
                }
                outfile
                    .write_all(&buf[..n])
                    .map_err(|e| format!("failed to extract file {}: {}", outpath.display(), e))?;
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// StubScanner
// ---------------------------------------------------------------------------

/// Stub scanner that always reports clean.
///
/// Useful as a no-op placeholder in environments where no real scanner is
/// installed, and as a baseline for testing.
pub struct StubScanner;

#[async_trait]
impl VirusScanner for StubScanner {
    fn name(&self) -> &str {
        "stub"
    }

    async fn get_info(&self) -> EngineInfo {
        EngineInfo {
            name: "stub".to_string(),
            version: String::new(),
            address: String::new(),
            ready: true,
            start_time: String::new(),
        }
    }

    async fn start(&self) -> Result<(), String> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), String> {
        Ok(())
    }

    async fn scan_file(&self, path: &Path) -> ScanResult {
        ScanResult::clean_with_path("stub", &path.to_string_lossy())
    }

    async fn scan_content(&self, _content: &[u8]) -> ScanResult {
        ScanResult::clean_from("stub")
    }

    async fn scan_directory(&self, _dir: &Path) -> Vec<ScanResult> {
        Vec::new()
    }

    async fn is_ready(&self) -> bool {
        true
    }

    async fn get_database_status(&self) -> DatabaseStatus {
        DatabaseStatus::default()
    }

    async fn update_database(&self) -> Result<(), String> {
        Ok(())
    }

    fn get_stats(&self) -> HashMap<String, serde_json::Value> {
        let mut stats = HashMap::new();
        stats.insert("ready".to_string(), serde_json::Value::Bool(true));
        stats
    }
}

// ---------------------------------------------------------------------------
// ScanEngine enum
// ---------------------------------------------------------------------------

/// Selectable scan engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScanEngine {
    /// No-op stub (always clean).
    #[default]
    Stub,
    /// ClamAV virus scanner (connects to clamav daemon via TCP).
    ClamAV,
}

impl ScanEngine {
    /// Build the scanner corresponding to this engine variant.
    pub fn build(&self) -> Box<dyn VirusScanner> {
        match self {
            ScanEngine::Stub => Box::new(StubScanner),
            ScanEngine::ClamAV => {
                let config = crate::clamav::scanner::ScannerConfig::default();
                Box::new(ClamavScannerWrapper::new(config))
            }
        }
    }

    /// Build a ClamAV scanner with a specific address.
    pub fn build_with_address(&self, address: &str) -> Box<dyn VirusScanner> {
        match self {
            ScanEngine::Stub => Box::new(StubScanner),
            ScanEngine::ClamAV => {
                let mut config = crate::clamav::scanner::ScannerConfig::default();
                config.address = address.to_string();
                Box::new(ClamavScannerWrapper::new(config))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ClamAV VirusScanner wrapper
// ---------------------------------------------------------------------------

/// Wraps the ClamAV `Scanner` to implement the `VirusScanner` trait.
///
/// On `start()`, this creates a `clamav::Manager` which handles the full
/// daemon lifecycle (config generation, DB download, daemon start, auto-update).
struct ClamavScannerWrapper {
    scanner: crate::clamav::scanner::Scanner,
    config_address: String,
    /// Manager config fields extracted from the engine config JSON.
    manager_config: ClamavManagerFields,
    /// Manager instance, created on start().
    manager: tokio::sync::Mutex<Option<crate::clamav::manager::Manager>>,
    started: AtomicBool,
}

/// Fields extracted from the engine config JSON needed to create a Manager.
struct ClamavManagerFields {
    clamav_path: String,
    data_dir: String,
    update_interval: String,
}

impl ClamavScannerWrapper {
    fn new(config: crate::clamav::scanner::ScannerConfig) -> Self {
        let addr = config.address.clone();
        Self {
            scanner: crate::clamav::scanner::Scanner::new(config),
            config_address: addr,
            manager_config: ClamavManagerFields {
                clamav_path: String::new(),
                data_dir: String::new(),
                update_interval: String::new(),
            },
            manager: tokio::sync::Mutex::new(None),
            started: AtomicBool::new(false),
        }
    }

    /// Set the ClamAV installation path (used by Manager to find clamd.exe).
    fn set_clamav_path(&mut self, path: String) {
        self.manager_config.clamav_path = path;
    }

    /// Set the data directory for ClamAV databases.
    fn set_data_dir(&mut self, dir: String) {
        self.manager_config.data_dir = dir;
    }

    /// Set the update interval string (e.g., "24h").
    fn set_update_interval(&mut self, interval: String) {
        self.manager_config.update_interval = interval;
    }

    /// Is the clamd at our configured address OURS (exe path matches our
    /// clamd.exe)? Fail-closed: if we can't verify → false → don't reuse/kill/
    /// scan-via it (could be a foreign ClamAV or another bot instance).
    fn clamd_is_ours(&self) -> bool {
        let our = crate::clamav::find_executable(&self.manager_config.clamav_path, "clamd");
        crate::clamav::ownership::clamd_is_ours(&self.config_address, std::path::Path::new(&our))
    }

    /// If clamd is down (ping fails), restart it via the Manager that spawned
    /// it. Returns true if clamd is alive afterwards (was up, or restarted ok).
    /// Serializes restarts via the manager lock so concurrent scan failures
    /// don't all restart at once. No-op if we reused a clamd (no Manager).
    async fn restart_clamd_if_down(&self) -> bool {
        // Transient scan error or real crash? ping to find out.
        if self.scanner.ping().await.is_ok() {
            return true; // up — scan error was transient, no restart needed
        }
        // clamd down — restart, serialized via the manager lock.
        let guard = self.manager.lock().await;
        if self.scanner.ping().await.is_ok() {
            return true; // a concurrent scan may have just restarted it
        }
        let Some(mgr) = guard.as_ref() else {
            tracing::warn!(
                "[Scanner] clamd at {} down but no Manager (reused); cannot restart",
                self.config_address
            );
            return false;
        };
        tracing::warn!("[Scanner] clamd crashed mid-run — restarting");
        match mgr.restart().await {
            Ok(()) => {
                tracing::info!("[Scanner] clamd restarted");
                true
            }
            Err(e) => {
                tracing::warn!("[Scanner] clamd restart failed: {e}");
                false
            }
        }
    }
}

#[async_trait]
impl VirusScanner for ClamavScannerWrapper {
    fn name(&self) -> &str {
        "clamav"
    }

    async fn get_info(&self) -> EngineInfo {
        let ready = self.scanner.ping().await.is_ok();
        EngineInfo {
            name: "clamav".to_string(),
            version: String::new(),
            address: self.config_address.clone(),
            ready,
            start_time: String::new(),
        }
    }

    async fn start(&self) -> Result<(), String> {
        if self.started.load(Ordering::SeqCst) {
            return Ok(());
        }

        // Residual detection: if a clamd is already answering at our address
        // (left over from a previous run that didn't clean up — e.g. a crash),
        // reuse it. Don't spawn a conflicting clamd, and don't kill it on stop
        // (`stop` below only kills when `manager` is Some). Starting clamd is
        // resource-heavy, so reusing an existing one is worth the probe.
        if self.scanner.ping().await.is_ok() {
            // Ownership: only reuse if it's OUR clamd — never a foreign ClamAV
            // (system install / another bot) whose config + DB differ.
            if !self.clamd_is_ours() {
                tracing::warn!(
                    "[Scanner] clamd at {} is not ours (foreign ClamAV / another instance); not reusing",
                    self.config_address
                );
                return Err(format!(
                    "clamd at {} is not ours; refusing to reuse foreign ClamAV",
                    self.config_address
                ));
            }
            tracing::info!(
                "[Scanner] Reusing existing clamd at {} (ours, residual)",
                self.config_address
            );
            self.started.store(true, Ordering::SeqCst);
            return Ok(()); // manager stays None → stop() SHUTDOWNs it (verified ours)
        }

        // No residual → spawn via Manager (full lifecycle management).
        // This handles: config generation, DB download, daemon start, auto-update.
        if !self.manager_config.clamav_path.is_empty() {
            let mgr_config = crate::clamav::manager::ManagerConfig {
                enabled: true,
                clamav_path: self.manager_config.clamav_path.clone(),
                data_dir: self.manager_config.data_dir.clone(),
                address: self.config_address.clone(),
                scanner: None,
                update_interval: self.manager_config.update_interval.clone(),
            };

            let mut mgr = crate::clamav::manager::Manager::new(mgr_config);
            match mgr.start().await {
                Ok(()) => {
                    tracing::info!("[Scanner] ClamAV daemon started via Manager");
                    *self.manager.lock().await = Some(mgr);
                    self.started.store(true, Ordering::SeqCst);
                    return Ok(());
                }
                Err(e) => {
                    tracing::warn!(
                        "[Scanner] Manager start failed ({}), falling back to ping-only mode",
                        e
                    );
                    // Fall through to ping-only mode
                }
            }
        }

        // Fallback (Manager start failed — e.g. port taken): only reuse if OURS.
        self.scanner
            .ping()
            .await
            .map_err(|e| format!("ClamAV ping failed: {}", e))?;
        if !self.clamd_is_ours() {
            return Err(format!(
                "clamd at {} is not ours; not reusing foreign ClamAV (Manager start failed)",
                self.config_address
            ));
        }
        self.started.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn stop(&self) -> Result<(), String> {
        if !self.started.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let mut guard = self.manager.lock().await;
        if let Some(mgr) = guard.take() {
            // We spawned this clamd — kill the child handle we own.
            mgr.stop().await?;
            tracing::info!("[Scanner] ClamAV daemon stopped (spawned child killed)");
        } else {
            // Reused a residual clamd (no child handle). Only SHUTDOWN if it's
            // OURS — never kill a foreign clamd (system ClamAV / another bot).
            if !self.clamd_is_ours() {
                tracing::info!(
                    "[Scanner] clamd at {} is not ours; not killing foreign clamd on stop",
                    self.config_address
                );
                return Ok(());
            }
            match self.scanner.shutdown().await {
                Ok(()) => tracing::info!("[Scanner] reused clamd (ours) told to SHUTDOWN"),
                Err(e) => tracing::debug!(
                    "[Scanner] clamd SHUTDOWN returned {e} (likely already exiting)"
                ),
            }
        }
        Ok(())
    }

    async fn is_ready(&self) -> bool {
        if !self.started.load(Ordering::SeqCst) {
            return false;
        }
        // If manager is present, check its running state
        let guard = self.manager.lock().await;
        if let Some(ref mgr) = *guard
            && !mgr.is_running()
        {
            return false;
        }
        drop(guard);
        self.scanner.ping().await.is_ok()
    }

    async fn scan_file(&self, path: &Path) -> ScanResult {
        let start = std::time::Instant::now();
        // Don't scan via a clamd we didn't start/verify (foreign, or spawn
        // failed) — return degraded instead of trusting a foreign/not-ours clamd.
        if !self.started.load(Ordering::SeqCst) {
            return ScanResult {
                path: path.to_string_lossy().to_string(),
                infected: false,
                virus: String::new(),
                raw: "clamd not available (not started / foreign)".to_string(),
                engine: "clamav".to_string(),
                duration: format!("{:?}", start.elapsed()),
            };
        }
        match self.scanner.scan_file(path).await {
            Ok(result) => ScanResult {
                path: result.path,
                infected: result.infected,
                virus: result.virus,
                raw: result.raw,
                engine: "clamav".to_string(),
                duration: format!("{:?}", start.elapsed()),
            },
            Err(e) => {
                // Scan failed — maybe clamd crashed. Restart + retry once.
                if self.restart_clamd_if_down().await
                    && let Ok(r) = self.scanner.scan_file(path).await
                {
                    return ScanResult {
                        path: r.path,
                        infected: r.infected,
                        virus: r.virus,
                        raw: r.raw,
                        engine: "clamav".to_string(),
                        duration: format!("{:?}", start.elapsed()),
                    };
                }
                // Still failing → G5 fail-open (clean on unavailable).
                ScanResult {
                    path: path.to_string_lossy().to_string(),
                    infected: false,
                    virus: String::new(),
                    raw: format!("scan error (clamd unavailable, restart attempted): {e}"),
                    engine: "clamav".to_string(),
                    duration: format!("{:?}", start.elapsed()),
                }
            }
        }
    }

    async fn scan_content(&self, content: &[u8]) -> ScanResult {
        let start = std::time::Instant::now();
        if !self.started.load(Ordering::SeqCst) {
            return ScanResult {
                path: String::new(),
                infected: false,
                virus: String::new(),
                raw: "clamd not available (not started / foreign)".to_string(),
                engine: "clamav".to_string(),
                duration: format!("{:?}", start.elapsed()),
            };
        }
        match self.scanner.scan_content(content).await {
            Ok(result) => ScanResult {
                path: result.path,
                infected: result.infected,
                virus: result.virus,
                raw: result.raw,
                engine: "clamav".to_string(),
                duration: format!("{:?}", start.elapsed()),
            },
            Err(e) => {
                if self.restart_clamd_if_down().await
                    && let Ok(r) = self.scanner.scan_content(content).await
                {
                    return ScanResult {
                        path: r.path,
                        infected: r.infected,
                        virus: r.virus,
                        raw: r.raw,
                        engine: "clamav".to_string(),
                        duration: format!("{:?}", start.elapsed()),
                    };
                }
                ScanResult {
                    path: String::new(),
                    infected: false,
                    virus: String::new(),
                    raw: format!("scan error (clamd unavailable, restart attempted): {e}"),
                    engine: "clamav".to_string(),
                    duration: format!("{:?}", start.elapsed()),
                }
            }
        }
    }

    async fn scan_directory(&self, dir: &Path) -> Vec<ScanResult> {
        let mut results = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    results.push(self.scan_file(&path).await);
                }
            }
        }
        results
    }

    async fn get_database_status(&self) -> DatabaseStatus {
        DatabaseStatus::default()
    }

    async fn update_database(&self) -> Result<(), String> {
        // Database update is handled by the ClamAV daemon externally
        Ok(())
    }

    fn get_stats(&self) -> HashMap<String, serde_json::Value> {
        // Use tokio runtime to get stats synchronously
        HashMap::new()
    }
}

// ---------------------------------------------------------------------------
// Engine registry
// ---------------------------------------------------------------------------

/// Instantiate a `VirusScanner` by engine name.
///
/// Currently only "clamav" and "stub" are recognized.
/// 从 per-engine 原始 JSON 配置构建引擎扫描配置
/// （BUG-20261107-010：max_file_size 此前在此静默丢弃——默认配置与
/// Dashboard 均可写该键，但生产装配恒用 ScannerConfig::default 50M，
/// 「声名未读取」家族；提取为纯函数便于直测映射）。
fn scanner_config_from_raw(config: &serde_json::Value) -> crate::clamav::scanner::ScannerConfig {
    let mut scanner_config = crate::clamav::scanner::ScannerConfig::default();
    // Apply config overrides if provided
    if let Some(addr) = config.get("address").and_then(|v| v.as_str()) {
        scanner_config.address = addr.to_string();
    }
    // enabled 闸（BUG-20261201-132 家族义务）：键在场但非布尔 ≠ 缺席——
    // WARN 可见，否则「写了 enabled:false 想关引擎却照跑且无线索」。行为
    // 面零变化：仍保持缺省值。
    match config.get("enabled") {
        None => {}
        Some(v) => match v.as_bool() {
            Some(enabled) => scanner_config.enabled = enabled,
            None => warn!(
                "[Scanner] 引擎配置 enabled 键非布尔（{v}），保持缺省（{}）：显式开关未生效，请改为 JSON 布尔 true/false",
                scanner_config.enabled
            ),
        },
    }
    // BUG-20261121-062：0 视作缺省——`Duration::from_secs(0)` 会让
    // ClamAV INSTREAM 的 `tokio::time::timeout` 立即触发，安全第 7 层
    // 扫描必败（与 exec 族「0 视作缺省」惯例同源；schema 承诺 default）。
    if let Some(timeout) = config
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)
    {
        scanner_config.timeout = std::time::Duration::from_secs(timeout);
    }
    if let Some(size) = config.get("max_file_size").and_then(|v| v.as_u64()) {
        scanner_config.max_file_size = size;
    }
    scanner_config
}

pub fn create_engine(
    name: &str,
    config: &serde_json::Value,
) -> Result<Box<dyn VirusScanner>, String> {
    match name {
        "clamav" => {
            let scanner_config = scanner_config_from_raw(config);

            let mut wrapper = ClamavScannerWrapper::new(scanner_config);

            // Extract Manager-related config fields for daemon lifecycle management
            if let Some(path) = config.get("clamav_path").and_then(|v| v.as_str()) {
                wrapper.set_clamav_path(path.to_string());
            }
            if let Some(dir) = config.get("data_dir").and_then(|v| v.as_str()) {
                wrapper.set_data_dir(dir.to_string());
            }
            if let Some(interval) = config.get("update_interval").and_then(|v| v.as_str()) {
                wrapper.set_update_interval(interval.to_string());
            }

            Ok(Box::new(wrapper))
        }
        "stub" => Ok(Box::new(StubScanner)),
        _ => Err(format!("unknown scanner engine: {}", name)),
    }
}

/// List all built-in engine names.
pub fn available_engines() -> Vec<&'static str> {
    vec!["clamav", "stub"]
}

// ---------------------------------------------------------------------------
// Extension rules
// ---------------------------------------------------------------------------

/// File extension rules for scan filtering.
///
/// Uses a scan-extensions (whitelist) and skip-extensions (blacklist) model:
/// - If `scan_extensions` is non-empty, only scan files with those extensions.
/// - Otherwise, skip files whose extension is in `skip_extensions`.
/// - If both are empty, scan everything.
#[derive(Default)]
pub struct ExtensionRules {
    /// Whitelist: only scan files with these extensions.
    pub scan_extensions: Vec<String>,
    /// Blacklist: skip files with these extensions.
    pub skip_extensions: Vec<String>,
}

impl ExtensionRules {
    /// Create a new set of extension rules.
    pub fn new(scan_extensions: Vec<String>, skip_extensions: Vec<String>) -> Self {
        Self {
            scan_extensions,
            skip_extensions,
        }
    }

    /// Determine if a file should be scanned based on its extension.
    pub fn should_scan_file(&self, path: &Path) -> bool {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        // Whitelist mode: only scan listed extensions.
        // 配置值两种形态并存（默认 json 与 CLI 出厂值带点 ".txt"，部分调用
        // 方用裸形态 "txt"）——比较侧统一去点归一（BUG-20261107-010：此前
        // 带点配置与无点 ext 永不相等，白名单/跳过清单静默失效）。
        if !self.scan_extensions.is_empty() {
            return self
                .scan_extensions
                .iter()
                .any(|e| e.trim_start_matches('.').to_lowercase() == ext);
        }

        // Blacklist mode: skip listed extensions.
        if !self.skip_extensions.is_empty()
            && self
                .skip_extensions
                .iter()
                .any(|e| e.trim_start_matches('.').to_lowercase() == ext)
        {
            return false;
        }

        // Default: scan everything.
        true
    }
}

// ---------------------------------------------------------------------------
// ScanChainConfig
// ---------------------------------------------------------------------------

/// Configuration for the scanner chain.
#[derive(Debug, Clone)]
pub struct ScanChainConfig {
    /// Whether the scanner chain is enabled.
    pub enabled: bool,
    /// Maximum file size to scan (bytes). 0 = no limit.
    pub max_file_size: u64,
}

impl Default for ScanChainConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_file_size: 50 * 1024 * 1024, // 50 MB
        }
    }
}

// ---------------------------------------------------------------------------
// ScanChain
// ---------------------------------------------------------------------------

/// Multi-engine scanner chain.
///
/// Scans files through all registered engines. Scanning short-circuits on the
/// first engine that detects a threat.
pub struct ScanChain {
    engines: Vec<Box<dyn VirusScanner>>,
    configs: HashMap<String, serde_json::Value>,
    #[allow(dead_code)]
    config: ScanChainConfig,
    rules: ExtensionRules,
    enabled: std::sync::atomic::AtomicBool,
}

impl ScanChain {
    /// Create a new empty scan chain.
    pub fn new(config: ScanChainConfig) -> Self {
        Self {
            engines: Vec::new(),
            configs: HashMap::new(),
            config,
            rules: ExtensionRules::default(),
            enabled: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Create a scan chain with default config.
    pub fn with_defaults() -> Self {
        Self::new(ScanChainConfig::default())
    }

    /// Add a scanner engine to the chain.
    pub fn add_engine(&mut self, engine: Box<dyn VirusScanner>) {
        debug!("Adding scanner engine: {}", engine.name());
        self.engines.push(engine);
    }

    /// Enable or disable the scan chain.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Check if the chain is enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Get the number of registered engines.
    pub fn engine_count(&self) -> usize {
        self.engines.len()
    }

    /// Remove all registered engines from the chain.
    pub fn clear_engines(&mut self) {
        self.engines.clear();
        self.configs.clear();
    }

    /// Get the list of engines in execution order.
    pub fn engines(&self) -> Vec<&dyn VirusScanner> {
        self.engines.iter().map(|e| e.as_ref()).collect()
    }

    /// Get the raw JSON config for a given engine name.
    pub fn raw_config(&self, name: &str) -> Option<&serde_json::Value> {
        self.configs.get(name)
    }

    /// Get extension rules.
    pub fn extension_rules(&self) -> &ExtensionRules {
        &self.rules
    }

    /// Start all engines in the chain.
    pub async fn start(&self) {
        for engine in &self.engines {
            if let Err(e) = engine.start().await {
                warn!("Failed to start engine {}: {}", engine.name(), e);
            }
        }
    }

    /// Stop all engines in the chain.
    pub async fn stop(&self) {
        for engine in &self.engines {
            if let Err(e) = engine.stop().await {
                warn!("Failed to stop engine {}: {}", engine.name(), e);
            }
        }
    }

    /// Get statistics for each engine.
    pub fn get_stats(&self) -> HashMap<String, HashMap<String, serde_json::Value>> {
        let mut stats = HashMap::new();
        for engine in &self.engines {
            stats.insert(engine.name().to_string(), engine.get_stats());
        }
        stats
    }

    /// Scan a single file through all engines. Short-circuits on first detection.
    pub async fn scan_file(&self, path: &Path) -> ScanChainResult {
        if self.engines.is_empty() {
            return ScanChainResult::clean();
        }

        if !self.rules.should_scan_file(path) {
            return ScanChainResult::clean();
        }

        let mut results = Vec::new();
        for engine in &self.engines {
            if !engine.is_ready().await {
                warn!("Engine not ready, skipping: {}", engine.name());
                continue;
            }

            let result = engine.scan_file(path).await;
            results.push(result.clone());
            if result.infected {
                return ScanChainResult::blocked(
                    engine.name(),
                    &result.virus,
                    &path.to_string_lossy(),
                    results,
                );
            }
        }

        ScanChainResult {
            clean: true,
            blocked: false,
            engine: String::new(),
            virus: String::new(),
            path: path.to_string_lossy().to_string(),
            results,
        }
    }

    /// Scan raw content through all engines.
    pub async fn scan_content(&self, content: &[u8]) -> ScanChainResult {
        if self.engines.is_empty() {
            return ScanChainResult::clean();
        }

        let mut results = Vec::new();
        for engine in &self.engines {
            if !engine.is_ready().await {
                continue;
            }

            let result = engine.scan_content(content).await;
            results.push(result.clone());
            if result.infected {
                return ScanChainResult::blocked(engine.name(), &result.virus, "", results);
            }
        }

        ScanChainResult {
            clean: true,
            blocked: false,
            engine: String::new(),
            virus: String::new(),
            path: String::new(),
            results,
        }
    }

    /// Scan a directory through all engines.
    pub async fn scan_directory(&self, dir: &Path) -> ScanChainResult {
        if self.engines.is_empty() {
            return ScanChainResult::clean();
        }

        let mut all_results = Vec::new();
        for engine in &self.engines {
            if !engine.is_ready().await {
                continue;
            }

            let results = engine.scan_directory(dir).await;
            for r in results {
                all_results.push(r.clone());
                if r.infected {
                    return ScanChainResult::blocked(engine.name(), &r.virus, &r.path, all_results);
                }
            }
        }

        ScanChainResult {
            clean: true,
            blocked: false,
            engine: String::new(),
            virus: String::new(),
            path: dir.to_string_lossy().to_string(),
            results: all_results,
        }
    }

    /// Check whether a tool invocation should be blocked.
    ///
    /// Returns `(allowed, virus_error)`. If `allowed` is false, `virus_error`
    /// describes the detected threat.
    pub async fn scan_tool_invocation(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> (bool, Option<String>) {
        if !self.is_enabled() || self.engines.is_empty() {
            return (true, None);
        }

        // Extract file path from args.
        let file_path = args
            .get("path")
            .or_else(|| args.get("save_path"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        // Check extension rules.
        if !file_path.is_empty() && !self.rules.should_scan_file(Path::new(file_path)) {
            return (true, None);
        }

        // 2026-11-06：append_file 并入 edit_file（action=append），content
        // 面扫描由 edit_file 臂一并承载。
        match tool_name {
            "write_file" | "edit_file" => {
                if let Some(content) = args.get("content").and_then(|v| v.as_str())
                    && !content.is_empty()
                {
                    let result = self.scan_content(content.as_bytes()).await;
                    if result.blocked {
                        return (
                            false,
                            Some(format!(
                                "virus detected by {}: {} (virus: {})",
                                result.engine, file_path, result.virus
                            )),
                        );
                    }
                }
            }
            "download" if !file_path.is_empty() => {
                let result = self.scan_file(Path::new(file_path)).await;
                if result.blocked {
                    return (
                        false,
                        Some(format!(
                            "virus detected by {}: {} (virus: {})",
                            result.engine, file_path, result.virus
                        )),
                    );
                }
            }
            // BUG-20261127-044：exec 族载荷键是 command（shell.rs/async_shell.rs
            // schema required 键）——旧守卫 `!file_path.is_empty()` 读顶层
            // path/save_path（exec 族 schema 不存在），对真实载荷恒死代码，
            // command 本体零扫描。与 cron 臂同构：内容扫 command 本体；工具
            // 清单对齐 extract_paths_from_args（BUG-20261107-009 纪律：白名单
            // 式 match 表同步补臂）。path/save_path 文件臂保留（既有测试夹具
            // 与潜在调用方可能显式带 path 指向已落盘可执行文件）。
            "exec" | "execute_command" | "shell" | "exec_async" | "process_exec"
            | "background_start" | "mcp_discover" => {
                if let Some(cmd) = args.get("command").and_then(|v| v.as_str())
                    && !cmd.is_empty()
                {
                    let result = self.scan_content(cmd.as_bytes()).await;
                    if result.blocked {
                        return (
                            false,
                            Some(format!(
                                "virus detected by {}: command (virus: {})",
                                result.engine, result.virus
                            )),
                        );
                    }
                }
                if !file_path.is_empty() {
                    let result = self.scan_file(Path::new(file_path)).await;
                    if result.blocked {
                        return (
                            false,
                            Some(format!(
                                "virus detected by {}: {} (virus: {})",
                                result.engine, file_path, result.virus
                            )),
                        );
                    }
                }
            }
            "web_fetch" => {
                // Scan saved file if present
                if !file_path.is_empty() {
                    let result = self.scan_file(Path::new(file_path)).await;
                    if result.blocked {
                        return (
                            false,
                            Some(format!(
                                "virus detected by {}: {} (virus: {})",
                                result.engine, file_path, result.virus
                            )),
                        );
                    }
                }
                // Scan inline content fields
                for key in &["content", "data", "body", "html"] {
                    if let Some(content) = args.get(*key).and_then(|v| v.as_str())
                        && !content.is_empty()
                    {
                        let result = self.scan_content(content.as_bytes()).await;
                        if result.blocked {
                            return (
                                false,
                                Some(format!(
                                    "virus detected by {}: content from web_fetch (virus: {})",
                                    result.engine, result.virus
                                )),
                            );
                        }
                    }
                }
            }
            "screen_capture" | "install_skill" if !file_path.is_empty() => {
                let result = self.scan_file(Path::new(file_path)).await;
                if result.blocked {
                    return (
                        false,
                        Some(format!(
                            "virus detected by {}: {} (virus: {})",
                            result.engine, file_path, result.virus
                        )),
                    );
                }
            }
            "cron" => {
                // cron can schedule shell commands — scan referenced paths
                if let Some(cmd) = args.get("command").and_then(|v| v.as_str())
                    && !cmd.is_empty()
                {
                    let result = self.scan_content(cmd.as_bytes()).await;
                    if result.blocked {
                        return (
                            false,
                            Some(format!(
                                "virus detected by {}: cron command (virus: {})",
                                result.engine, result.virus
                            )),
                        );
                    }
                }
            }
            // BUG-20261029-171：multiedit 待写内容内嵌 edits[].new_text
            // （顶层无 content 键，写系 content 臂取不到；本函数头的
            // file_path 扩展名闸读顶层 path/save_path，对 multiedit 恒空
            // 不适用）——逐条扫 new_text，不过扩展名闸（over-approve，
            // 与 Layer 7 主拦截的 content 臂同构）。
            "multiedit" => {
                if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                    for edit in edits {
                        if let Some(new_text) = edit.get("new_text").and_then(|v| v.as_str())
                            && !new_text.is_empty()
                        {
                            let result = self.scan_content(new_text.as_bytes()).await;
                            if result.blocked {
                                return (
                                    false,
                                    Some(format!(
                                        "virus detected by {}: multiedit new_text (virus: {})",
                                        result.engine, result.virus
                                    )),
                                );
                            }
                        }
                    }
                }
            }
            _ => {}
        }

        (true, None)
    }

    /// Extract file paths from tool arguments based on tool name.
    pub fn extract_paths_from_args(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Vec<String> {
        let mut paths = Vec::new();

        match tool_name {
            // 2026-11-06：append_file 并入 edit_file（action=append）。
            "file_write" | "file_edit" | "file_append" | "write_file" | "edit_file" => {
                if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                    paths.push(path.to_string());
                }
                if let Some(path) = args.get("file_path").and_then(|v| v.as_str()) {
                    paths.push(path.to_string());
                }
            }
            "download" | "network_download" => {
                if let Some(path) = args.get("save_path").and_then(|v| v.as_str()) {
                    paths.push(path.to_string());
                }
                if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                    paths.push(path.to_string());
                }
            }
            // BUG-20261107-009：background_start（command 与 exec 完全同形，
            // types.rs 归 ProcessExec——「命令本体照常过 8 层管线」承诺）与
            // mcp_discover stdio 臂（BUG-20261102-296 投影 process_exec）此前
            // 无臂 = 命令里的可执行路径 token 不进病毒扫描（BUG-20261028-118
            // 纪律：白名单式 match 表新 ProcessExec 工具必须同步补臂——该次
            // 修了 extract_target/ABAC/Layer 2，Layer 7 本表漏改）。
            "exec" | "shell" | "exec_async" | "process_exec" | "execute_command"
            | "background_start" | "mcp_discover" => {
                if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
                    for part in cmd.split_whitespace() {
                        if part.contains('/') || part.contains('\\') || part.contains('.') {
                            paths.push(part.to_string());
                        }
                    }
                }
            }
            // run_script 载荷是 script 键（脚本源码，内嵌可执行路径同样该扫
            // ——`bash -c './implant'` 的 implant 此前零扫描）。
            "run_script" => {
                if let Some(script) = args.get("script").and_then(|v| v.as_str()) {
                    for part in script.split_whitespace() {
                        if part.contains('/') || part.contains('\\') || part.contains('.') {
                            paths.push(part.to_string());
                        }
                    }
                }
            }
            // BUG-20261029-171：multiedit 载荷内嵌 edits[].path（顶层无
            // path/file_path 键），缺臂 = 目标文件不进路径扫描。
            // BUG-20261028-118 在 extract_target（ABAC/审计面）修过同族
            // 漂移，本表漏改——同类白名单式 match 表新工具必须同步补臂。
            "multiedit" => {
                if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                    for edit in edits {
                        if let Some(path) = edit.get("path").and_then(|v| v.as_str())
                            && !paths.contains(&path.to_string())
                        {
                            paths.push(path.to_string());
                        }
                    }
                }
            }
            "screen_capture" => {
                if let Some(path) = args.get("save_path").and_then(|v| v.as_str()) {
                    paths.push(path.to_string());
                }
                if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                    paths.push(path.to_string());
                }
            }
            "install_skill" => {
                if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                    paths.push(path.to_string());
                }
            }
            "cron" => {
                // Extract paths from scheduled commands
                if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
                    for part in cmd.split_whitespace() {
                        if part.contains('/') || part.contains('\\') || part.contains('.') {
                            paths.push(part.to_string());
                        }
                    }
                }
            }
            _ => {}
        }

        paths
    }

    /// Load engines from a scanner configuration.
    ///
    /// Takes a list of engine configs and creates/registers engines
    /// that are in "installed" state.
    pub fn load_from_configs(&mut self, configs: &[ScannerEngineConfig]) {
        for cfg in configs {
            if cfg.install_status == "installed" {
                debug!("Loading scanner engine: {} ({})", cfg.name, cfg.engine_type);
                self.add_engine(Box::new(StubScanner));
            } else {
                debug!(
                    "Skipping non-installed engine: {} ({})",
                    cfg.name, cfg.install_status
                );
            }
        }
    }

    /// Build the scan chain from a `ScannerFullConfig`.
    ///
    /// Only engines listed in `enabled` (in order) are instantiated.
    /// Engines not in "installed" state are silently skipped.
    pub fn load_from_full_config(&mut self, full_config: &ScannerFullConfig) {
        // Store raw configs.
        self.configs = full_config.engines.clone();

        // Instantiate only enabled engines.
        for name in &full_config.enabled {
            let raw_cfg = match full_config.engines.get(name) {
                Some(c) => c,
                None => {
                    warn!("Engine listed in enabled but has no config: {}", name);
                    continue;
                }
            };

            let engine = match create_engine(name, raw_cfg) {
                Ok(e) => e,
                Err(e) => {
                    warn!("Failed to create engine {}: {}", name, e);
                    continue;
                }
            };

            // Skip engines not installed.
            if let Some(state) = raw_cfg.get("state").and_then(|s| s.get("install_status"))
                && let Some(status) = state.as_str()
                && status != INSTALL_STATUS_INSTALLED
            {
                debug!("Skipping engine {} (status: {})", name, status);
                continue;
            }

            self.engines.push(engine);
        }

        // BUG-20261107-010：接线扩展名规则。scan_extensions/skip_extensions
        // 此前声名未读取——链级 rules 恒空（全扫），配置的跳过清单对
        // scan_file 路径扫描静默失效（get_extension_rules 只有测试调用）。
        // 内容臂 scan_content 无规则闸，不受影响（保持全覆盖）。
        self.apply_config_rules();
    }

    /// 从已存引擎原始配置重新推导扩展名规则（scan_extensions/skip_extensions）。
    ///
    /// 生产装配（load_from_full_config）与配置热更新后调用；配置无扩展名键
    /// 时落空规则 = 全扫（与默认行为一致，不意外收窄扫描面）。
    pub fn apply_config_rules(&mut self) {
        self.rules = self.get_extension_rules();
    }

    /// Get extension rules from the first engine config that has ClamAV-style
    /// extension settings. Returns empty rules if none found.
    ///
    /// `configs` 是 HashMap，`values()` 迭代序是进程随机态——多引擎都配了
    /// scan_extensions/skip_extensions 时，「首个含规则的引擎」随重启洗牌 =
    /// 生效扫描面漂移。按引擎名排序迭代（字典序最小含规则引擎恒胜，
    /// BUG-20261125-078）。
    pub fn get_extension_rules(&self) -> ExtensionRules {
        let mut names: Vec<&String> = self.configs.keys().collect();
        names.sort();
        for name in names {
            let raw = &self.configs[name];
            let scan_ext: Vec<String> = raw
                .get("scan_extensions")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let skip_ext: Vec<String> = raw
                .get("skip_extensions")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            if !scan_ext.is_empty() || !skip_ext.is_empty() {
                return ExtensionRules::new(scan_ext, skip_ext);
            }
        }
        ExtensionRules::default()
    }
}

impl Default for ScanChain {
    fn default() -> Self {
        Self::with_defaults()
    }
}

// ---------------------------------------------------------------------------
// Configuration types
// ---------------------------------------------------------------------------

/// Configuration for a single scanner engine.
#[derive(Debug, Clone)]
pub struct ScannerEngineConfig {
    /// Engine name.
    pub name: String,
    /// Engine type (e.g., "clamav", "stub").
    pub engine_type: String,
    /// Installation status: "pending", "installed", "failed".
    pub install_status: String,
}

/// Full scanner configuration with enabled engines list and per-engine configs.
#[derive(Debug, Clone, Default)]
pub struct ScannerFullConfig {
    /// Ordered list of engine names to enable.
    pub enabled: Vec<String>,
    /// Per-engine raw JSON configs, keyed by engine name.
    pub engines: HashMap<String, serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Shared scan chain
// ---------------------------------------------------------------------------

/// Thread-safe wrapper for ScanChain (shared across pipeline layers).
pub type SharedScanChain = Arc<RwLock<ScanChain>>;

/// Create a new shared scan chain with default configuration.
pub fn shared_scan_chain() -> SharedScanChain {
    Arc::new(RwLock::new(ScanChain::with_defaults()))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
