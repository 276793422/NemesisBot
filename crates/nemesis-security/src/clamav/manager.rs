//! ClamAV manager - top-level orchestrator.
//!
//! Manages the daemon lifecycle, scanner, updater, and provides the scan hook.
//! Mirrors the Go `clamav.Manager` from `module/security/scanner/clamav/manager.go`.

use super::config::{self, DaemonConfig};
use super::daemon::Daemon;
use super::hook::ScanHook;
use super::scanner::{Scanner, ScannerConfig};
use super::updater::{Updater, UpdaterConfig};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Manager configuration.
#[derive(Debug, Clone)]
pub struct ManagerConfig {
    pub enabled: bool,
    pub clamav_path: String,
    pub data_dir: String,
    pub address: String,
    pub scanner: Option<ScannerConfig>,
    pub update_interval: String,
}

/// Top-level ClamAV integration manager.
///
/// Manages the daemon lifecycle, scanner, updater, and provides the scan hook.
/// The initialization sequence mirrors Go's `Manager.Start()`:
/// 1. Auto-detect ClamAV path if not set
/// 2. Setup data directories (database, config, temp)
/// 3. Generate clamd.conf and freshclam.conf
/// 4. Download virus database if stale
/// 5. Start daemon and wait for readiness
/// 6. Create scanner and hook
/// 7. Start auto-update goroutine if configured
pub struct Manager {
    config: ManagerConfig,
    daemon: Option<Arc<Daemon>>,
    scanner: Option<Arc<Scanner>>,
    updater: Option<Arc<Updater>>,
    hook: Option<Arc<ScanHook>>,
    started: AtomicBool,
}

impl Manager {
    pub fn new(config: ManagerConfig) -> Self {
        Self {
            config,
            daemon: None,
            scanner: None,
            updater: None,
            hook: None,
            started: AtomicBool::new(false),
        }
    }

    /// Start all ClamAV components.
    ///
    /// This performs the full initialization sequence:
    /// 1. Auto-detect ClamAV path if not configured
    /// 2. Create data directories (database, config, temp)
    /// 3. Generate clamd.conf and freshclam.conf configuration files
    /// 4. Download virus database if stale (via freshclam)
    /// 5. Start clamd daemon and wait for readiness
    /// 6. Create scanner connected to the daemon
    /// 7. Create scan hook for security pipeline integration
    /// 8. Start periodic auto-update if configured
    pub async fn start(&mut self) -> Result<(), String> {
        if self.started.load(Ordering::SeqCst) {
            return Err("ClamAV manager already started".to_string());
        }

        if !self.config.enabled {
            tracing::info!("[Scanner] ClamAV integration is disabled");
            return Ok(());
        }

        // Step 1: Auto-detect ClamAV path if not set
        let mut clamav_path = self.config.clamav_path.clone();
        if clamav_path.is_empty() {
            clamav_path = config::detect_clamav_path().ok_or_else(|| {
                "ClamAV installation not found; set clamav_path in config or install ClamAV"
                    .to_string()
            })?;
            tracing::info!(path = %clamav_path, "[Scanner] Auto-detected ClamAV");
        }
        // BUG-20261206-072：`~` 前缀路径先展开再 canonicalize（细节见
        // BUG-20261206-072 文档——无展开会静默在 cwd 下建字面 ~ 目录树）。
        let clamav_path = nemesis_config::expand_tilde(&clamav_path)
            .to_string_lossy()
            .to_string();

        // Resolve to absolute path
        let clamav_path = std::path::Path::new(&clamav_path)
            .canonicalize()
            .unwrap_or_else(|_| std::path::PathBuf::from(&clamav_path))
            .to_string_lossy()
            .to_string();

        // Step 2: Setup data directories. Default to the ClamAV install dir:
        // its `database/` subdir is where the virus DB already lives. Do NOT
        // fall back to the system temp dir — that directory is empty, so clamd
        // would load zero signatures and silently report every file as clean.
        let data_dir = if self.config.data_dir.is_empty() {
            std::path::PathBuf::from(&clamav_path)
        } else {
            nemesis_config::expand_tilde(&self.config.data_dir)
        };
        let data_dir = data_dir
            .canonicalize()
            .unwrap_or(data_dir)
            .to_string_lossy()
            .to_string();

        let db_dir = Path::new(&data_dir).join("database");
        let config_dir = Path::new(&data_dir).join("config");
        let temp_dir = Path::new(&data_dir).join("temp");
        let log_dir = Path::new(&data_dir).join("logs");

        for dir in [&db_dir, &config_dir, &temp_dir, &log_dir] {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("failed to create directory {}: {}", dir.display(), e))?;
        }

