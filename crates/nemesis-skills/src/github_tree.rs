//! GitHub Trees API wrapper - downloads skill directories from GitHub.
//!
//! Uses the GitHub Trees API to enumerate files in a skill directory,
//! then downloads each file individually. Supports streaming JSON decoding
//! for large repository trees (65K+ entries).

use std::path::Path;

use reqwest::Client;
use serde::Deserialize;
use tracing::debug;

use nemesis_types::error::{NemesisError, Result};

const DEFAULT_FILE_MAX_SIZE: u64 = 10 * 1024 * 1024; // 10 MB per file

/// Download all files in a skill directory from GitHub using the Trees API.
///
/// Lists the full tree, filters for files under `dir_prefix`, and downloads
/// each file individually.
///
/// # Parameters
/// - `client`: HTTP client to use for requests.
/// - `api_base_url`: GitHub API base URL (e.g., "https://api.github.com").
/// - `raw_base_url`: Raw content base URL (e.g., "https://raw.githubusercontent.com").
/// - `repo`: Repository in "owner/repo" format.
/// - `branch`: Branch name (e.g., "main").
/// - `dir_prefix`: Directory prefix to filter (e.g., "skills/pdf").
/// - `target_dir`: Local directory to write files into.
/// - `max_file_size`: Maximum size per file in bytes (0 = default 10MB).
/// - `total_budget`: Aggregate download budget in bytes across all files
///   (0 = default [`crate::registry::MAX_SKILL_TOTAL_BYTES`]). 检查发生在
///   **写盘前**（文件内容已在内存中）——零落盘超写（BUG-20261114-059）。
pub async fn download_skill_tree_from_github(
    client: &Client,
    api_base_url: &str,
    raw_base_url: &str,
    repo: &str,
    branch: &str,
    dir_prefix: &str,
    target_dir: &str,
    max_file_size: u64,
    total_budget: u64,
) -> Result<()> {
    // Ensure trailing slash for consistent prefix matching.
    // 空前缀 = 仓库根安装：不加斜缀（否则 "/" 匹配不到任何顶层 blob）。
    let mut dir_prefix = dir_prefix.to_string();
    if !dir_prefix.is_empty() && !dir_prefix.ends_with('/') {
        dir_prefix.push('/');
    }

    let max_file_size = if max_file_size == 0 {
        DEFAULT_FILE_MAX_SIZE
    } else {
        max_file_size
    };
    // 聚合预算（0 = 家族默认帽）。三方注册表内容同一信任域，聚合体量
    // 单一真相源 = registry::MAX_SKILL_TOTAL_BYTES（BUG-20261114-059：
    // 旧实现无聚合上限——16MB 树 JSON 可编码 ~160K 条目 × 单文件
    // 10MB 帽 = TB 级落盘，磁盘耗尽 DoS）。
    let total_budget = if total_budget == 0 {
        crate::registry::MAX_SKILL_TOTAL_BYTES
    } else {
        total_budget
    };

    // BUG-20261113-162：api_base 尾斜杠归一 + 分支名 percent-encoding
    // （分支名可合法含 `#`，裸插值会在 `?recursive=1` 前被 fragment 切断）。
    let api_url = format!(
        "{}/repos/{}/git/trees/{}?recursive=1",
        api_base_url.trim_end_matches('/'),
        crate::url_enc::percent_encode_path(repo),
        crate::url_enc::percent_encode_component(branch)
    );

    debug!("Fetching GitHub tree: {}", api_url);

    let response = client
        .get(&api_url)
        .header("Accept", "application/vnd.github.v3+json")
        .send()
        .await
        .map_err(|e| {
            NemesisError::Other(format!(
                "failed to fetch tree: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;

    if !response.status().is_success() {
        let status = response.status();
        let body = nemesis_utils::http_cap::read_error_body(response).await;
        return Err(NemesisError::Other(format!(
            "GitHub Trees API HTTP {}: {}",
            status,
            body.chars().take(512).collect::<String>()
        )));
    }

    // Parse the tree response.
    // BUG-20261114-046：成功响应体 16MB 帽（错误臂已帽的不对称面收口）。
    let body_bytes = nemesis_utils::http_cap::read_body_capped(
        response,
        crate::registry::MAX_API_JSON_BODY_BYTES,
    )
    .await
    .map_err(NemesisError::Other)?;
    let tree_response: TreeResponse = serde_json::from_slice(&body_bytes)
        .map_err(|e| NemesisError::Other(format!("failed to parse tree response: {}", e)))?;

    // BUG-20261204-017：truncated=true = API 截断响应（尾部条目丢失），继续装
    // = 静默装残缺技能——与缺 SKILL.md 诚实报错同口径，拒绝零落盘。
    if tree_response.truncated == Some(true) {
        return Err(NemesisError::Security(format!(
            "GitHub tree truncated (repository too large), refusing partial install of '{}'",
            repo
        )));
    }

    // Filter blob paths under dir_prefix.
    let blob_paths: Vec<String> = tree_response
        .tree
        .into_iter()
        .filter(|entry| entry.entry_type == "blob" && entry.path.starts_with(&dir_prefix))
        .map(|entry| entry.path)
        .collect();

    if blob_paths.is_empty() {
        return Err(NemesisError::NotFound(format!(
            "no files found under {} in {}",
            dir_prefix, repo
        )));
    }

    // 聚合文件数闸（BUG-20261114-059）：16MB 树 JSON 可编码 ~160K 条目，
    // 每条目几个字节的文件即耗尽 inode/目录项——体量闸管不住条目数。
    if blob_paths.len() > crate::registry::MAX_SKILL_FILE_COUNT {
        return Err(NemesisError::Security(format!(
            "skill file count exceeds limit ({} > {})",
            blob_paths.len(),
            crate::registry::MAX_SKILL_FILE_COUNT
        )));
    }

    // Create target directory.
    std::fs::create_dir_all(target_dir).map_err(NemesisError::Io)?;

    // Download each file.
    let mut total_downloaded: u64 = 0;
    for blob_path in &blob_paths {
        let relative_path = blob_path.strip_prefix(&dir_prefix).unwrap_or(blob_path);
        if relative_path.is_empty() {
            continue;
        }

        let dest_path = Path::new(target_dir).join(relative_path);

        // 词法闸（is_unsafe_rel_path）：canonicalize 检查（下方）在父目录
        // 不存在时静默跳过；blob 路径是远端可控输入，`..`/绝对形态词法兜死。
        if nemesis_utils::zip_util::is_unsafe_rel_path(relative_path) {
            return Err(NemesisError::Security(format!(
                "path traversal detected: {}",
                relative_path
            )));
        }

        // Security: ensure dest_path is within targetDir (path traversal check).
        let canonical_target = Path::new(target_dir)
            .canonicalize()
            .unwrap_or_else(|_| Path::new(target_dir).to_path_buf());
        let parent_dir = dest_path.parent().unwrap_or(Path::new(""));
        if let Ok(canonical_dest_parent) = parent_dir.canonicalize()
            && !canonical_dest_parent.starts_with(&canonical_target)
        {
            return Err(NemesisError::Security(format!(
                "path traversal detected: {}",
                relative_path
            )));
        }

        // Create parent directory.
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent).map_err(NemesisError::Io)?;
        }

        // BUG-20261113-162：raw URL 构造单点——blob_path 来自 GitHub
        // trees API（真实文件路径，可合法含 `#`/`?`/空格），裸插值会被
        // fragment/query 切断指向错误资源。
        let raw_url = crate::url_enc::raw_content_url(raw_base_url, repo, branch, blob_path);

        let data = download_file(client, &raw_url, max_file_size).await?;
        // 聚合预算闸（BUG-20261114-059）：检查发生在**写盘前**——文件
        // 内容已完整在内存（单文件受 max_file_size 帽），超预算零落盘。
        total_downloaded += data.len() as u64;
        if total_downloaded > total_budget {
            return Err(NemesisError::Security(format!(
                "aggregate download size exceeds limit (>{} bytes)",
                total_budget
            )));
        }
        std::fs::write(&dest_path, &data).map_err(NemesisError::Io)?;
    }

    debug!(
        "Downloaded {} files from {}/{} to {}",
        blob_paths.len(),
        repo,
        dir_prefix,
        target_dir
    );

    Ok(())
}

/// Stream-decode a GitHub Trees API response body and return the paths of all
/// blob entries that start with `dir_prefix`.
///
/// Mirrors Go `decodeTreeBlobPaths`. Uses streaming JSON deserialization to
/// handle very large repository trees (65K+ entries) without loading the
/// entire response into memory at once.
///
/// The `body` parameter is the raw bytes of the HTTP response body.
/// Returns a vector of paths matching the directory prefix filter.
pub fn decode_tree_blob_paths(body: &[u8], dir_prefix: &str) -> Result<Vec<String>> {
    // Ensure trailing slash for consistent prefix matching.
    // 空前缀 = 仓库根：不加斜缀（与 download_skill_tree_from_github 同口径）。
    let mut dir_prefix = dir_prefix.to_string();
    if !dir_prefix.is_empty() && !dir_prefix.ends_with('/') {
        dir_prefix.push('/');
    }

    let mut blob_paths = Vec::new();

    // Parse the JSON response using serde_json's streaming parser.
    let cursor = std::io::Cursor::new(body);
    let mut stream = serde_json::Deserializer::from_reader(cursor).into_iter::<serde_json::Value>();

    // The response is {"sha":..., "tree": [...], "truncated":...}
    // We need to find the "tree" array and iterate its entries.
    let root = stream
        .next()
        .ok_or_else(|| NemesisError::Other("empty tree response".to_string()))?
        .map_err(|e| NemesisError::Other(format!("failed to parse tree response: {}", e)))?;

    if let serde_json::Value::Object(map) = root
        && let Some(serde_json::Value::Array(tree)) = map.get("tree")
    {
        for entry in tree {
            if let serde_json::Value::Object(entry_map) = entry {
                let entry_type = entry_map.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let path = entry_map.get("path").and_then(|v| v.as_str()).unwrap_or("");

                if entry_type == "blob" && path.starts_with(&dir_prefix) {
                    blob_paths.push(path.to_string());
                }
            }
        }
    }

    Ok(blob_paths)
}

/// Download a single file from a URL with size limit.
///
/// BUG-20261107-005：旧形态 `bytes()` 全量读入内存**之后**才核对 `max_size`
/// ——核对前恶意/失控源已把任意大 body 灌进内存（GitHub raw blob 上限
/// 100MB = 10x 放大；自搭 raw 兼容源无上限）。换用共享流式累计闸
/// （BUG-20261101-273 哲学的 workspace 单一真相源），超限在读入中途即断。
pub async fn download_file(client: &Client, url: &str, max_size: u64) -> Result<Vec<u8>> {
    let response = client.get(url).send().await.map_err(|e| {
        NemesisError::Other(format!(
            "request failed: {}",
            nemesis_utils::http_redact::reqwest_error_for_log(&e)
        ))
    })?;

    if !response.status().is_success() {
        let status = response.status();
        let body = nemesis_utils::http_cap::read_error_body(response).await;
        return Err(NemesisError::Other(format!(
            "HTTP {}: {}",
            status,
            body.chars().take(512).collect::<String>()
        )));
    }

    nemesis_utils::http_cap::read_body_capped(response, max_size)
        .await
        .map_err(NemesisError::Other)
}

/// GitHub Trees API response.
#[derive(Debug, Deserialize)]
struct TreeResponse {
    #[allow(dead_code)]
    sha: Option<String>,
    tree: Vec<TreeEntry>,
    truncated: Option<bool>,
}

/// A single entry in the tree.
#[derive(Debug, Deserialize)]
struct TreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod github_tree_extra_tests;
