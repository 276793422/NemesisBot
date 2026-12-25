//! 壳自管配置（当前只有 `auto_start` 一个键）。
//!
//! 落宿主 vtable 给的本插件自有配置目录（`get_plugin_owned_config_dir`），
//! 文件名固定 `desktoppet.json`，内容 `{"auto_start": bool}`。
//!
//! 语义纪律：
//! - 缺省关。文件缺失 / 损坏 / 读不了 = `auto_start=false`（待机）——存量升级
//!   默认不蹦，坏文件绝不复活「自动拉起」。
//! - store 走 temp + rename 原子写；rename 失败（Windows 瞬时占用是常态）
//!   兜底直写，再失败把 IO 错误如实抛给调用方。

use std::io;
use std::path::{Path, PathBuf};

/// 配置文件名（落插件自有配置目录）
const CONFIG_FILE_NAME: &str = "desktoppet.json";

/// 壳配置存储。宿主没给自有配置目录 = 无实例（`auto_start` 恒缺省关）。
pub struct ShellConfigStore {
    path: PathBuf,
}

impl ShellConfigStore {
    /// 以目录为根构造存储（文件名固定，不收路径拼装自由度）
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(CONFIG_FILE_NAME),
        }
    }

    /// 配置文件完整路径（报错现场用）
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 读 `auto_start`。文件缺失 / 读失败 / 解析失败 / 类型不对 = false。
    pub fn load(&self) -> bool {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => parse_auto_start(&text),
            Err(_) => false,
        }
    }

    /// 写 `auto_start`（temp + rename 原子写，rename 失败兜底直写）。
    pub fn store(&self, value: bool) -> io::Result<()> {
        let body = serde_json::to_string(&serde_json::json!({ "auto_start": value }))
            .map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, body.as_bytes())?;
        match std::fs::rename(&tmp, &self.path) {
            Ok(()) => Ok(()),
            Err(_) => {
                // Windows 上目标被瞬时占用（杀毒 / 索引器）是常态：兜底直写
                let _ = std::fs::remove_file(&tmp);
                std::fs::write(&self.path, body.as_bytes())
            }
        }
    }
}

/// 解析 `auto_start`（纯函数）。合法形态只有对象里的布尔键；缺席 / 损坏 /
/// 类型不对 / 多余键一律缺省 false——宁可待机，不猜。
pub fn parse_auto_start(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("auto_start").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests;
