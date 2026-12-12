//! Embedded static resources and workspace templates.
//!
//! Uses `include_dir!` to embed:
//! - Web UI static files at compile time
//! - Workspace templates (skills, scripts, memory, md files)
//!
//! Static files are served directly from memory — zero disk IO.

use include_dir::{Dir, include_dir};
use std::sync::Arc;

/// Embedded static files from `crates/nemesis-web/static/`.
///
/// At compile time this pulls in all Web UI files (HTML, CSS, JS, fonts).
/// At runtime, if files exist on disk next to the executable, those are
/// preferred (allows updating without recompiling).
///
/// web-static 关：整段前端不进二进制（IoT/纯 API 形态省 ~1.2-2.9MB）——
/// 只剩 exe 旁 `static/` 目录的运行期磁盘兜底。
#[cfg(feature = "web-static")]
static EMBEDDED_STATIC: Dir = include_dir!("$CARGO_MANIFEST_DIR/../crates/nemesis-web/static");

/// Embedded workspace templates from `nemesisbot/workspace/`.
///
/// Mirrors Go's `//go:embed workspace` — includes personality files,
/// built-in skills, scripts, memory template, etc.
pub(crate) static EMBEDDED_WORKSPACE: Dir = include_dir!("$CARGO_MANIFEST_DIR/workspace");

/// 构建形态清单（system.features WSAPI 数据源）：build.rs 从
/// scripts/customize/features.toml（feature 清单统一定义）解析生成，
/// `enabled` 按本构建的 CARGO_FEATURE_* env 判定 = 真实编译态。
/// 清单缺失时 build.rs 落 `[]` 兜底。
pub const FEATURES_MANIFEST_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/features.json"));

// ---------------------------------------------------------------------------
// In-memory static file serving
// ---------------------------------------------------------------------------

/// Static file provider backed by compile-time embedded `include_dir::Dir`.
///
/// Files are served directly from the binary — zero disk IO.
#[cfg(feature = "web-static")]
pub struct EmbeddedStaticFiles(&'static Dir<'static>);

#[cfg(feature = "web-static")]
impl EmbeddedStaticFiles {
    pub fn new(dir: &'static Dir<'static>) -> Self {
        Self(dir)
    }
}

#[cfg(feature = "web-static")]
impl nemesis_web::StaticFiles for EmbeddedStaticFiles {
    fn get_file(&self, path: &str) -> Option<Vec<u8>> {
        let path = path.trim_start_matches('/');
        if path.contains("..") {
            return None;
        }
        self.0.get_file(path).map(|f| f.contents().to_vec())
    }

    fn list_files(&self) -> Vec<String> {
        let mut files = Vec::new();
        collect_files(self.0, &mut files);
        files
    }
}

/// web-static 关的空 provider：内嵌面不存在，get_file 恒 None（磁盘
/// 兜底在 [`resolve_static_files`] 的目录探测层，先于本类型被命中）。
#[cfg(not(feature = "web-static"))]
struct NoEmbeddedStatic;

#[cfg(not(feature = "web-static"))]
impl nemesis_web::StaticFiles for NoEmbeddedStatic {
    fn get_file(&self, _path: &str) -> Option<Vec<u8>> {
        None
    }

