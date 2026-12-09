//! ModelScope (modelscope.cn) skill registry.
//!
//! Uses the public ModelScope dolphin API to search and browse skills.
//! No authentication required.

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use nemesis_types::error::{NemesisError, Result};

use crate::github_tree::download_skill_tree_from_github;
use crate::types::{
    BrowseResult, BrowseSort, InstallResult, SkillContent, SkillMeta, SkillSearchResult,
    validate_skill_identifier,
};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// ModelScope registry.
pub struct ModelScopeRegistry {
    client: Client,
    base_url: String,
    /// Base URL for the per-skill JSON detail API (`/api/v1/skills`).
    /// `GET {content_base_url}/{path}/{name}` returns the full SKILL.md in
    /// `Data.ReadMeContent`. Separate from `base_url` (the dolphin search
    /// endpoint) so tests can mock it independently.
    content_base_url: String,
    /// Short-timeout client for the GitHub fallback (when ModelScope only
    /// mirrored a scraped SKILL.md). Keeps the install from hanging when
    /// GitHub is unreachable (e.g. behind a network that blocks api.github.com).
    github_client: Client,
    /// GitHub API base（trees API；BUG-20261206-099 测试 seam 化——此前是
    /// `download_and_install` 回落臂内的硬编码字面量，测试无法 mock 回落
    /// 链路。`new()` 填生产原值，生产行为不变）。
    github_api_url: String,
    /// GitHub raw content base（回落臂单文件下载；同上 seam 化）。
    github_base_url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct SearchRequest {
    page_size: i64,
    page_number: i64,
    query: String,
    sort: String,
    criterion: Vec<serde_json::Value>,
    #[serde(rename = "WithTopCollection")]
    with_top_collection: bool,
}

/// ModelScope API 对空值返回显式 `null`（BUG-20261130-087 实测：无标签技能
/// `Tags: null`——50 项结果里 10 项命中，Organization 系列字段成批 null），
/// 而 serde 的 `default` 只兜「字段缺失」、不兜「显式 null」——`Vec` 字段
/// 吃到 null 直接反序列化失败（`invalid type: null, expected a sequence`），
/// 整个源搜索报废降级。此 helper 让「显式 null」与「字段缺失」同归
/// `T::default()`；配合 `#[serde(default, deserialize_with = "null_as_default")]`（缺失臂）使用。
fn null_as_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    let opt: Option<T> = serde::Deserialize::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiResponse {
    code: i64,
    data: ApiData,
    message: String,
    #[allow(dead_code)]
    success: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiData {
    #[serde(default, deserialize_with = "null_as_default")]
    skill_list: Vec<ModelScopeSkill>,
    #[serde(default, deserialize_with = "null_as_default")]
    total_count: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ModelScopeSkill {
    #[serde(default, deserialize_with = "null_as_default")]
    name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    display_name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    description: String,
    #[serde(default, deserialize_with = "null_as_default")]
    description_en: String,
    /// Namespace segment used to build the per-skill detail URL
    /// (`{content_base_url}/{path}/{name}`). Maps to the catalog `Path` field.
    #[serde(default, deserialize_with = "null_as_default")]
    path: String,
    /// Catalog `Source` field: `"github"` | `"ModelScope"` | `"clawhub"`.
    /// Used to decide whether the GitHub fallback applies.
    #[serde(default, deserialize_with = "null_as_default")]
    source: String,
    /// Catalog `SourceUrl` — original repo URL; a github `tree` URL for
    /// `Source:github` skills. Used by the GitHub fallback.
    #[serde(default, deserialize_with = "null_as_default")]
    source_url: String,
    #[serde(default, deserialize_with = "null_as_default")]
    source_developer: String,
    #[serde(default, deserialize_with = "null_as_default")]
    download_count: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    visits: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    source_star: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    source_forks: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    tags: Vec<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    license: String,
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    l1: Option<ModelScopeCategory>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ModelScopeCategory {
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    catalog_id: String,
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    chinese_name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    #[allow(dead_code)]
    name: String,
}

/// Per-skill detail API response (`GET /api/v1/skills/{path}/{name}`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SkillDetailResponse {
    code: i64,
    data: SkillDetailData,
    #[serde(default, deserialize_with = "null_as_default")]
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SkillDetailData {
    /// Full SKILL.md text (catalog `ReadMeContent` field).
    #[serde(default, deserialize_with = "null_as_default")]
    read_me_content: String,
}

/// File-tree listing response (`GET.../repo/files[?Root=]`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RepoFilesResponse {
    code: i64,
    data: RepoFilesData,
    #[serde(default, deserialize_with = "null_as_default")]
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RepoFilesData {
    #[serde(default, deserialize_with = "null_as_default")]
    files: Vec<RepoFileEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RepoFileEntry {
    #[serde(default, deserialize_with = "null_as_default")]
    path: String,
    /// `"tree"` (directory) or `"blob"` (file).
    #[serde(default, deserialize_with = "null_as_default", rename = "Type")]
    entry_type: String,
}

/// Single-file content response (`GET.../repo/raw?Revision=&FilePath=`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RepoRawResponse {
    code: i64,
    data: RepoRawData,
    #[serde(default, deserialize_with = "null_as_default")]
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RepoRawData {
    #[serde(default, deserialize_with = "null_as_default")]
    content: String,
}

/// Percent-encode a URL path segment (RFC 3986 unreserved set).
/// BUG-20261113-162：实现收敛到共享单点 [`crate::url_enc`]，
/// 此处保留旧名 delegate（既有调用面/测试面不变）。
fn url_encode_component(s: &str) -> String {
    crate::url_enc::percent_encode_component(s)
}

/// Percent-encode a multi-segment file path, preserving `/` separators.
/// Used for `FilePath` query values and repo sub-paths.
fn url_encode_filepath(p: &str) -> String {
    crate::url_enc::percent_encode_path(p)
}

/// Parse a GitHub `tree` URL into `(owner, repo, branch, path)`.
/// Returns `None` for non-github URLs or URLs that are not a `.../tree/<branch>/<path>`
/// shape (e.g. a bare repo root, or a `/blob/` file URL).
fn parse_github_tree_url(url: &str) -> Option<(&str, &str, &str, &str)> {
    let rest = url.strip_prefix("https://github.com/")?;
    let parts: Vec<&str> = rest.splitn(4, '/').collect();
    if parts.len() < 4 || parts[2] != "tree" {
        return None;
    }
    let (branch, path) = parts[3].split_once('/')?;
    if branch.is_empty() || path.is_empty() {
        return None;
    }
    Some((parts[0], parts[1], branch, path))
}

/// browse 页码归一（BUG-20261207-038 单点）：空/非法/≤0 → 1；i64 溢出形态
/// 的 cursor（> i64::MAX）parse 失败同样落 1。负页码不钳会让
/// `page*page_size` 为负 → has_more 恒真，从负页逐页向上走。
fn normalize_browse_page(cursor: &str) -> i64 {
    if cursor.is_empty() {
        1
    } else {
        cursor.parse::<i64>().unwrap_or(1).max(1)
    }
}

/// browse 页大小归一（BUG-20261207-038 单点）：limit=0 → 20 缺省（0 会让
/// `page*0 < total_count` 恒真 = 零条目无限翻页；与 github/clawhub browse
/// 同族缺省对齐），>100 收敛到 100。
fn normalize_browse_page_size(limit: usize) -> i64 {
    (if limit == 0 { 20 } else { limit.min(100) }) as i64
}

impl Default for ModelScopeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelScopeRegistry {
    pub fn new() -> Self {
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("failed to create HTTP client");
        let github_client = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("failed to create GitHub HTTP client");
        Self {
            client,
            base_url: "https://www.modelscope.cn/api/v1/dolphin/skills".to_string(),
            content_base_url: "https://www.modelscope.cn/api/v1/skills".to_string(),
            github_client,
            github_api_url: "https://api.github.com".to_string(),
            github_base_url: "https://raw.githubusercontent.com".to_string(),
        }
    }

    pub fn name(&self) -> &str {
        "modelscope"
    }

    async fn api_search(
        &self,
        query: &str,
        page: i64,
        page_size: i64,
        sort: &str,
    ) -> Result<ApiResponse> {
        let body = SearchRequest {
            page_size,
            page_number: page,
            query: query.to_string(),
            sort: sort.to_string(),
            criterion: vec![],
            with_top_collection: false,
        };
        let resp = self
            .client
            .put(&self.base_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                NemesisError::Other(format!(
                    "ModelScope request failed: {}",
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                ))
            })?;
        if !resp.status().is_success() {
            return Err(NemesisError::Other(format!(
                "ModelScope HTTP {}",
                resp.status()
            )));
        }
        // BUG-20261114-046：成功响应体 16MB 帽（错误臂已帽的不对称面收口）。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(
            resp,
            crate::registry::MAX_API_JSON_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let api: ApiResponse = serde_json::from_slice(&body_bytes)
            .map_err(|e| NemesisError::Other(format!("ModelScope parse error: {}", e)))?;
        if api.code != 200 {
            return Err(NemesisError::Other(format!(
                "ModelScope API error: {}",
                api.message
            )));
        }
        Ok(api)
    }

    fn convert_skill(s: &ModelScopeSkill) -> SkillSearchResult {
        let summary = if s.description.is_empty() {
            s.description_en.clone()
        } else {
            s.description.clone()
        };
        SkillSearchResult {
            score: 0.5,
            slug: s.name.clone(),
            display_name: s.display_name.clone(),
            summary,
            version: "latest".to_string(),
            registry_name: "modelscope".to_string(),
            source_repo: s.source_developer.clone(),
            download_path: String::new(),
            downloads: s.download_count,
            truncated: false,
        }
    }

    /// Fetch the full SKILL.md for a skill via the per-skill JSON detail API.
    ///
    /// `GET {content_base_url}/{path}/{name}` returns
    /// `{"Code":200,"Data":{...,"ReadMeContent":"<full SKILL.md>"}}`. This
    /// endpoint is authoritative for every catalog entry regardless of `Source`
    /// (github / ModelScope / clawhub) — ModelScope mirrors the SKILL.md — so it
    /// supersedes the old `source_url_to_raw` (which only handled github `/tree/`
    /// URLs and failed for ~75% of skills, including all ModelScope-native ones).
    async fn fetch_skill_content(&self, path: &str, name: &str) -> Result<String> {
        debug!("ModelScope fetch skill content: {}/{}", path, name);
        let url = format!(
            "{}/{}/{}",
            self.content_base_url.trim_end_matches('/'),
            url_encode_component(path),
            url_encode_component(name),
        );
        let resp = self.client.get(&url).send().await.map_err(|e| {
            NemesisError::Other(format!(
                "ModelScope detail request failed: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;
        if !resp.status().is_success() {
            return Err(NemesisError::Other(format!(
                "ModelScope detail HTTP {} for '{}/{}'",
                resp.status(),
                path,
                name
            )));
        }
        // BUG-20261114-046：信封响应体 1MB 帽（read_me_content 即
        // SKILL.md，与 clawhub/github 同内容同帽）。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(
            resp,
            crate::registry::MAX_SKILL_CONTENT_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let body: SkillDetailResponse = serde_json::from_slice(&body_bytes)
            .map_err(|e| NemesisError::Other(format!("ModelScope detail parse error: {}", e)))?;
        if body.code != 200 {
            return Err(NemesisError::Other(format!(
                "ModelScope detail API error for '{}/{}': {}",
                path, name, body.message
            )));
        }
        let content = body
            .data
            .read_me_content
            .trim_start_matches('\u{feff}')
            .to_string();
        if content.is_empty() {
            return Err(NemesisError::Other(format!(
                "ModelScope returned empty ReadMeContent for '{}/{}'",
                path, name
            )));
        }
        Ok(content)
    }

    /// Build the per-skill API URL (`{content_base_url}/{path}/{name}`).
    fn skill_api_url(&self, path: &str, name: &str) -> String {
        format!(
            "{}/{}/{}",
            self.content_base_url.trim_end_matches('/'),
            url_encode_component(path),
            url_encode_component(name),
        )
    }

    /// List one level of the skill repo file tree at `root` (`""` = repo root).
    async fn list_repo_files(
        &self,
        path: &str,
        name: &str,
        root: &str,
    ) -> Result<Vec<RepoFileEntry>> {
        // Always send `?Root=` (empty for repo root); the API treats an empty
        // Root the same as no Root, and always sending it makes the root and
        // subdirectory list requests distinguishable by query param.
        let url = format!(
            "{}/repo/files?Root={}",
            self.skill_api_url(path, name),
            url_encode_filepath(root),
        );
        let resp = self.client.get(&url).send().await.map_err(|e| {
            NemesisError::Other(format!(
                "ModelScope file-list request failed: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;
        if !resp.status().is_success() {
            return Err(NemesisError::Other(format!(
                "ModelScope file-list HTTP {} for '{}/{}'",
                resp.status(),
                path,
                name
            )));
        }
        // BUG-20261114-046：成功响应体 16MB 帽。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(
            resp,
            crate::registry::MAX_API_JSON_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let body: RepoFilesResponse = serde_json::from_slice(&body_bytes)
            .map_err(|e| NemesisError::Other(format!("ModelScope file-list parse error: {}", e)))?;
        if body.code != 200 {
            return Err(NemesisError::Other(format!(
                "ModelScope file-list API error for '{}/{}': {}",
                path, name, body.message
            )));
        }
        Ok(body.data.files)
    }

    /// Fetch a single file's content via `/repo/raw?Revision=master&FilePath=`.
    async fn fetch_repo_raw(&self, path: &str, name: &str, file_path: &str) -> Result<String> {
        let url = format!(
            "{}/repo/raw?Revision=master&FilePath={}",
            self.skill_api_url(path, name),
            url_encode_filepath(file_path),
        );
        let resp = self.client.get(&url).send().await.map_err(|e| {
            NemesisError::Other(format!(
                "ModelScope file request failed: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;
        if !resp.status().is_success() {
            return Err(NemesisError::Other(format!(
                "ModelScope file HTTP {} for '{}/{}'",
                resp.status(),
                path,
                file_path
            )));
        }
        // BUG-20261114-046：单文件信封响应体 16MB 帽（companion 文件
        // 信封内嵌 content 字符串，16MB 与 github_tree 单文件帽同量级）。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(
            resp,
            crate::registry::MAX_API_JSON_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let body: RepoRawResponse = serde_json::from_slice(&body_bytes)
            .map_err(|e| NemesisError::Other(format!("ModelScope file parse error: {}", e)))?;
        if body.code != 200 {
            return Err(NemesisError::Other(format!(
                "ModelScope file API error for '{}/{}': {}",
                path, file_path, body.message
            )));
        }
        Ok(body.data.content)
    }

    /// Recursively fetch every file of a skill — SKILL.md plus its companion
    /// files (`references/`, `scripts/`,...). ModelScope mirrors the entire
    /// skill directory, so this works for all `Source` types.
    ///
    /// The tree API does not flatten, so directories (`Type:"tree"`) are walked
    /// level by level via `Root`, and each blob is downloaded via `/repo/raw`.
    /// Returns `(relative_path, content)` pairs.
    async fn fetch_full_skill(&self, path: &str, name: &str) -> Result<Vec<(String, String)>> {
        let mut files = Vec::new();
        // 聚合双闸（BUG-20261114-059）：镜像清单是服务器可控输入，每文件
        // 仅受 16MB 信封帽约束时 N 文件无界——文件数闸帽住小文件海啸
        // （inode/目录项耗尽），聚合体量闸帽住总字节（内存与后续落盘双面）。
        let mut total_bytes: u64 = 0;
        // 目录条目闸（BUG-20261125-040，059 同族横向补点）：tree 分支此前
        // 零闸——被攻陷镜像/恶意发布的技能可编造海量空目录（零 blob，两道
        // 既有闸均不触发），本函数逐目录一层一次网络往返，请求面无界 =
        // 安装永不终止（对比：clawhub zip 的条目数闸按**全部**条目计数，
        // github_tree 是单次 recursive 请求无逐目录放大面，唯本走层循环漏网）。
        // 目录计入同一 MAX_SKILL_FILE_COUNT 预算，把清单请求数与 roots
        // 内存双双封顶。
        let mut dirs_seen: usize = 0;
        let mut roots: Vec<String> = vec![String::new()];
        while let Some(root) = roots.pop() {
            let entries = self.list_repo_files(path, name, &root).await?;
            for e in entries {
                if e.entry_type == "tree" {
                    dirs_seen += 1;
                    if dirs_seen > crate::registry::MAX_SKILL_FILE_COUNT {
                        return Err(NemesisError::Security(format!(
                            "skill directory count exceeds limit ({} > {})",
                            dirs_seen,
                            crate::registry::MAX_SKILL_FILE_COUNT
                        )));
                    }
                    roots.push(e.path);
                } else {
                    if files.len() >= crate::registry::MAX_SKILL_FILE_COUNT {
                        return Err(NemesisError::Security(format!(
                            "skill file count exceeds limit ({} > {})",
                            files.len() + 1,
                            crate::registry::MAX_SKILL_FILE_COUNT
                        )));
                    }
                    let content = self.fetch_repo_raw(path, name, &e.path).await?;
                    total_bytes += content.len() as u64;
                    if total_bytes > crate::registry::MAX_SKILL_TOTAL_BYTES {
                        return Err(NemesisError::Security(format!(
                            "aggregate skill size exceeds limit (>{} bytes)",
                            crate::registry::MAX_SKILL_TOTAL_BYTES
                        )));
                    }
                    files.push((e.path, content));
                }
            }
        }
        if files.is_empty() {
            return Err(NemesisError::Other(format!(
                "ModelScope skill '{}/{}' has no files",
                path, name
            )));
        }
        Ok(files)
    }

    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<SkillSearchResult>> {
        let page_size = limit.min(50) as i64;
        let api = self.api_search(query, 1, page_size, "Default").await?;
        Ok(api
            .data
            .skill_list
            .iter()
            .map(Self::convert_skill)
            .collect())
    }

    pub async fn get_skill_meta(&self, slug: &str) -> Result<SkillMeta> {
        validate_skill_identifier(slug).map_err(NemesisError::Validation)?;
        let api = self.api_search(slug, 1, 1, "Default").await?;
        let skill = api.data.skill_list.into_iter().next().ok_or_else(|| {
            NemesisError::NotFound(format!("skill '{}' not found on ModelScope", slug))
        })?;
        let summary = if skill.description.is_empty() {
            skill.description_en.clone()
        } else {
            skill.description.clone()
        };
        Ok(SkillMeta {
            slug: skill.name.clone(),
            display_name: skill.display_name.clone(),
            summary,
            latest_version: "latest".to_string(),
            is_malware_blocked: false,
            is_suspicious: false,
            registry_name: "modelscope".to_string(),
            author: skill.source_developer.clone(),
            downloads: skill.download_count,
            published_at: None,
        })
    }

    pub async fn download_and_install(
        &self,
        slug: &str,
        _version: &str,
        target_dir: &str,
    ) -> Result<InstallResult> {
        validate_skill_identifier(slug).map_err(NemesisError::Validation)?;
        let meta = self.get_skill_meta(slug).await?;
        let api = self.api_search(slug, 1, 1, "Default").await?;
        let skill = api
            .data
            .skill_list
            .into_iter()
            .next()
            .ok_or_else(|| NemesisError::NotFound(format!("skill '{}' not found", slug)))?;

        // Catalog search is free-text; guard against installing a near-match
        // skill (e.g. the duplicated slug "chinese-novelist") by requiring the
        // returned skill name to equal the requested slug.
        if skill.name != slug {
            return Err(NemesisError::NotFound(format!(
                "skill '{}' not found on ModelScope (search returned '{}')",
                slug, skill.name
            )));
        }

        // Fetch the FULL skill tree (SKILL.md + references/scripts/...) via the
        // per-skill repo API. ModelScope mirrors every file of the indexed skill,
        // so this works for all Source types (github / ModelScope / clawhub).
        let files = self.fetch_full_skill(&skill.path, &skill.name).await?;

        // ModelScope mirrors some GitHub-sourced skills as only a scraped
        // SKILL.md (the catalog `metadata.json` betrays this: a per-file `path`
        // plus a `downloaded_at` timestamp). When the mirror has no
        // subdirectories and the skill originates on GitHub, fetch the
        // authoritative full tree from the GitHub source so companion files
        // (references/, scripts/) are not silently dropped. Falls back to the
        // (partial) ModelScope mirror if GitHub is unreachable.
        let has_subdirs = files.iter().any(|(p, _)| p.contains('/'));
        if !has_subdirs
            && skill.source == "github"
            && let Some((owner, repo, branch, gh_path)) = parse_github_tree_url(&skill.source_url)
        {
            let repo_str = format!("{}/{}", owner, repo);
            match download_skill_tree_from_github(
                &self.github_client,
                &self.github_api_url,
                &self.github_base_url,
                &repo_str,
                branch,
                gh_path,
                target_dir,
                0,
                0,
            )
            .await
            {
                Ok(()) => {
                    debug!(
                        "installed skill '{}' full tree from GitHub (modelscope mirror was partial)",
                        slug
                    );
                    return Ok(InstallResult {
                        version: "latest".to_string(),
                        is_malware_blocked: false,
                        is_suspicious: false,
                        summary: meta.summary,
                    });
                }
                Err(e) => {
                    // BUG-20261206-099：GitHub 回落失败前可能已把部分文件写
                    // 进 target_dir（树遍历是逐条目写循环，单文件 raw 传输
                    // 失败经 `?` 中段中止——前面条目已落盘）。不清理就落穿
                    // 会让镜像文件与 GitHub 残留混装（旧镜像 SKILL.md 覆盖
                    // 新 GitHub SKILL.md、GitHub companion 共存 = 版本错交
                    // 杂装；与 clawhub 回落臂同族「回落臂复用被部分写入的
                    // staging」）。落穿前韧性清场（spawn_blocking——
                    // remove_dir_all_resilient 退避最坏 ~4.4s，BUG-172 家族
                    // 纪律）；清理失败诚实上抛（staging 归 installer 拒绝
                    // 臂统一回收，绝不带着混合内容继续装）。
                    let t = target_dir.to_string();
                    let cleaned = tokio::task::spawn_blocking(move || {
                        nemesis_utils::fsutil::remove_dir_all_resilient(std::path::Path::new(&t))
                    })
                    .await
                    .unwrap_or(false);
                    if !cleaned {
                        return Err(NemesisError::Other(format!(
                            "skill '{}': GitHub fallback failed ({}) and staging cleanup failed — install aborted to avoid mixed-source staging",
                            slug, e
                        )));
                    }
                    warn!(
                        "GitHub fallback for skill '{}' failed ({}); ModelScope mirror has only {} file(s)",
                        slug,
                        e,
                        files.len()
                    );
                }
            }
        }

        let target_path = std::path::Path::new(target_dir);
        std::fs::create_dir_all(target_path)
            .map_err(|e| NemesisError::Other(format!("create dir failed: {}", e)))?;
        let canonical_target = target_path
            .canonicalize()
            .unwrap_or_else(|_| target_path.to_path_buf());

        for (rel, content) in &files {
            // Path-traversal guard: server-provided paths must stay under target.
            // 词法闸单一真相源（is_unsafe_rel_path）：取代旧子串检查——旧式
            // contains("..") 漏盘符前缀（"C:/x" join 即换底），canonicalize
            // 型检查（下方）在父目录不存在时又静默跳过。
            if rel.is_empty() || nemesis_utils::zip_util::is_unsafe_rel_path(rel) {
                return Err(NemesisError::Security(format!(
                    "path traversal detected: {}",
                    rel
                )));
            }
            let dest = target_path.join(rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| NemesisError::Other(format!("create dir failed: {}", e)))?;
                if let Ok(canonical_parent) = parent.canonicalize()
                    && !canonical_parent.starts_with(&canonical_target)
                {
                    return Err(NemesisError::Security(format!(
                        "path traversal detected: {}",
                        rel
                    )));
                }
            }
            // 原子落盘（BUG-20261123-007，家族唯一真相源）。
            nemesis_utils::file::write_file_atomic(
                &dest.to_string_lossy(),
                content.as_bytes(),
                0o644,
            )
            .map_err(|e| NemesisError::Other(format!("write failed: {}", e)))?;
        }

        Ok(InstallResult {
            version: "latest".to_string(),
            is_malware_blocked: false,
            is_suspicious: false,
            summary: meta.summary,
        })
    }

    pub async fn get_skill_content(&self, slug: &str) -> Result<SkillContent> {
        validate_skill_identifier(slug).map_err(NemesisError::Validation)?;
        let api = self.api_search(slug, 1, 1, "Default").await?;
        let skill = api
            .data
            .skill_list
            .into_iter()
            .next()
            .ok_or_else(|| NemesisError::NotFound(format!("skill '{}' not found", slug)))?;

        if skill.name != slug {
            return Err(NemesisError::NotFound(format!(
                "skill '{}' not found on ModelScope (search returned '{}')",
                slug, skill.name
            )));
        }

        let content = self.fetch_skill_content(&skill.path, &skill.name).await?;

        Ok(SkillContent {
            slug: slug.to_string(),
            filename: "SKILL.md".to_string(),
            content,
        })
    }

    pub async fn browse(
        &self,
        sort: &BrowseSort,
        limit: usize,
        cursor: &str,
    ) -> Result<BrowseResult> {
        // BUG-20261207-038：cursor 是 WSAPI skills.browse 透传的外部输入
        // （handlers/skills.rs 不做形态校验），页码/页大小/算术在此单点收敛：
        // ①cursor 直达 i64::MAX → `page*page_size`/`page+1` i64 溢出（debug
        // panic；release 包装成负值 → has_more 恒真 → 垃圾 cursor 链）；
        // ②负数 cursor → page 负 → mul 负 → has_more 恒真从负页向上走；
        // ③limit=0 → 页大小 0 → `page*0 < total_count` 恒真 → 零条目无限
        // 翻页——github/clawhub browse 同面都有 `limit==0 → 20` 缺省，本处漏。
        let page = normalize_browse_page(cursor);
        let page_size = normalize_browse_page_size(limit);
        let sort_str = match sort {
            BrowseSort::Downloads => "DownloadCount",
            BrowseSort::Updated => "GmtModify",
            _ => "Default",
        };
        let api = self.api_search("", page, page_size, sort_str).await?;
        let items: Vec<SkillSearchResult> = api
            .data
            .skill_list
            .iter()
            .map(Self::convert_skill)
            .collect();
        let has_more = page.saturating_mul(page_size) < api.data.total_count;
        Ok(BrowseResult {
            items,
            next_cursor: if has_more {
                Some(page.saturating_add(1).to_string())
            } else {
                None
            },
        })
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod modelscope_extra_tests;