        // Step 3: Generate configuration files
        let address = if self.config.address.is_empty() {
            "127.0.0.1:3310".to_string()
        } else {
            self.config.address.clone()
        };

        let clamd_conf = config_dir.join("clamd.conf");
        let freshclam_conf = config_dir.join("freshclam.conf");
        let clamd_log = log_dir.join("clamd.log");
        let freshclam_log = log_dir.join("freshclam.log");

        let daemon_cfg = DaemonConfig {
            clamav_path: clamav_path.clone(),
            config_file: clamd_conf.to_string_lossy().to_string(),
            database_dir: db_dir.to_string_lossy().to_string(),
            listen_addr: address.clone(),
            temp_dir: temp_dir.to_string_lossy().to_string(),
            log_file: clamd_log.to_string_lossy().to_string(),
            ..Default::default()
        };

        config::generate_clamd_config(&daemon_cfg)?;
        config::generate_freshclam_config(
            &db_dir.to_string_lossy(),
            &freshclam_conf.to_string_lossy(),
            &freshclam_log.to_string_lossy(),
        )?;

        // Step 4: Download virus database if stale
        let update_interval = resolve_update_interval(&self.config.update_interval);
        let updater = Updater::new(UpdaterConfig {
            clamav_path: clamav_path.clone(),
            database_dir: db_dir.to_string_lossy().to_string(),
            config_file: freshclam_conf.to_string_lossy().to_string(),
            update_interval,
            mirror_urls: Vec::new(),
        });

        if updater.is_database_stale(Duration::from_secs(24 * 3600)) {
            tracing::info!("[Scanner] Downloading virus database before starting clamd");
            match updater
                .update(tokio_util::sync::CancellationToken::new(), None)
                .await
            {
                Ok(()) => {
                    tracing::info!("[Scanner] Virus database downloaded successfully");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "[Scanner] Initial database download failed");
                }
            }
        }
        self.updater = Some(Arc::new(updater));

        // hard-validate the virus DB exists before spawning. An empty DB
        // makes clamd load 0 signatures and silently report every file as CLEAN
        // (false negatives — malware passes). If the download above failed or
        // was skipped and there's still no DB, refuse to start clamd.
        let main_cvd = Path::new(&db_dir).join("main.cvd");
        if !main_cvd.exists() {
            return Err(format!(
                "virus database missing ({} not found); refusing to start clamd \
                 with empty DB (would silently report all files clean). \
                 Run freshclam or set a valid data_dir.",
                main_cvd.display()
            ));
        }

        // Step 5: Start daemon
        let daemon = Arc::new(Daemon::new(daemon_cfg));
        daemon.start().await?;
        self.daemon = Some(daemon.clone());

        // Step 6: Create scanner
        let mut scanner_cfg = self.config.scanner.clone().unwrap_or_default();
        scanner_cfg.address = address;
        let scanner = Arc::new(Scanner::new(scanner_cfg));
        self.scanner = Some(scanner.clone());

        // Step 7: Create scan hook
        self.hook = Some(Arc::new(ScanHook::new(scanner)));

        // Step 8: Start auto-update if configured
        if update_interval > Duration::ZERO {
            let updater = self.updater.clone();
            // Fire-and-forget: dropping the JoinHandle detaches the updater task.
            tokio::spawn(async move {
                if let Some(ref updater) = updater {
                    updater.start_auto_update().await;
                }
            });
        }

        self.started.store(true, Ordering::SeqCst);
        tracing::info!(
            path = %clamav_path,
            address = %self.config.address,
            data_dir = %data_dir,
            "[Scanner] ClamAV manager started"
        );

        Ok(())
    }

    /// Stop all ClamAV components.
    pub async fn stop(&self) -> Result<(), String> {
        if !self.started.load(Ordering::SeqCst) {
            return Ok(());
        }

        // Stop updater
        if let Some(ref updater) = self.updater {
            updater.stop();
        }

        // Stop daemon
        if let Some(ref daemon) = self.daemon {
            daemon.stop().await?;
        }

        self.started.store(false, Ordering::SeqCst);
        tracing::info!("[Scanner] ClamAV manager stopped");
        Ok(())
    }

    /// Restart the clamd daemon (stop the possibly-dead one + re-spawn). Used
    /// when clamd crashed mid-run (detected via scan failure + ping failure).
    /// Reuses the Daemon instance (config/client unchanged); only the child
    /// process is re-spawned. Does NOT re-do config gen / DB download.
    pub async fn restart(&self) -> Result<(), String> {
        let Some(daemon) = self.daemon.as_ref() else {
            return Err("no daemon to restart".to_string());
        };
        let _ = daemon.stop().await; // stop dead daemon (idempotent, resets running)
        daemon.start().await?; // re-spawn (running reset → start proceeds)
        tracing::info!("[Scanner] clamd restarted after crash");
        Ok(())
    }

    /// Check if the manager is running.
    pub fn is_running(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    /// Get the scan hook for security pipeline integration.
    pub fn hook(&self) -> Option<&Arc<ScanHook>> {
        self.hook.as_ref()
    }

    /// Get the virus scanner.
    pub fn scanner(&self) -> Option<&Arc<Scanner>> {
        self.scanner.as_ref()
    }

    /// Get scanning statistics.
    pub async fn get_stats(&self) -> serde_json::Value {
        let mut stats = serde_json::json!({
            "enabled": self.config.enabled,
            "started": self.started.load(Ordering::SeqCst),
        });

        if let Some(ref scanner) = self.scanner {
            let scan_stats = scanner.get_stats().await;
            stats.as_object_mut().unwrap().insert(
                "scanner".to_string(),
                serde_json::json!({
                    "total_scans": scan_stats.total_scans,
                    "clean_scans": scan_stats.clean_scans,
                    "infected_scans": scan_stats.infected_scans,
                    "errors": scan_stats.errors,
                    "total_bytes": scan_stats.total_bytes,
                }),
            );
        }

        if let Some(ref updater) = self.updater
            && let Some(last_update) = updater.last_update()
            && let Ok(elapsed) = last_update.elapsed()
        {
            stats.as_object_mut().unwrap().insert(
                "last_update_secs_ago".to_string(),
                serde_json::Value::Number(elapsed.as_secs().into()),
            );
        }

        stats
    }
}