    fn list_files(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Resolve the static files provider for the web server.
///
/// Priority:
/// 1. `static/` directory next to the executable (development override)
/// 2. Compile-time embedded files served from memory (production)
pub fn resolve_static_files() -> Arc<dyn nemesis_web::StaticFiles> {
    // Development override: disk directory next to executable
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        let disk_static = exe_dir.join("static");
        if disk_static.exists() && disk_static.is_dir() {
            tracing::info!(
                path = %disk_static.display(),
                "[Main] Serving static files from disk (development override)"
            );
            return Arc::new(nemesis_web::DirectoryStaticFiles::new(disk_static));
        }
    }

    // Production: serve directly from embedded memory
    #[cfg(feature = "web-static")]
    {
        tracing::info!("[Main] Serving static files from embedded memory (zero disk IO)");
        Arc::new(EmbeddedStaticFiles::new(&EMBEDDED_STATIC))
    }
    #[cfg(not(feature = "web-static"))]
    {
        tracing::warn!(
            "[Main] 前端静态资源未编译进本构建（web-static 关）——Dashboard 仅当 exe 旁存在 static/ 目录时可用"
        );
        Arc::new(NoEmbeddedStatic)
    }
}

/// Resolve the static files directory for the web server (legacy).
///
/// **Deprecated**: Use [`resolve_static_files`] instead, which serves files
/// directly from memory without extracting to disk.
///
/// Only returns a disk path when `static/` exists next to the executable.
#[deprecated(note = "Use resolve_static_files() instead for in-memory serving")]
#[allow(dead_code)]
pub fn resolve_embedded_static_dir() -> Option<String> {
    // Only check disk — no more temp extraction
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        let disk_static = exe_dir.join("static");
        if disk_static.exists() && disk_static.is_dir() {
            return Some(disk_static.to_string_lossy().to_string());
        }
    }
    None
}

/// 提取排除清单（2026-11-16 人格预装语义重构）——EMBEDDED_WORKSPACE 提取
/// 时跳过的顶层条目（按相对路径**首组件**判定，两函数共用）：
/// - `personas`：人格槽不再预装落盘（用户拍板 B 项——内置人格必须手动
///   下载才落地；内置页兜底走 nemesis-web 独立 BUILTIN_PERSONAS_DIR
///   嵌入，不受本排除影响）；onboard Step 9.5 只物化 default/custom 两槽。
/// - `IDENTITY.md` / `SOUL.md` / `USER.md`：身份三件归 Step 9 从
///   `default/` 权威源安装（消除「Step 8 先提取空白模板占位 → Step 9
///   Seed 存在即跳过静默截胡老贾」的双真相源分裂）。
///
/// 白名单式最小排除：未来新增的顶层模板默认照常提取。
const EXTRACT_EXCLUDED_ENTRIES: &[&str] = &["personas", "IDENTITY.md", "SOUL.md", "USER.md"];

/// 嵌入相对路径的首组件是否在 [`EXTRACT_EXCLUDED_ENTRIES`] 内。
/// include_dir 的 `File::path()` 恒相对嵌入根，顶层排除判定对任意
/// 嵌套层级成立（`personas/bug-analyst/…` 首组件 = `personas`）。
fn is_extract_excluded(rel_path: &std::path::Path) -> bool {
    match rel_path.components().next() {
        Some(std::path::Component::Normal(name)) => EXTRACT_EXCLUDED_ENTRIES
            .iter()
            .any(|e| name == std::ffi::OsStr::new(e)),
        _ => false,
    }
}

/// 用户数据保护清单（BUG-20261212-109）——**仅 overwrite 提取路径**跳过
/// 的顶层条目（首组件判定，同 [`is_extract_excluded`] 机制）。这些条目
/// 是用户的运行期数据而非模板：Cli 模式 re-onboard 的「恢复损坏模板」
/// 语义不该连用户数据一起清零：
/// - `memory`：MEMORY.md 是长期记忆（AGENT.md 明文「可自由编辑」）——
///   re-onboard 抹掉记忆 = 数据丢失。
/// - `TOOLS.md`：AGENT.md 定位为「本地笔记」，agent 运行期写入。
/// - `connectors`：connector.toml 是用户实例配置（真实地址/凭据手工填入），
///   模板里只有占位注释——覆盖 = 用户实例配置全灭。
///
/// 身份三件（IDENTITY/SOUL/USER.md）不在此列：它们由 Step 9 从 default/
/// 权威源安装（有意的 re-onboard 修复语义）。
const OVERWRITE_PROTECTED_ENTRIES: &[&str] = &["memory", "TOOLS.md", "connectors"];

