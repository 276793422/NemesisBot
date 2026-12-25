//! ⛔【SEALED 2026-12-24】第一代文件工具（Go 版迁移遗留），**无生产注册路径**——
//! 经用户拍板保留封存：不删代码、不再修 BUG、不再对齐生产行为。
//!
//! 验尸结论（统一围栏批次 2，2026-12-24）：本模块 7 个工具
//! （ReadFile/WriteFile/ListDir/FileExists/CreateDirectory/DeleteFile/
//! DeleteDir）零生产构造点、零外部引用；生产文件工具是
//! `nemesis-agent::loop_tools::fs`（WorkspaceBoundary 多根围栏）。本模块
//! 的散装围栏检查（`is outside workspace`）不在任何生产链路上。
//!
//! **约定**：行为问题一律在生产实现上处理；删除/接线/改造待用户后续
//! 裁决（对齐 middleware.rs 2026-09-16 裁决口径）。
//!
//! Filesystem tools - read, write, list, etc.

use crate::registry::Tool;
use crate::types::ToolResult;
use async_trait::async_trait;
use nemesis_path::paths::canonicalize_for_compare;
use std::path::{Path, PathBuf};

/// 工作区路径解析 + restrict 边界校验（本模块工具族统一定义）。
///
/// 相对路径相对 workspace 解析；绝对路径原样采纳。`restrict` 开启时双侧
/// 统一归一化（nemesis-path 统一定义）：target 侧 resolve 防 symlink
/// escape；workspace 侧同步 canonicalize，防 Windows 8.3 短名失配（CI
/// runner 的 TEMP 是 C:\Users\RUNNER~1\...，target 经 canonicalize 成长名
/// 后与原始短名串永不相等 → 误拒）。`Path::starts_with` 为
/// 组件级比较。
fn resolve_workspace_path(workspace: &Path, restrict: bool, path: &str) -> Result<PathBuf, String> {
    let target = Path::new(path);
    let canonical = if target.is_absolute() {
        target.to_path_buf()
    } else {
        workspace.join(target)
    };

    if restrict {
        let resolved = canonicalize_for_compare(&canonical);
        let ws = canonicalize_for_compare(workspace);
        if !resolved.starts_with(&ws) {
            return Err(format!("path '{}' is outside workspace", path));
        }
        // S24 TOCTOU 收窄（2026-11-19 自查）：restrict 下返回
        // **已解析形态**——围栏校验通过的就是后续 IO 打开的那条路径，
        // 消除「校验形态 ≠ 打开形态」的表示漂移（symlink / 8.3 短名 /
        // 大小写差异在 open 时被 OS 二次解析的窗口）。诚实边界：校验→
        // 打开间隙的并发组件替换仍属理论窗口，但那是本机并发写者才能
        // 构造的形态（顺序的模型侧构不成 race），已在既有威胁模型外。
        Ok(resolved)
    } else {
        Ok(canonical)
    }
}

/// File read tool.
pub struct ReadFileTool {
    workspace: PathBuf,
    restrict: bool,
}

impl ReadFileTool {
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
        }
    }

    fn validate_path(&self, path: &str) -> Result<PathBuf, String> {
        resolve_workspace_path(&self.workspace, self.restrict, path)
    }
}

/// read_file 单次返回的硬上限（字节）——分段读的二次保险：即便调用方
/// 给了超大 limit 或读了超大文件，单次工具结果也不会顶爆上下文（spill
/// 兜底之前先在工具侧诚实收口，注记指路 offset/limit 分段）。
const READ_FILE_MAX_RETURN_BYTES: usize = 256 * 1024;

