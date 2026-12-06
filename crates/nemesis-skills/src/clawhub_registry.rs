//! ClawHub registry client - Convex API client for the ClawHub skill registry.
//!
//! Supports:
//! - Search via ClawHub search API (vector search)
//! - List via Convex `skills:list` query
//! - Metadata via Convex `skills:getBySlug` query
//! - Download via ZIP from Convex site URL
//! - Fallback to GitHub Trees API for individual file downloads

use std::time::Duration;

use reqwest::Client;
use serde::Deserialize;
use tracing::{debug, warn};

use nemesis_types::error::{NemesisError, Result};

use crate::github_tree::download_skill_tree_from_github;
use crate::types::{
    BrowseResult, BrowseSort, InstallResult, SkillMeta, SkillSearchResult,
    validate_skill_identifier,
};

const DEFAULT_CLAWHUB_URL: &str = "https://clawhub.ai";
const DEFAULT_CONVEX_URL: &str = "https://wry-manatee-359.convex.cloud";

/// ClawHub registry client.
pub struct ClawHubRegistry {
    base_url: String,
    convex_url: String,
    convex_site_url: String,
    client: Client,
}

impl ClawHubRegistry {
    /// Create a new ClawHub registry with default URLs.
    pub fn new() -> Self {
        Self::with_urls(DEFAULT_CLAWHUB_URL, DEFAULT_CONVEX_URL, "")
    }

    /// Create a new ClawHub registry with custom URLs.
    ///
    /// 空 URL 回填默认值是本函数的职责（唯一 chokepoint）：配置层
    /// （serde 缺省空串）与 `registry.rs` 直构造两条路径都从这里过，
    /// 避免 `new_from_config` 回填、直构造不回填的分叉——后者曾让
    /// 空 base_url 直达 reqwest 报 "builder error"（2026-09-23 BUG 清账类 D）。
    pub fn with_urls(base_url: &str, convex_url: &str, convex_site_url: &str) -> Self {
        Self {
            base_url: if base_url.is_empty() {
                DEFAULT_CLAWHUB_URL.to_string()
            } else {
                // BUG-20261113-162：尾斜杠归一——join 形态 `{base}/api/v1/...`
                // 对尾斜杠敏感（`//api/...` 路径错配）。同族先例 =
                // BUG-20261109-012（telegram/bluesky/mastodon 构造期归一）。
                base_url.trim_end_matches('/').to_string()
            },
            convex_url: if convex_url.is_empty() {
                DEFAULT_CONVEX_URL.to_string()
            } else {
                // 同上：`{convex}/api/query` 路径 join。
                convex_url.trim_end_matches('/').to_string()
            },
            // BUG-20261114-043：第三字段同族补齐——162 轮归一漏了
            // convex_site_url；`{site}/api/v1/download`（download_skill_zip
            // 经 site_url()）join 对尾斜杠敏感。
            convex_site_url: convex_site_url.trim_end_matches('/').to_string(),
            client: Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("failed to build HTTP client"),
        }
    }

    /// Create a new ClawHub registry from a ClawHubConfig.
    ///
    /// Mirrors Go's `NewClawHubRegistry(cfg)` constructor. URL 回填委托
    /// `with_urls`（唯一 chokepoint），这里只保留 config 的超时覆盖。
    pub fn new_from_config(config: &crate::types::ClawHubConfig) -> Self {
        let mut registry = Self::with_urls(
            &config.base_url,
            &config.convex_url,
            &config.convex_site_url,
        );

        if config.timeout_secs > 0 {
            registry.client = Client::builder()
                .timeout(Duration::from_secs(config.timeout_secs))
                .build()
                .expect("failed to build HTTP client");
        }

        registry
    }

    /// Get the registry name.
    pub fn name(&self) -> &str {
        "clawhub"
    }

    /// Get the Convex site URL for ZIP downloads.
    fn site_url(&self) -> String {
        if !self.convex_site_url.is_empty() {
            return self.convex_site_url.clone();
        }
        self.convex_url.replace(".convex.cloud", ".convex.site")
    }