/// 嵌入相对路径的首组件是否在 [`OVERWRITE_PROTECTED_ENTRIES`] 内。
fn is_overwrite_protected(rel_path: &std::path::Path) -> bool {
    match rel_path.components().next() {
        Some(std::path::Component::Normal(name)) => OVERWRITE_PROTECTED_ENTRIES
            .iter()
            .any(|e| name == std::ffi::OsStr::new(e)),
        _ => false,
    }
}

/// Recursively extract an embedded directory to disk.
///
/// Note: `include_dir`'s `File::path()` returns paths relative to the
/// **root** embedded directory, not the current subdirectory. All files
/// must therefore be joined against the `base` (root output) directory,
/// and the same `base` is passed through recursive calls to avoid
/// duplicate path nesting (e.g. `css/css/theme.css`).
fn extract_dir(dir: &Dir, base: &std::path::Path) -> std::io::Result<()> {
    for file in dir.files() {
        if is_extract_excluded(file.path()) {
            continue;
        }
        let file_path = base.join(file.path());
        // BUG-20261212-109：用户数据保护 = **已存在才跳过**（保护的是
        // 既有用户内容，不是拒绝供给模板——全新安装必须照常落模板）。
        if is_overwrite_protected(file.path()) && file_path.exists() {
            continue;
        }
        if let Some(parent) = file_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&file_path, file.contents())?;
    }

    for subdir in dir.dirs() {
        // Pass the SAME base directory — do NOT join with subdir.path()
        // because file paths are already relative to the root.
        extract_dir(subdir, base)?;
    }

    Ok(())
}

/// Get a specific embedded file by path.
#[allow(dead_code)]
#[cfg(feature = "web-static")]
pub fn get_embedded_file(path: &str) -> Option<&'static [u8]> {
    EMBEDDED_STATIC.get_file(path).map(|f| f.contents())
}

/// Extract all embedded workspace templates to the target directory.
///
/// Mirrors Go's `copyEmbeddedToTarget()` — walks the embedded `workspace/`
/// directory and copies every file to `target_dir`, preserving structure.
/// Does not overwrite existing files (allows user customizations to survive).
#[allow(dead_code)]
pub fn extract_workspace_templates(target_dir: &std::path::Path) -> std::io::Result<()> {
    extract_dir_skip_existing(&EMBEDDED_WORKSPACE, target_dir)
}

/// Extract all embedded workspace templates, **always overwriting** existing files.
///
/// Used by `onboard` to ensure template files are restored to their original
/// state. Mirrors Go's `copyEmbeddedToTarget()` which always overwrites.
/// BUG-20261212-109：用户数据条目（[`OVERWRITE_PROTECTED_ENTRIES`]）例外
/// ——已存在时跳过，re-onboard 只恢复模板、不清用户数据。
pub fn extract_workspace_templates_overwrite(target_dir: &std::path::Path) -> std::io::Result<()> {
    extract_dir(&EMBEDDED_WORKSPACE, target_dir)
}

/// Recursively extract an embedded directory, skipping files that already exist.
#[allow(dead_code)]
fn extract_dir_skip_existing(dir: &Dir, base: &std::path::Path) -> std::io::Result<()> {
    for file in dir.files() {
        if is_extract_excluded(file.path()) {
            continue;
        }
        let file_path = base.join(file.path());
        if let Some(parent) = file_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Skip if file already exists (user may have customized)
        if !file_path.exists() {
            std::fs::write(&file_path, file.contents())?;
        }
    }

    for subdir in dir.dirs() {
        extract_dir_skip_existing(subdir, base)?;
    }

    Ok(())
}

/// List all embedded file paths.
#[allow(dead_code)]
#[cfg(feature = "web-static")]
pub fn list_embedded_files() -> Vec<String> {
    let mut files = Vec::new();
    collect_files(&EMBEDDED_STATIC, &mut files);
    files
}

#[allow(dead_code)]
#[cfg(feature = "web-static")]
fn collect_files(dir: &Dir, files: &mut Vec<String>) {
    for file in dir.files() {
        files.push(file.path().to_string_lossy().replace('\\', "/"));
    }
    for subdir in dir.dirs() {
        collect_files(subdir, files);
    }
}

#[cfg(test)]
mod tests;
