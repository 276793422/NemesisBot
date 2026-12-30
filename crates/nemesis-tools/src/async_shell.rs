//! ⛔【SEALED 2026-12-24】第一代异步执行工具（Go 版迁移遗留），**无生产注册
//! 路径**——经用户拍板保留封存：不删代码、不再修 BUG、不再对齐生产行为。
//!
//! 验尸结论（统一围栏批次 2，2026-12-24）：AsyncExecTool 零生产构造点、
//! 零外部引用。其内置 deny 词表（下方 DEFAULT_DENY_PATTERNS）与生产 exec
//! 族的真相源（shell.rs DEFAULT_EXEC_DENY_ENTRIES）**不同源**，仅为本
//! 封存件私有，勿混淆。生产后台任务走 `nemesis-agent::loop_tools` 的
//! background_start（WorkspaceBoundary 围栏）。行为问题一律在生产实现上
//! 处理；删除/接线/改造待用户后续裁决（对齐 middleware.rs 2026-09-16
//! 裁决口径）。
//!
//! Async shell execution tool - starts applications and returns quickly.

use crate::registry::Tool;
use crate::types::ToolResult;
use async_trait::async_trait;
use nemesis_path::paths::canonicalize_for_compare;
use regex::Regex;
use std::path::PathBuf;
use std::time::Duration;

/// Default dangerous command patterns (lowercase).
const DEFAULT_DENY_PATTERNS: &[&str] = &[
    "rm -rf /",
    "rm -rf /*",
    "rm -rf ~",
    "sudo rm",
    "sudo ",
    "mkfs.",
    "dd if=",
    ":(){ :|:& };:",
    "> /dev/sda",
    "chmod -R 777 /",
    "chown -R",
    "shutdown",
    "reboot",
    "halt",
    "poweroff",
    "init 0",
    "init 6",
    "format ",
    "del /f /s /q C:",
    "rd /s /q C:",
    "net user",
    "net localgroup administrators",
];

/// Compile the default deny patterns into Regex objects.
/// These use case-insensitive substring matching (same approach as the Go version
/// which lowercases both command and pattern before comparison).
fn default_deny_patterns() -> Vec<Regex> {
    DEFAULT_DENY_PATTERNS
        .iter()
        .filter_map(|p| Regex::new(&format!("(?i){}", regex::escape(p))).ok())
        .collect()
}

/// Async exec tool - starts applications asynchronously.
pub struct AsyncExecTool {
    working_dir: PathBuf,
    default_wait: Duration,
    restrict: bool,
    /// Compiled deny patterns (regex-based, matching Go version).
    deny_patterns: Vec<Regex>,
}

impl AsyncExecTool {
    /// Create a new async exec tool with default deny patterns.
    pub fn new(working_dir: &str, restrict: bool) -> Self {
        Self {
            working_dir: PathBuf::from(working_dir),
            default_wait: Duration::from_secs(3),
            restrict,
            deny_patterns: default_deny_patterns(),
        }
    }

    /// Create a new async exec tool with configuration options.
    ///
    /// Mirrors Go's `NewAsyncExecToolWithConfig`. Accepts optional custom deny
    /// patterns and an `enable_deny_patterns` flag. If `enable_deny_patterns`
    /// is false, all deny patterns are cleared (allowing all commands).
    /// If custom patterns are provided and non-empty, they replace the defaults.
    pub fn new_with_config(
        working_dir: &str,
        restrict: bool,
        custom_deny_patterns: Option<&[&str]>,
        enable_deny_patterns: bool,
    ) -> Self {
        let deny_patterns = if enable_deny_patterns {
            match custom_deny_patterns {
                Some(patterns) if !patterns.is_empty() => {
                    tracing::info!("[Shell] Using custom deny patterns: {:?}", patterns);
                    patterns
                        .iter()
                        .filter_map(|p| {
                            let re = Regex::new(p);
                            match &re {
                                Ok(_) => re.ok(),
                                Err(e) => {
                                    tracing::warn!(
                                        "[Shell] Invalid custom deny pattern {:?}: {}",
                                        p,
                                        e
                                    );
                                    None
                                }
                            }
                        })
                        .collect()
                }
                _ => default_deny_patterns(),
            }
        } else {
            tracing::warn!("[Shell] Deny patterns are disabled. All commands will be allowed.");
            Vec::new()
        };

        Self {
            working_dir: PathBuf::from(working_dir),
            default_wait: Duration::from_secs(3),
            restrict,
            deny_patterns,
        }
    }

