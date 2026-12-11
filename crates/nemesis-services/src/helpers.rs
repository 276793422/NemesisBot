//! Helpers - Configuration path resolution and bootstrap check.
//!
//! Mirrors the Go `helpers.go` utility functions.

use std::path::PathBuf;

/// Returns the path to the configuration file.
///
/// Checks for local mode first (`.nemesisbot/config.json` in the current directory),
/// then falls back to the user's home directory (`~/.nemesisbot/config.json`).
pub fn get_config_path() -> PathBuf {
    // Check local mode:.nemesisbot in current directory
    let local_path = PathBuf::from(".nemesisbot").join("config.json");
    if local_path.parent().is_some_and(|p| p.exists()) {
        return local_path;
    }

    // Fall back to home directory
    if let Some(home_dir) = dirs_home_dir() {
        return home_dir.join(".nemesisbot").join("config.json");
    }

    // Last resort: use local path
    local_path
}

/// Checks if `BOOTSTRAP.md` exists in the workspace directory.
///
/// If it exists, the heartbeat LLM call should be skipped.
pub fn should_skip_heartbeat_for_bootstrap(workspace: &std::path::Path) -> bool {
    workspace.join("BOOTSTRAP.md").exists()
}

/// Attempt to resolve the user's home directory.
fn dirs_home_dir() -> Option<PathBuf> {
    // Try the standard approach first
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        // BUG-20261211-004：fallback 必须落真源 dirs::home_dir()（workspace
        // 单一真相源纪律，workspace Cargo.toml home-dir 段注释）。此前此处
        // 是自写 `mod home` stub 重跑与首段完全相同的 env 链（唯一差异无
        // exists filter）——HOME/USERPROFILE 缺失或设错时 fallback 永远
        // 返回与首段相同的假路径（死分支，注释声称的「dirs crate behavior」
        // 从未发生）。dirs crate Windows 走 SHGetKnownFolderPath、Unix 走
        // getpwuid，env 全缺时仍能定位真实 home。
        .or_else(dirs::home_dir)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