    /// Search for skills.
    ///
    /// Non-empty query uses the ClawHub search API (vector search).
    /// Empty query falls back to Convex `skills:list`.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<SkillSearchResult>> {
        if query.is_empty() {
            self.search_list(limit).await
        } else {
            self.search_query(query, limit).await
        }
    }

    /// Get metadata for a specific skill by slug.
    pub async fn get_skill_meta(&self, slug: &str) -> Result<SkillMeta> {
        validate_skill_identifier(slug)
            .map_err(|e| NemesisError::Validation(format!("invalid skill slug: {}", e)))?;

        let value = self
            .call_convex("skills:getBySlug", &[("slug", slug as &str)])
            .await?;

        let detail = parse_skill_detail(value, slug)?;

        if detail.skill.slug.is_empty() && detail.resolved_slug.is_empty() {
            return Err(NemesisError::NotFound(format!(
                "skill '{}' not found",
                slug
            )));
        }

        let meta_slug = if detail.skill.slug.is_empty() {
            detail.resolved_slug
        } else {
            detail.skill.slug
        };

        let version = if detail.latest_version.version.is_empty() {
            "latest".to_string()
        } else {
            detail.latest_version.version
        };

        Ok(SkillMeta {
            slug: meta_slug,
            display_name: detail.skill.display_name,
            summary: detail.skill.summary,
            latest_version: version,
            is_malware_blocked: false,
            is_suspicious: false,
            registry_name: "clawhub".to_string(),
            author: detail.owner.handle,
            downloads: detail.skill.stats.downloads as i64,
            // clawhub convex 元数据无发布时间字段（P16 诚实边界：unknown）。
            published_at: None,
        })
    }

    /// Download and install a skill.
    ///
    /// Strategy:
    /// 1. Try ZIP download from Convex site URL (primary).
    /// 2. Fallback to GitHub Trees API for individual file downloads.
    pub async fn download_and_install(
        &self,
        slug: &str,
        _version: &str,
        target_dir: &str,
    ) -> Result<InstallResult> {
        validate_skill_identifier(slug)
            .map_err(|e| NemesisError::Validation(format!("invalid skill slug: {}", e)))?;

        // Get full skill detail including owner handle.
        let value = self
            .call_convex("skills:getBySlug", &[("slug", slug)])
            .await?;

        let detail = parse_skill_detail(value, slug)?;

        if detail.owner.handle.is_empty() {
            return Err(NemesisError::NotFound(format!(
                "owner handle not found for skill '{}'",
                slug
            )));
        }

        let owner = detail.owner.handle;
        let install_version = if detail.latest_version.version.is_empty() {
            "latest".to_string()
        } else {
            detail.latest_version.version
        };

        // Strategy 1: ZIP download（传输）→ 解压（内容闸）。
        // BUG-20261206-098：回落仅限**传输阶段**失败（请求/状态/响应体帽
        // ——全部发生在任何写盘之前）。解压阶段的错误（路径穿越 / 解压
        // 炸弹 Security、畸形包 Io）必须原样上抛：解压是逐条目写循环，
        // Security 拒绝时 ZIP 前段条目可能已落盘；旧形态
        // `if let Ok(())` 把这类内容性拒绝也吞掉静默换源 GitHub——攻击包
        // 只需一条穿越条目触发拒绝，其余过闸文件与 GitHub 文件混进同一
        // staging（回落成功时本函数返回 Ok，installer 的错误臂 staging
        // 清理永远看不到 Err，包级硬闸被回落语义整体中和）。
        if let Ok(body) = self.download_zip_body(slug).await {
            // BUG-20261207-001：解压含韧性删除（睡眠退避），守卫 offload
            // 不堵 async 调用方 worker。
            nemesis_utils::blocking::run_off_worker(|| extract_zip_to_dir(&body, target_dir))?;
            debug!(
                "ClawHub skill installed via ZIP: slug={}, owner={}",
                slug, owner
            );
            return Ok(InstallResult {
                version: install_version,
                is_malware_blocked: false,
                is_suspicious: false,
                summary: detail.skill.summary,
            });
        }

        debug!(
            "ZIP download failed (transport), falling back to GitHub Trees API for {}",
            slug
        );

        // Strategy 2: Fallback to GitHub Trees API.
        let dir_prefix = format!("skills/{}/{}", owner, slug);
        download_skill_tree_from_github(
            &self.client,
            "https://api.github.com",
            "https://raw.githubusercontent.com",
            "openclaw/skills",
            "main",
            &dir_prefix,
            target_dir,
            0,
            0,
        )
        .await?;

        debug!(
            "ClawHub skill installed via GitHub Trees API: slug={}, owner={}",
            slug, owner
        );

        Ok(InstallResult {
            version: install_version,
            is_malware_blocked: false,
            is_suspicious: false,
            summary: detail.skill.summary,
        })
    }

    /// Fetch the SKILL.md content for a skill without installing it.
    ///
    /// Strategy:
    /// 1. Try ClawHub file API (primary).
    /// 2. Fallback to Convex + GitHub raw.
    pub async fn get_skill_content(&self, slug: &str) -> Result<crate::types::SkillContent> {
        validate_skill_identifier(slug)
            .map_err(|e| NemesisError::Validation(format!("invalid skill slug: {}", e)))?;

        // Strategy 1: ClawHub file API.
        let file_url = format!(
            "{}/api/v1/skills/{}/file?path=SKILL.md",
            self.base_url,
            urlencoding::encode(slug)
        );
        if let Ok(resp) = self.client.get(&file_url).send().await
            && resp.status().is_success()
        {
            // BUG-20261114-046：成功状态下的响应体也须有帽（1MB，与
            // github DEFAULT_MAX_SIZE 对齐）——`text()` 无界摄取在快管道
            // 超时窗口内可被恶意/被攻陷源灌入 GB 级内存。超帽/读失败 =
            // 源异常，按既定策略链契约落穿 Strategy 2（GitHub raw 同受
            // 本帽约束，无绕行面），warn 留痕。
            match nemesis_utils::http_cap::read_body_capped(
                resp,
                crate::registry::MAX_SKILL_CONTENT_BODY_BYTES,
            )
            .await
            {
                Ok(bytes) => {
                    return Ok(crate::types::SkillContent {
                        slug: slug.to_string(),
                        filename: "SKILL.md".to_string(),
                        content: String::from_utf8_lossy(&bytes).into_owned(),
                    });
                }
                Err(e) => {
                    warn!("ClawHub file API read skipped for '{}': {}", slug, e);
                }
            }
        }

        debug!(
            "ClawHub file API failed, falling back to GitHub raw for {}",
            slug
        );

        // Strategy 2: Convex + GitHub raw fallback.
        let value = self
            .call_convex("skills:getBySlug", &[("slug", slug)])
            .await?;
        let detail = parse_skill_detail(value, slug)?;

        if detail.owner.handle.is_empty() {
            return Err(NemesisError::NotFound(format!(
                "owner handle not found for skill '{}'",
                slug
            )));
        }

        let url = raw_skill_md_url(&detail.owner.handle, slug);

        let resp = self.client.get(&url).send().await.map_err(|e| {
            NemesisError::Other(format!(
                "request failed: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;

        if !resp.status().is_success() {
            return Err(NemesisError::Other(format!("HTTP {}", resp.status())));
        }

        // BUG-20261114-046：GitHub raw 臂同受 1MB 帽——超帽诚实报错
        // （此处无下一级回落，截断的 SKILL.md 是毒载荷，不得静默降级）。
        let body = nemesis_utils::http_cap::read_body_capped(
            resp,
            crate::registry::MAX_SKILL_CONTENT_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let content = String::from_utf8_lossy(&body).into_owned();

        Ok(crate::types::SkillContent {
            slug: slug.to_string(),
            filename: "SKILL.md".to_string(),
            content,
        })
    }

    /// Browse skills with sort and cursor-based pagination.
    ///
    /// Uses ClawHub REST API `/api/v1/skills` which supports sorting and cursors.
    pub async fn browse(
        &self,
        sort: &BrowseSort,
        limit: usize,
        cursor: &str,
    ) -> Result<BrowseResult> {
        let limit = if limit == 0 { 20 } else { limit.min(100) };
        let mut url = format!(
            "{}/api/v1/skills?sort={}&limit={}",
            self.base_url,
            sort.as_str(),
            limit,
        );
        if !cursor.is_empty() {
            url.push_str(&format!("&cursor={}", urlencoding::encode(cursor)));
        }

        let resp = self.client.get(&url).send().await.map_err(|e| {
            NemesisError::Other(format!(
                "browse request failed: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Other(format!(
                "browse failed with status {}: {}",
                status,
                body.chars().take(512).collect::<String>()
            )));
        }

        // BUG-20261114-046：成功响应体 16MB 帽（错误臂已帽的不对称面收口）。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(
            resp,
            crate::registry::MAX_API_JSON_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let browse_resp: ClawhubBrowseResponse = serde_json::from_slice(&body_bytes)
            .map_err(|e| NemesisError::Other(format!("failed to parse browse response: {}", e)))?;

        let items: Vec<SkillSearchResult> = browse_resp
            .items
            .into_iter()
            .map(|item| SkillSearchResult {
                score: 1.0,
                slug: item.slug,
                display_name: item.display_name,
                summary: item.summary,
                version: "latest".to_string(),
                registry_name: "clawhub".to_string(),
                source_repo: String::new(),
                download_path: String::new(),
                downloads: item.stats.downloads as i64,
                truncated: false,
            })
            .collect();

        Ok(BrowseResult {
            items,
            next_cursor: browse_resp.next_cursor,
        })
    }

    // --- Internal ---

    /// Call a Convex query function.
    async fn call_convex(
        &self,
        function_name: &str,
        args: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        let mut args_map = serde_json::Map::new();
        for (key, value) in args {
            args_map.insert(
                key.to_string(),
                serde_json::Value::String(value.to_string()),
            );
        }

        let req_body = serde_json::json!({
            "path": function_name,
            "args": serde_json::Value::Object(args_map),
            "format": "json"
        });

        let req_url = format!("{}/api/query", self.convex_url);
        let response = self
            .client
            .post(&req_url)
            .json(&req_body)
            .send()
            .await
            .map_err(|e| {
                NemesisError::Other(format!(
                    "convex request failed: {}",
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                ))
            })?;

        // BUG-20261114-046：convex 信封响应体 16MB 帽（call_convex 是
        // search/get_skill_content/install 元数据的共用摄取点）。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(
            response,
            crate::registry::MAX_API_JSON_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let body: ConvexResponse = serde_json::from_slice(&body_bytes)
            .map_err(|e| NemesisError::Other(format!("failed to decode convex response: {}", e)))?;

        if body.status == "error" {
            return Err(NemesisError::Other(format!(
                "convex error: {}",
                body.error_message.unwrap_or_default()
            )));
        }

        Ok(body.value)
    }

    /// Search using ClawHub search API (vector search).
    async fn search_query(&self, query: &str, limit: usize) -> Result<Vec<SkillSearchResult>> {
        let limit = if limit == 0 { 20 } else { limit };
        let url = format!(
            "{}/api/search?q={}&limit={}",
            self.base_url,
            urlencoding::encode(query),
            limit
        );

        let response = self.client.get(&url).send().await.map_err(|e| {
            NemesisError::Other(format!(
                "search request failed: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;

        if !response.status().is_success() {
            let status = response.status();
            let body = nemesis_utils::http_cap::read_error_body(response).await;
            return Err(NemesisError::Other(format!(
                "search failed with status {}: {}",
                status,
                body.chars().take(1024).collect::<String>()
            )));
        }

        // BUG-20261114-046：成功响应体 16MB 帽。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(
            response,
            crate::registry::MAX_API_JSON_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let search_resp: ClawhubSearchResponse = serde_json::from_slice(&body_bytes)
            .map_err(|e| NemesisError::Other(format!("failed to parse search response: {}", e)))?;

        let mut results: Vec<SkillSearchResult> = search_resp
            .results
            .into_iter()
            .map(|item| {
                // Normalize score to 0-1 range.
                let score = if item.score > 1.0 {
                    item.score / 5.0
                } else {
                    item.score
                };

                SkillSearchResult {
                    score,
                    slug: item.slug,
                    display_name: item.display_name,
                    summary: item.summary,
                    version: "latest".to_string(),
                    registry_name: "clawhub".to_string(),
                    source_repo: String::new(),
                    download_path: String::new(),
                    downloads: 0,
                    truncated: false,
                }
            })
            .collect();

        // Mark truncation if we got exactly `limit` results.
        if results.len() == limit && !results.is_empty() {
            results.last_mut().unwrap().truncated = true;
        }

        Ok(results)
    }

    /// List recent skills via Convex skills:list.
    async fn search_list(&self, limit: usize) -> Result<Vec<SkillSearchResult>> {
        let limit = if limit == 0 { 20 } else { limit };

        let value = self
            .call_convex("skills:list", &[("limit", &limit.to_string())])
            .await?;

        let items: Vec<ConvexSkillListItem> =
            serde_json::from_value(value).map_err(NemesisError::Serialization)?;

        let results: Vec<SkillSearchResult> = items
            .into_iter()
            .map(|item| SkillSearchResult {
                score: 1.0,
                slug: item.slug,
                display_name: item.display_name,
                summary: item.summary,
                version: "latest".to_string(),
                registry_name: "clawhub".to_string(),
                source_repo: String::new(),
                download_path: String::new(),
                downloads: item.stats.downloads as i64,
                truncated: false,
            })
            .collect();

        Ok(results)
    }

    /// Download a skill ZIP body from the Convex site — **transport phase
    /// only**（请求/状态/Content-Type/响应体帽，全部发生在任何写盘之前）。
    /// BUG-20261206-098：从 download_skill_zip 拆出——解压（内容闸）由
    /// [`Self::download_and_install`] 在传输成功后单独执行且错误原样上抛，
    /// 回落语义只允许传输失败触发。
    async fn download_zip_body(&self, slug: &str) -> Result<Vec<u8>> {
        let site_url = self.site_url();
        let download_url = format!(
            "{}/api/v1/download?slug={}",
            site_url,
            urlencoding::encode(slug)
        );

        let response = self.client.get(&download_url).send().await.map_err(|e| {
            NemesisError::Other(format!(
                "ZIP download request failed: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;

        if !response.status().is_success() {
            let status = response.status();
            let body = nemesis_utils::http_cap::read_error_body(response).await;
            return Err(NemesisError::Other(format!(
                "ZIP download failed with status {}: {}",
                status,
                body.chars().take(512).collect::<String>()
            )));
        }

        // Check content type.
        if let Some(content_type) = response.headers().get("content-type") {
            let ct = content_type.to_str().unwrap_or("");
            if !ct.contains("zip") && !ct.contains("application/octet-stream") {
                return Err(NemesisError::Other(format!(
                    "unexpected content type for ZIP download: {}",
                    ct
                )));
            }
        }

        // 下载侧流式累计闸（BUG-20261101-273）：旧 `bytes()` 全量吞完才查
        // 50MB——顺序倒置，恶意/被攻陷源在检查前已把任意大 body 灌进内存
        // （与 zip_util::read_entry_capped「拒绝发生在读入过程本身」同一
        // 哲学）。BUG-20261107-005 收口：实现提升为 workspace 共享单一
        // 真相源（nemesis_utils::http_cap），本处换用共享版。
        let body = nemesis_utils::http_cap::read_body_capped(response, MAX_ZIP_BODY_BYTES)
            .await
            .map_err(NemesisError::Other)?;

        Ok(body)
    }
}

impl Default for ClawHubRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// ClawHub 技能包 zip 体积上限（压缩体）。
const MAX_ZIP_BODY_BYTES: u64 = 50 * 1024 * 1024;
/// 解压总量上限（未压缩实际落盘字节）——收编为家族单一真相源
/// [`crate::registry::MAX_SKILL_TOTAL_BYTES`]（BUG-20261114-059：三方
/// 注册表内容同一信任域，聚合上限同值同源，防横向分叉）。50MB 闸的是
/// 压缩体，Deflated 压缩比常见 3~10x、理论 >1000:1——炸弹条目靠本闸
/// 在读入过程中拒绝（见 [`extract_zip_to_dir_capped`] 分块预算拷贝）。
/// 正常技能包（SKILL.md/脚本，KB 级条目）远低于此，不误伤。
const MAX_TOTAL_UNCOMPRESSED_BYTES: u64 = crate::registry::MAX_SKILL_TOTAL_BYTES;

/// GitHub raw SKILL.md 回落 URL 构造单点（BUG-20261114-043）。
///
/// owner.handle 是 Convex API 外部数据（未经 validate_skill_identifier
/// 校验），`#`/`?`/空格裸插值会切断 fragment/query 指向错误资源——与
/// [`crate::url_enc::raw_content_url`] 同族分段 percent-encoding。slug
/// 在入口已过 validator，统一编码保持单点形态一致。
fn raw_skill_md_url(owner: &str, slug: &str) -> String {
    format!(
        "https://raw.githubusercontent.com/openclaw/skills/main/skills/{}/{}/SKILL.md",
        crate::url_enc::percent_encode_component(owner),
        crate::url_enc::percent_encode_component(slug)
    )
}

/// Extract a ZIP archive to a directory, flattening a single top-level directory if present.
fn extract_zip_to_dir(data: &[u8], target_dir: &str) -> Result<()> {
    extract_zip_to_dir_capped(data, target_dir, MAX_TOTAL_UNCOMPRESSED_BYTES)
}

fn extract_zip_to_dir_capped(data: &[u8], target_dir: &str, total_cap: u64) -> Result<()> {
    use std::io::Cursor;

    let reader = Cursor::new(data);
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| NemesisError::Other(format!("failed to read ZIP archive: {}", e)))?;

    // Collect all files to detect single top-level directory.
    let mut entries: Vec<String> = Vec::new();
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| NemesisError::Other(format!("failed to read ZIP entry {}: {}", i, e)))?;
        // zip 9：条目名解码可失败——诚实报错拒绝整包（畸形名字不允许静默转写）。
        entries.push(
            file.name()
                .map_err(|e| {
                    NemesisError::Other(format!("failed to decode ZIP entry {} name: {}", i, e))
                })?
                .to_string(),
        );
    }

    // 聚合文件数闸（BUG-20261114-059）：50MB 压缩体的中央目录可编码数十万
    // 条目，每条目几个字节的小文件海啸 = inode/目录项耗尽——体量闸管不住
    // 条目数，与 MAX_SKILL_TOTAL_BYTES 互补。任何解压发生前拒绝。
    if entries.len() > crate::registry::MAX_SKILL_FILE_COUNT {
        return Err(NemesisError::Security(format!(
            "skill package file count exceeds limit ({} > {})",
            entries.len(),
            crate::registry::MAX_SKILL_FILE_COUNT
        )));
    }

    // Determine prefix to strip (flatten single top-level dir).
    let prefix = find_common_prefix(&entries).unwrap_or_default();

    // BUG-20261206-098：词法闸 pre-pass——全部条目的 stripped relative
    // 路径在任何落盘前复判（与写循环内逐条目检查同一真相源判定）。旧形态
    // 边写边检 = 恶意包前 N-1 条已落盘才在第 N 条拒绝；pre-pass 后内容性
    // 拒绝零落盘（对齐 github_tree 预算闸「写盘前拒绝」家族契约）。目录/
    // 空名条目不落盘，跳过语义与写循环一致。写循环内检查保留（防御纵深）。
    for name in &entries {
        if name.ends_with('/') {
            continue;
        }
        let relative = if name.starts_with(&prefix) {
            &name[prefix.len()..]
        } else {
            name.as_str()
        };
        if !relative.is_empty() && nemesis_utils::zip_util::is_unsafe_rel_path(relative) {
            return Err(NemesisError::Security(format!(
                "path traversal detected: {}",
                relative
            )));
        }
    }

    // Re-read and extract.
    let reader = Cursor::new(data);
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| NemesisError::Other(format!("failed to re-read ZIP archive: {}", e)))?;

    std::fs::create_dir_all(target_dir).map_err(NemesisError::Io)?;

    // 解压总量累计（写入段逐条目累加，超 total_cap 拒绝）。
    let mut total_uncompressed: u64 = 0;
    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| NemesisError::Other(format!("failed to read ZIP entry {}: {}", i, e)))?;

        let name = file
            .name()
            .map_err(|e| {
                NemesisError::Other(format!("failed to decode ZIP entry {} name: {}", i, e))
            })?
            .to_string();
        if name.ends_with('/') {
            continue; // Skip directories.
        }

        // Strip prefix.
        let relative = if name.starts_with(&prefix) {
            &name[prefix.len()..]
        } else {
            &name
        };

        if relative.is_empty() {
            continue;
        }

        // 词法闸（is_unsafe_rel_path）：canonicalize 型检查（下方）在父目录
        // 不存在时被静默跳过——`newdir/../../../evil` 这类经不存在中间目录
        // 的穿越必须由词法闸兜死（ClawHub 包内容是发布者可控的）。
        if nemesis_utils::zip_util::is_unsafe_rel_path(relative) {
            return Err(NemesisError::Security(format!(
                "path traversal detected: {}",
                relative
            )));
        }

        let dest_path = std::path::Path::new(target_dir).join(relative);

        // Path traversal check.
        let canonical_target = std::path::Path::new(target_dir)
            .canonicalize()
            .unwrap_or_else(|_| std::path::PathBuf::from(target_dir));
        if let Some(parent) = dest_path.parent()
            && let Ok(canonical_parent) = parent.canonicalize()
            && !canonical_parent.starts_with(&canonical_target)
        {
            return Err(NemesisError::Security(format!(
                "path traversal detected: {}",
                relative
            )));
        }

        // Create parent directory.
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent).map_err(NemesisError::Io)?;
        }

        // Write file —— 分块预算拷贝（BUG-20261114-059）：旧形态
        // std::io::copy 把**整条**条目写完才累加、才查 total_cap——单条目
        // 炸弹（50MB 压缩 × deflate ~1032:1 ≈ 51GB 解压）在闸门触发前已
        // 整条落盘，「撑爆磁盘前拒绝」不变量不成立。改逐块读入累计，
        // 超限在读入过程中断（下载侧 read_body_capped 同哲学），落盘
        // 上界 = total_cap + 一个分块。中断即清理残留部分文件（best
        // effort；权威清理仍归 installer 拒绝臂的 staging 移除）。
        let mut output = std::fs::File::create(&dest_path).map_err(NemesisError::Io)?;
        let mut chunk = [0u8; 64 * 1024];
        loop {
            let n = std::io::Read::read(&mut file, &mut chunk).map_err(NemesisError::Io)?;
            if n == 0 {
                break;
            }
            total_uncompressed += n as u64;
            if total_uncompressed > total_cap {
                drop(output);
                let _ = nemesis_utils::fsutil::remove_file_resilient(&dest_path);
                return Err(NemesisError::Security(format!(
                    "uncompressed size exceeds limit (>{total_cap} bytes): decompression bomb suspected",
                )));
            }
            std::io::Write::write_all(&mut output, &chunk[..n]).map_err(NemesisError::Io)?;
        }
    }

    Ok(())
}

/// Find a common prefix directory if all entries share a single top-level directory.
fn find_common_prefix(entries: &[String]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }

    // Check if all entries start with the same top-level directory.
    let first_dir = entries[0].split('/').next()?;
    if first_dir.is_empty() {
        return None;
    }

    let all_same = entries
        .iter()
        .all(|e| e.starts_with(&format!("{}/", first_dir)) || e == first_dir);
    if all_same {
        Some(format!("{}/", first_dir))
    } else {
        None
    }
}

/// Check if staging_dir contains a single subdirectory at the top level.
/// If so, return the path to that subdirectory (for flattening).
/// Otherwise, return staging_dir as-is.
///
/// Mirrors Go's `flattenSingleTopDir(stagingDir)`.
#[allow(dead_code)]
fn flatten_single_top_dir(staging_dir: &std::path::Path) -> std::path::PathBuf {
    let entries: Vec<_> = std::fs::read_dir(staging_dir)
        .ok()
        .map(|rd| rd.filter_map(|e| e.ok()).collect())
        .unwrap_or_default();

    // If there's exactly one entry and it's a directory, flatten into it
    if entries.len() == 1 && entries[0].file_type().map(|t| t.is_dir()).unwrap_or(false) {
        staging_dir.join(entries[0].file_name())
    } else {
        staging_dir.to_path_buf()
    }
}

/// Move all files and directories from src_dir to dst_dir.
///
/// Mirrors Go's `moveDirContents(srcDir, dstDir)`.
#[allow(dead_code)]
fn move_dir_contents(src_dir: &std::path::Path, dst_dir: &std::path::Path) -> Result<()> {
    let entries: Vec<_> = std::fs::read_dir(src_dir)
        .map_err(NemesisError::Io)?
        .filter_map(|e| e.ok())
        .collect();

    for entry in entries {
        let src_path = entry.path();
        let file_name = entry.file_name();
        let dst_path = dst_dir.join(&file_name);

        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            std::fs::create_dir_all(&dst_path).map_err(NemesisError::Io)?;
            move_dir_contents(&src_path, &dst_path)?;
        } else {
            let data = std::fs::read(&src_path).map_err(|e| {
                NemesisError::Other(format!(
                    "failed to read {}: {}",
                    file_name.to_string_lossy(),
                    e
                ))
            })?;
            // 原子落盘（BUG-20261123-007，家族唯一真相源）。
            nemesis_utils::file::write_file_atomic(&dst_path.to_string_lossy(), &data, 0o644)
                .map_err(|e| {
                    NemesisError::Other(format!(
                        "failed to write {}: {}",
                        file_name.to_string_lossy(),
                        e
                    ))
                })?;
        }
    }

    Ok(())
}

// --- Convex API types ---

/// Convex response envelope.
#[derive(Debug, Deserialize)]
struct ConvexResponse {
    status: String,
    value: serde_json::Value,
    #[serde(rename = "errorMessage")]
    error_message: Option<String>,
}

/// ClawHub search API response.
#[derive(Debug, Deserialize)]
struct ClawhubSearchResponse {
    results: Vec<ClawhubSearchItem>,
}

/// Single search result from ClawHub API.
#[derive(Debug, Deserialize)]
struct ClawhubSearchItem {
    score: f64,
    slug: String,
    #[serde(rename = "displayName")]
    display_name: String,
    summary: String,
    #[allow(dead_code)]
    version: Option<String>,
}

/// Skill list item from Convex skills:list.
#[derive(Debug, Deserialize)]
struct ConvexSkillListItem {
    slug: String,
    #[serde(rename = "displayName")]
    display_name: String,
    summary: String,
    stats: ConvexStats,
}

/// Browse response from ClawHub REST API.
#[derive(Debug, Deserialize)]
struct ClawhubBrowseResponse {
    #[serde(default)]
    items: Vec<ClawhubBrowseItem>,
    #[serde(rename = "nextCursor", default)]
    next_cursor: Option<String>,
}

/// Single item from ClawHub browse API.
#[derive(Debug, Deserialize)]
struct ClawhubBrowseItem {
    slug: String,
    #[serde(rename = "displayName", default)]
    display_name: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    stats: ConvexStats,
}

/// Stats sub-object.
#[derive(Debug, Default, Deserialize)]
struct ConvexStats {
    #[serde(default)]
    downloads: f64,
}

/// Full skill detail from Convex skills:getBySlug.
#[derive(Debug, Deserialize)]
struct ConvexSkillDetail {
    owner: ConvexOwner,
    skill: ConvexSkill,
    #[serde(rename = "latestVersion")]
    latest_version: ConvexLatestVersion,
    #[serde(rename = "resolvedSlug")]
    resolved_slug: String,
}

/// Owner sub-object.
#[derive(Debug, Deserialize)]
struct ConvexOwner {
    handle: String,
}

/// Skill sub-object.
#[derive(Debug, Deserialize)]
struct ConvexSkill {
    slug: String,
    #[serde(rename = "displayName")]
    display_name: String,
    summary: String,
    #[allow(dead_code)]
    stats: ConvexStats,
}

/// Latest version sub-object.
#[derive(Debug, Deserialize)]
struct ConvexLatestVersion {
    version: String,
}

/// 解析 `skills:getBySlug` 的 `value` 成 [`ConvexSkillDetail`]（三消费点
/// 单一收口：get_skill_meta / download_and_install / get_skill_content）。
///
/// BUG-20261130-088（2026-11-30 活体实证）：裸 slug 被多个发布者占用时，
/// clawhub API 的**合法回答是歧义形态**——`ambiguous: true` + 四个结构字段
/// （owner/skill/latestVersion/resolvedSlug）显式 null + `ambiguousMatches`
/// 清单（实测 clawhub 头部技能 7/7 全中：pdf/github/ontology/gog/
/// skill-vetter/self-improving/self-improving-agent，其中 `github` 有 8 个
/// 发布者）；owner 限定形态则回 `value: null`。旧实现把两种形态直接喂进
/// 全裸非 Option 的 [`ConvexSkillDetail`]，用户看到的是
/// `invalid type: null, expected struct ConvexOwner` 的原始 serde 错误——
/// API 的合法语义回答被当成畸形数据炸掉。这里在解析前拦截：歧义形态 →
/// 语义错误（列出发布者清单；clawhub API 契约要求 `ownerHandle` 消歧，
/// 当前安装/详情链路只有裸 slug 概念——错误信息如实告知，不猜测代选）；
/// `value: null` → NotFound；仅正常形态进结构体解析。
fn parse_skill_detail(value: serde_json::Value, slug: &str) -> Result<ConvexSkillDetail> {
    if value.is_null() {
        return Err(NemesisError::NotFound(format!(
            "skill '{}' not found on clawhub",
            slug
        )));
    }
    let ambiguous = value
        .get("ambiguous")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if ambiguous {
        let owners: Vec<String> = value
            .get("ambiguousMatches")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        m.get("ownerHandle")
                            .and_then(|h| h.as_str())
                            .map(String::from)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let owner_list = if owners.is_empty() {
            "publisher list unavailable".to_string()
        } else {
            owners.join(", ")
        };
        return Err(NemesisError::Other(format!(
            "slug '{}' is claimed by {} publisher(s) on clawhub ({}); \
             the API requires an ownerHandle to disambiguate",
            slug,
            owners.len(),
            owner_list
        )));
    }
    serde_json::from_value(value).map_err(NemesisError::Serialization)
}

/// Minimal URL encoding (avoids extra dependency).
///
/// BUG-20261113-162：实现收敛到共享单点 [`crate::url_enc`]，此内嵌模块
/// 保留旧路径名 delegate（既有调用面不变）。编码按 UTF-8 字节迭代：
/// 按 char 迭代后 `as u8` 截断多字节码点会静默腐蚀非 ASCII 检索词。
mod urlencoding {
    pub fn encode(s: &str) -> String {
        crate::url_enc::percent_encode_component(s)
    }
}

#[cfg(test)]
mod tests;