    /// Set the default wait time for process startup confirmation.
    pub fn set_default_wait(&mut self, wait: Duration) {
        self.default_wait = wait;
    }

    /// Set whether to restrict commands to the workspace directory.
    pub fn set_restrict_to_workspace(&mut self, restrict: bool) {
        self.restrict = restrict;
    }

    /// Set allowed command patterns (additional patterns beyond the deny list).
    /// Currently the tool uses a deny-list approach; this is reserved for future
    /// allow-list support where only matching patterns would be permitted.
    pub fn set_allow_patterns(&mut self, _patterns: &[&str]) {
        // Reserved for future allow-list implementation
    }

    /// Check if a command contains dangerous patterns.
    fn is_dangerous(&self, command: &str) -> bool {
        self.deny_patterns.iter().any(|p| p.is_match(command))
    }

    /// Guard command against security policies.
    fn guard_command(&self, command: &str) -> Result<(), String> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err("empty command".to_string());
        }
        if self.is_dangerous(trimmed) {
            return Err("Command blocked by safety guard (dangerous pattern detected)".to_string());
        }
        if self.restrict {
            let lower = trimmed.to_lowercase();
            if lower.contains("..\\") || lower.contains("../") {
                return Err("Command blocked by safety guard (path traversal detected)".to_string());
            }
        }
        Ok(())
    }

    /// Extract process name from a command string.
    ///
    /// BUG-20261216-009：首字符引号 = 可执行体是带空格路径的引号 token
    /// （引号存在的唯一理由）——整段取到闭引号，不被空白劈开；残缺形态
    /// （无闭引号）回落首词。此前顶部 trim_matches 剥引号后按空白劈开，
    /// "C:\Program Files\app.exe" 的首词落在 "C:\Program"（stem "Program"）
    /// ——活性复检查错误镜像名，成功启动被误报「exited quickly」。
    fn extract_process_name(command: &str) -> String {
        let trimmed = command.trim();
        let exec_name = if let Some(rest) = trimmed.strip_prefix('"') {
            match rest.find('"') {
                Some(i) => &rest[..i],
                None => rest.split_whitespace().next().unwrap_or(""),
            }
        } else {
            trimmed.split_whitespace().next().unwrap_or("")
        };
        if exec_name.is_empty() {
            return String::new();
        }
        let name = std::path::Path::new(exec_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(exec_name);
        name.to_string()
    }

    /// Check if a process is running by name (best-effort).
    async fn check_process_running(process_name: &str) -> bool {
        if cfg!(target_os = "windows") {
            // Use tasklist to check
            // BUG-20261226-021：windows 子系统进程 spawn tasklist 须挂
            // CREATE_NO_WINDOW（黑窗纪律）。
            let mut cmd = tokio::process::Command::new("tasklist");
            cmd.args(["/FI", &format!("IMAGENAME eq {}.exe", process_name), "/NH"]);
            #[cfg(target_os = "windows")]
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            let result = cmd.output().await;
            match result {
                Ok(output) => {
                    // BUG-20261231-006：tasklist 输出走 OEM 码页——非 ASCII
                    // 进程名（中文 exe）在 lossy 下打成 U+FFFD 致 contains
                    // 恒假（活性探检查误报未运行）。
                    let stdout = nemesis_utils::child_decode::decode_child_output(&output.stdout)
                        .to_lowercase();
                    stdout.contains(&format!("{}.exe", process_name.to_lowercase()))
                }
                Err(_) => false,
            }
        } else {
            // Use pgrep on Unix
            let result = tokio::process::Command::new("pgrep")
                .args(["-x", process_name])
                .output()
                .await;
            match result {
                Ok(output) => !output.stdout.is_empty(),
                Err(_) => false,
            }
        }
    }
}