/// 返回内容的 UTF-8 安全截断：超上限时按字符边界截并附诚实注记（不超
/// 限原样返回）。全量读与分段读共用同一收口。
fn truncate_read_return(content: &str) -> String {
    if content.len() <= READ_FILE_MAX_RETURN_BYTES {
        return content.to_string();
    }
    let mut end = READ_FILE_MAX_RETURN_BYTES;
    while end > 0 && !content.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n\n[read_file: 内容超过单次返回上限 {} KB，已在此截断；可用 offset/limit 参数分段读取其余部分]",
        &content[..end],
        READ_FILE_MAX_RETURN_BYTES / 1024
    )
}

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }
    fn description(&self) -> &str {
        "Read the contents of a file"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path to read"},
                "offset": {"type": "integer", "description": "Starting line number (1-based). Default: 1 (read from the beginning)"},
                "limit": {"type": "integer", "description": "Maximum number of lines to return. Default: all remaining lines (subject to the per-call return cap)"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let path = match args["path"].as_str() {
            Some(p) => p,
            None => return ToolResult::error("missing 'path' argument"),
        };
        // 分段参数（可选；缺省 = 旧行为全量读）。offset 1-based；limit
        // 行数。非法值诚实报错（不静默纠偏——flag 是当次意志）。
        let offset = match args.get("offset") {
            None | Some(serde_json::Value::Null) => 1usize,
            Some(v) => match v.as_u64() {
                Some(n) if n >= 1 => n as usize,
                _ => {
                    return ToolResult::error(
                        "'offset' must be an integer >= 1 (1-based line number)",
                    );
                }
            },
        };
        let limit = match args.get("limit") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => match v.as_u64() {
                Some(n) if n >= 1 => Some(n as usize),
                _ => return ToolResult::error("'limit' must be an integer >= 1"),
            },
        };

        match self.validate_path(path) {
            Ok(validated) => match tokio::fs::read_to_string(&validated).await {
                Ok(content) => {
                    if offset == 1 && limit.is_none() {
                        // 旧行为：全量读（新增的仅是超限诚实截断）。
                        return ToolResult::success(&truncate_read_return(&content));
                    }
                    // 分段读：行语义（split_inclusive 保真原始行尾，不被
                    // lines() 剥 \r）。结果带头部定位注记，agent 据此决定
                    // 下一次 offset。
                    let total = content.split_inclusive('\n').count();
                    if offset > total {
                        return ToolResult::error(&format!(
                            "offset {offset} 超出文件末尾（共 {total} 行）"
                        ));
                    }
                    let mut taken = 0usize;
                    let mut body = String::new();
                    for line in content
                        .split_inclusive('\n')
                        .skip(offset - 1)
                        .take(limit.unwrap_or(usize::MAX))
                    {
                        body.push_str(line);
                        taken += 1;
                    }
                    let end_line = offset - 1 + taken;
                    let out = format!(
                        "[read_file: 第 {offset}-{end_line} 行，共 {total} 行]\n{}",
                        truncate_read_return(&body)
                    );
                    ToolResult::success(&out)
                }
                Err(e) => ToolResult::error(&format!("failed to read file: {}", e)),
            },
            Err(e) => ToolResult::error(&e),
        }
    }
}

/// File write tool.
pub struct WriteFileTool {
    workspace: PathBuf,
    restrict: bool,
}

impl WriteFileTool {
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
        }
    }

    fn validate_path(&self, path: &str) -> Result<PathBuf, String> {
        resolve_workspace_path(&self.workspace, self.restrict, path)
    }
}

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }
    fn description(&self) -> &str {
        "Write content to a file"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path to write"},
                "content": {"type": "string", "description": "Content to write"}
            },
            "required": ["path", "content"]
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let path = match args["path"].as_str() {
            Some(p) => p,
            None => return ToolResult::error("missing 'path' argument"),
        };
        let content = match args["content"].as_str() {
            Some(c) => c,
            None => return ToolResult::error("missing 'content' argument"),
        };

        let canonical = match self.validate_path(path) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(&e),
        };

        // Create parent directories if needed
        if let Some(parent) = canonical.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            return ToolResult::error(&format!("failed to create directories: {}", e));
        }

        // 原子写（BUG-20261116-010）：tmp+fsync+rename 替代裸直写。
        match nemesis_utils::write_file_atomic_async(&canonical, content.as_bytes(), 0o644).await {
            Ok(()) => ToolResult::success(&format!("wrote {} bytes to {}", content.len(), path)),
            Err(e) => ToolResult::error(&format!("failed to write file: {}", e)),
        }
    }
}

/// List directory tool.
pub struct ListDirTool {
    workspace: PathBuf,
    restrict: bool,
}

impl ListDirTool {
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
        }
    }
}

#[async_trait]
impl Tool for ListDirTool {
    fn name(&self) -> &str {
        "list_dir"
    }
    fn description(&self) -> &str {
        "List contents of a directory"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Directory path"}
            }
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let path = args["path"].as_str().unwrap_or(".");
        let target = match resolve_workspace_path(&self.workspace, self.restrict, path) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(&e),
        };

        match tokio::fs::read_dir(&target).await {
            Ok(mut entries) => {
                let mut listing = Vec::new();
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let file_type = entry.file_type().await;
                    let suffix = match file_type {
                        Ok(ft) if ft.is_dir() => "/",
                        _ => "",
                    };
                    listing.push(format!("{}{}", name, suffix));
                }
                listing.sort();
                ToolResult::success(&listing.join("\n"))
            }
            Err(e) => ToolResult::error(&format!("failed to list directory: {}", e)),
        }
    }
}

/// File exists check tool.
pub struct FileExistsTool {
    workspace: PathBuf,
    restrict: bool,
}

impl FileExistsTool {
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
        }
    }
}

#[async_trait]
impl Tool for FileExistsTool {
    fn name(&self) -> &str {
        "file_exists"
    }
    fn description(&self) -> &str {
        "Check if a file or directory exists"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to check"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let path = match args["path"].as_str() {
            Some(p) => p,
            None => return ToolResult::error("missing 'path' argument"),
        };