/// Parse a human-config duration string: "24h", "1h30m", "1d2h30m15s", or
/// a plain number = seconds ("90" -> 90s, "0" -> disabled).
///
/// Returns `None` for malformed values (unknown characters, a unit without a
/// preceding number, interior whitespace) — the caller warns loudly and
/// falls back to the default instead of silently disabling (BUG-20261116-026:
/// the old parser returned ZERO for "daily"/"123"/"24h30", silently disabling
/// the virus-database auto-update).
///
/// Empty string = `Some(ZERO)` (documented disabled sentinel).
///
/// Arithmetic saturates (aligns with `nemesis-workflow` `parse_duration`,
/// BUG-20261114-057): absurd values degrade to "effectively unlimited".
fn parse_duration_string(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.is_empty() {
        return Some(Duration::ZERO);
    }
    let mut total_secs: u64 = 0;
    let mut current_num: u64 = 0;
    let mut digits_pending = false;
    for ch in s.chars() {
        if let Some(d) = ch.to_digit(10) {
            current_num = current_num.saturating_mul(10).saturating_add(u64::from(d));
            digits_pending = true;
        } else {
            // A unit/garbage character must follow a number ("1h30m"), never
            // lead ("h30", "daily") or interrupt ("1x").
            if !digits_pending {
                return None;
            }
            let unit = match ch {
                'h' => 3600,
                'm' => 60,
                's' => 1,
                'd' => 86400,
                _ => return None,
            };
            total_secs = total_secs.saturating_add(current_num.saturating_mul(unit));
            current_num = 0;
            digits_pending = false;
        }
    }
    // Trailing digits are seconds ("24h30" -> 24h + 30s; "90" -> 90s) —
    // the old parser dropped them entirely (BUG-20261116-026).
    total_secs = total_secs.saturating_add(current_num);
    Some(Duration::from_secs(total_secs))
}

/// Resolve the configured update interval. Malformed values (e.g. "daily",
/// "1 day") parse to `None` and would previously become ZERO = auto-update
/// silently disabled; now they warn loudly and fall back to the 24h default
/// so virus-database updates keep running (BUG-20261116-026).
fn resolve_update_interval(raw: &str) -> Duration {
    match parse_duration_string(raw) {
        Some(d) => d,
        None => {
            tracing::warn!(
                value = %raw,
                "[Scanner] invalid update_interval (expected forms: \"24h\", \"1h30m\", \"1d\", \
                 or plain seconds); falling back to 24h"
            );
            Duration::from_secs(24 * 3600)
        }
    }
}

#[cfg(test)]
mod tests;