#[async_trait]
impl Tool for AsyncExecTool {
    fn name(&self) -> &str {
        "exec_async"
    }

    fn description(&self) -> &str {
        "Start an application asynchronously and return quickly after confirming startup"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "The application command to start"},
                "working_dir": {"type": "string", "description": "Working directory (optional)"},
                "wait_seconds": {
                    "type": "integer",
                    "description": "Seconds to wait for startup confirmation (1-10, default: 3)",
                    "default": 3,
                    "minimum": 1,
                    "maximum": 10
                }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let command = match args["command"].as_str() {
            Some(c) => c,
            None => return ToolResult::error("command is required"),
        };

        // Resolve working directory
        let cwd = match args["working_dir"].as_str() {
            Some(d) if !d.is_empty() => {
                let p = PathBuf::from(d);
                // restrict 侧此前完全不看 args working_dir
                // ——任意绝对路径即可把工作目录钉到工作区外（cwd 边界失效）。
                // 对齐 ExecTool/ShellTool 同款双侧归一化检查。
                if self.restrict {
                    let target = if p.is_absolute() {
                        p.clone()
                    } else {
                        self.working_dir.join(&p)
                    };
                    let resolved = canonicalize_for_compare(&target);
                    let ws = canonicalize_for_compare(&self.working_dir);
                    if !resolved.starts_with(&ws) {
                        return ToolResult::error(&format!(
                            "Access denied: working_dir '{}' is outside workspace",
                            d
                        ));
                    }
                }
                p
            }
            _ => self.working_dir.clone(),
        };

        // Guard
        if let Err(e) = self.guard_command(command) {
            return ToolResult::error(&e);
        }

        // Parse wait time
        let wait_secs = args["wait_seconds"]
            .as_u64()
            .unwrap_or(self.default_wait.as_secs())
            .clamp(1, 10);
        let wait = Duration::from_secs(wait_secs);

        let process_name = Self::extract_process_name(command);

        // Launch the process
        let (shell, flag): (&str, &str) = if cfg!(target_os = "windows") {
            ("cmd", "/C")
        } else {
            ("sh", "-c")
        };

        // （扩展计划）：spawn 前剥继承环境中的凭据类变量
        // （security.sanitize_child_env 可关，默认开）。
        let mut spawn_cmd = tokio::process::Command::new(shell);
        spawn_cmd.arg(flag).arg(command).current_dir(&cwd);
        // BUG-20261226-021：windows 子系统进程 spawn 后台 shell 须挂
        // CREATE_NO_WINDOW（黑窗纪律）。
        #[cfg(target_os = "windows")]
        spawn_cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let stripped = nemesis_utils::env_sanitize::sanitize_tokio_command(&mut spawn_cmd);
        if stripped > 0 {
            tracing::debug!("[AsyncShell] env sanitized: {stripped} vars stripped");
        }
        let launch_result = spawn_cmd.spawn();

        let mut child = match launch_result {
            Ok(c) => c,
            Err(e) => {
                return ToolResult::error(&format!("Failed to start command: {}", e));
            }
        };

        // Wait a bit for the process to start
        tokio::time::sleep(wait).await;

        // Check if process is still running
        let still_running = match child.try_wait() {
            Ok(Some(_status)) => {
                // Process already exited
                false
            }
            Ok(None) => {
                // Still running
                true
            }
            Err(_) => {
                // Cannot determine status, check by name
                Self::check_process_running(&process_name).await
            }
        };

        // Also check by name if the child still appears running
        let confirmed = if still_running {
            true
        } else {
            Self::check_process_running(&process_name).await
        };

        if confirmed {
            ToolResult::success(&format!(
                "Application started successfully: {}\nProcess is running",
                command
            ))
        } else {
            ToolResult::error(&format!(
                "Application started but exited quickly (may have crashed): {}",
                command
            ))
        }
    }
}

#[cfg(test)]
mod tests;
