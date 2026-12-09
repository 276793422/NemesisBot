//! ClamAV integration modules.
//!
//! Provides ClamAV client, daemon management, scanner, updater, config
//! generation, and security pipeline hook.

pub mod client;
pub mod config;
pub mod daemon;
pub mod hook;
pub mod manager;
pub mod ownership;
pub mod scanner;
pub mod updater;

/// Find an executable in the ClamAV installation directory.
pub(crate) fn find_executable(clamav_path: &str, name: &str) -> String {
    let exe_name = if cfg!(target_os = "windows") {
        format!("{}.exe", name)
    } else {
        name.to_string()
    };
    // BUG-20261206-072：`~` 前缀安装路径展开（154 单一真相源——非 ~ 形态
    // 字节不变），join 后引擎探测指向真实路径。
    nemesis_config::expand_tilde(clamav_path)
        .join(&exe_name)
        .to_string_lossy()
        .to_string()
}

#[cfg(test)]
mod cov_tests;