        let target = match resolve_workspace_path(&self.workspace, self.restrict, path) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(&e),
        };

        match tokio::fs::metadata(&target).await {
            Ok(meta) => {
                let kind = if meta.is_dir() { "directory" } else { "file" };
                ToolResult::success(&format!("true ({}): {}", kind, path))
            }
            Err(_) => ToolResult::success(&format!("false: {}", path)),
        }
    }
}

/// Create directory tool.
pub struct CreateDirectoryTool {
    workspace: PathBuf,
    restrict: bool,
}

impl CreateDirectoryTool {
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
        }
    }

    fn validate_path(&self, path: &str) -> Result<PathBuf, String> {
        resolve_workspace_path(&self.workspace, self.restrict, path)
    }
}

#[async_trait]
impl Tool for CreateDirectoryTool {
    fn name(&self) -> &str {
        "create_dir"
    }
    fn description(&self) -> &str {
        "Create a directory (and all parent directories)"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Directory path to create"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let path = match args["path"].as_str() {
            Some(p) => p,
            None => return ToolResult::error("missing 'path' argument"),
        };

        let canonical = match self.validate_path(path) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(&e),
        };

        match tokio::fs::create_dir_all(&canonical).await {
            Ok(()) => ToolResult::success(&format!("created directory: {}", path)),
            Err(e) => ToolResult::error(&format!("failed to create directory: {}", e)),
        }
    }
}

/// Delete file tool.
pub struct DeleteFileTool {
    workspace: PathBuf,
    restrict: bool,
}

impl DeleteFileTool {
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
        }
    }

    fn validate_path(&self, path: &str) -> Result<PathBuf, String> {
        resolve_workspace_path(&self.workspace, self.restrict, path)
    }
}

#[async_trait]
impl Tool for DeleteFileTool {
    fn name(&self) -> &str {
        "delete_file"
    }
    fn description(&self) -> &str {
        "Delete a file"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path to delete"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let path = match args["path"].as_str() {
            Some(p) => p,
            None => return ToolResult::error("missing 'path' argument"),
        };

        let canonical = match self.validate_path(path) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(&e),
        };

        // 操作面删除走 fsutil 退避重试（Windows Defender/
        // 索引器瞬时句柄单发必败，fsutil 模块注释与 CI 实证）。重试变体把
        // NotFound 吞成成功（清理语义），操作面「删不存在文件要报错」的
        // 语义由前置存在性检查保留。
        if tokio::fs::metadata(&canonical).await.is_err() {
            return ToolResult::error(&format!("file not found: {}", path));
        }
        let retry_target = canonical.clone();
        match tokio::task::spawn_blocking(move || {
            nemesis_utils::fsutil::remove_file_retry(&retry_target)
        })
        .await
        {
            Ok(Ok(())) => ToolResult::success(&format!("deleted file: {}", path)),
            Ok(Err(e)) => ToolResult::error(&format!("failed to delete file: {}", e)),
            Err(e) => ToolResult::error(&format!("failed to delete file: {}", e)),
        }
    }
}

/// Delete directory tool.
///
/// Deletes a directory and all its contents (recursive). If `restrict` is
/// enabled, the target path must be within the workspace.
pub struct DeleteDirTool {
    workspace: PathBuf,
    restrict: bool,
}

impl DeleteDirTool {
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
        }
    }
}

#[async_trait]
impl Tool for DeleteDirTool {
    fn name(&self) -> &str {
        "delete_dir"
    }

    fn description(&self) -> &str {
        "Delete a directory and all its contents"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Directory path to delete"
                }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let path = match args["path"].as_str() {
            Some(p) => p,
            None => return ToolResult::error("missing 'path' argument"),
        };

        let target = match resolve_workspace_path(&self.workspace, self.restrict, path) {
            Ok(p) => p,
            Err(e) => return ToolResult::error(&e),
        };

        // Check if path exists and is a directory
        match tokio::fs::metadata(&target).await {
            Ok(meta) => {
                if !meta.is_dir() {
                    return ToolResult::error(&format!("'{}' is not a directory", path));
                }
            }
            Err(e) => {
                return ToolResult::error(&format!("failed to access directory '{}': {}", path, e));
            }
        }

        // Remove the directory and all its contents.
        // 操作面删除走 fsutil 退避重试（Windows Defender/
        // 索引器瞬时句柄单发必败，os error 5/32——红测受控句柄复现）。阻塞
        // 实现经 spawn_blocking 进线程池，不占 async executor 线程。
        let retry_target = target.clone();
        match tokio::task::spawn_blocking(move || {
            nemesis_utils::fsutil::remove_dir_all_retry(&retry_target)
        })
        .await
        {
            Ok(Ok(())) => ToolResult {
                for_llm: format!("Directory deleted: {}", path),
                for_user: None,
                silent: true,
                is_error: false,
                is_async: false,
                task_id: None,
            },
            Ok(Err(e)) => ToolResult::error(&format!("failed to delete directory: {}", e)),
            Err(e) => ToolResult::error(&format!("failed to delete directory: {}", e)),
        }
    }
}

#[cfg(test)]
mod tests;
