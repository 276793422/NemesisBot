//! Skills command - manage skills (install, list, remove, search, show, cache).
//!
//! Uses nemesis_skills crate for registry management and search.

use crate::common;
use anyhow::Result;

/// registry 直读下载体（skills.json 索引 / SKILL.md）读取上限：1MB。
///
/// 两者合同都是 KB 级文本；registry 源经 `skills add-source` 用户可配，
/// 超帽在读入中途诚实断开而不是把任意大 body 灌进内存
/// （BUG-20261115-025，nemesis_utils::http_cap 单一真相源）。
const SKILLS_DOWNLOAD_READ_CAP: u64 = 1024 * 1024;

#[derive(clap::Subcommand)]
pub enum SkillsAction {
    /// List installed skills
    List,
    /// Search for skills in registries
    Search {
        /// Search query (optional - shows all if omitted)
        query: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Install a skill from registry or GitHub（漏斗：验签→pin→扫描→
    /// 版本龄→审批卡→lockfile 记账）
    Install {
        /// Skill reference (registry/slug or user/repo[@ref])
        skill: String,
        /// Skip the install approval prompt (non-interactive / scripts)
        #[arg(long)]
        yes: bool,
    },
    /// lockfile 漂移检测（缺省全量；name 查单条）
    Verify {
        /// Skill name (omit for all)
        name: Option<String>,
    },
    /// Remove an installed skill
    Remove {
        /// Skill name to remove
        name: String,
    },
    /// Manage skill registries
    Source {
        #[command(subcommand)]
        action: SourceAction,
    },
    /// Add a skill source (shorthand for 'source add')
    #[command(name = "add-source")]
    AddSource {
        /// GitHub URL of the skill source
        url: String,
    },
    /// Validate a skill file
    Validate {
        /// Path to SKILL.md or skill directory
        path: String,
    },
    /// Show skill details
    Show {
        /// Skill name
        name: String,
    },
    /// Manage search cache
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
    /// Install built-in skills to workspace
    #[command(name = "install-builtin")]
    InstallBuiltin {
        /// Skill name (omit for all)
        name: Option<String>,
    },
    /// List available built-in skills
    #[command(name = "list-builtin")]
    ListBuiltin,
    /// Install a skill from openclaw/skills via the unified funnel (legacy command name kept)
    #[command(name = "install-clawhub")]
    InstallClawhub {
        /// Author name
        author: String,
        /// Skill name
        skill_name: String,
        /// Output directory name (defaults to skill_name)
        output_name: Option<String>,
        /// Skip the install approval prompt (non-interactive / scripts)
        #[arg(long)]
        yes: bool,
    },
    /// Learn from a directory/URL/conversation/notes and create a skill
    Learn {
        /// Source: a local directory/file path, a URL, or pasted notes
        source: String,
        /// Optional skill name (auto-chosen if omitted)
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(clap::Subcommand)]
pub enum SourceAction {
    /// List configured registries
    List,
    /// Add a new skill registry (auto-detects structure)
    Add {
        /// GitHub URL of the registry (e.g., https://github.com/user/repo, user/repo, git@github.com:user/repo.git)
        url: String,
    },
    /// Remove a skill registry
    Remove {
        /// Registry name
        name: String,
    },
}

#[derive(clap::Subcommand)]
pub enum CacheAction {
    /// Show cache statistics
    Stats,
    /// Clear the search cache
    Clear,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse a GitHub URL into owner/repo format.
/// Supports: https://github.com/user/repo, git@github.com:user/repo.git, user/repo
fn parse_github_url(url: &str) -> Result<(String, String)> {
    let url = url.trim().trim_end_matches('/');

    // https://github.com/user/repo
    if url.starts_with("https://github.com/") || url.starts_with("http://github.com/") {
        let stripped = url
            .strip_prefix("https://github.com/")
            .or_else(|| url.strip_prefix("http://github.com/"))
            .unwrap_or("");
        let parts: Vec<&str> = stripped.splitn(2, '/').collect();
        if parts.len() == 2 {
            let repo = parts[1].trim_end_matches(".git").to_string();
            return Ok((parts[0].to_string(), repo));
        }
        // (, quality-hardening goal 冲刺) 前缀命中但只有 owner
        // 段时原实现掉进下面的 shorthand 分支，产出 ("https:", "/github.com/
        // onlyowner") 垃圾解析。与 nemesis-web handlers/skills.rs 同修：
        // 前缀已匹配就直接报错，不再当 shorthand。
        return Err(anyhow::anyhow!(
            "Invalid GitHub URL: {}. Supported formats: https://github.com/user/repo, git@github.com:user/repo.git, user/repo",
            url
        ));
    }

    // git@github.com:user/repo.git
    if url.starts_with("git@github.com:") {
        let stripped = url.strip_prefix("git@github.com:").unwrap_or("");
        let parts: Vec<&str> = stripped.trim_end_matches(".git").splitn(2, '/').collect();
        if parts.len() == 2 {
            return Ok((parts[0].to_string(), parts[1].to_string()));
        }
    }

    // user/repo shorthand
    if url.contains('/') && !url.contains(' ') {
        let parts: Vec<&str> = url.splitn(2, '/').collect();
        if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            return Ok((parts[0].to_string(), parts[1].to_string()));
        }
    }

    Err(anyhow::anyhow!(
        "Invalid GitHub URL: {}. Supported formats: https://github.com/user/repo, git@github.com:user/repo.git, user/repo",
        url
    ))
}

/// Load or create registry config from skills config file.
fn load_registry_config(skills_cfg: &std::path::Path) -> nemesis_skills::types::RegistryConfig {
    if !skills_cfg.exists() {
        return nemesis_skills::types::RegistryConfig::default();
    }
    // BUG-20261124-013：读失败/解析失败必须可观测——任一数值字段类型失配
    // （如 Dashboard 面历史写入的负数 vs 运行时面 usize/u64）会让整档静默
    // 回落 default，用户自定义源/并发/缓存全丢且无任何线索；warn 一行把
    // 根因留在现场（与 nemesis-web handlers/skills.rs 同源纪律）。
    let data = match nemesis_utils::fsutil::read_config_string(skills_cfg) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("[Skills] config.skills.json 读取失败，registry 配置回落默认: {e}");
            return nemesis_skills::types::RegistryConfig::default();
        }
    };
    match serde_json::from_str::<nemesis_skills::types::RegistryConfig>(&data) {
        Ok(config) => config,
        Err(e) => {
            tracing::warn!(
                "[Skills] config.skills.json 解析失败，registry 配置回落默认（自定义源/并发/缓存将丢失）: {e}"
            );
            nemesis_skills::types::RegistryConfig::default()
        }
    }
}

/// Save registry config to skills config file.
fn save_registry_config(
    skills_cfg: &std::path::Path,
    config: &nemesis_skills::types::RegistryConfig,
) -> Result<()> {
    let dir = skills_cfg.parent().unwrap();
    let _ = std::fs::create_dir_all(dir);
    // 统一原子写入（config.skills.json）。
    nemesis_utils::write_file_atomic(
        &skills_cfg.to_string_lossy(),
        serde_json::to_string_pretty(config)
            .unwrap_or_default()
            .as_bytes(),
        0o600,
    )
    .map_err(anyhow::Error::msg)?;
    Ok(())
}

/// Built-in skills definitions (aligned with Go).
fn get_builtin_skills() -> Vec<(&'static str, &'static str)> {
    vec![
        ("weather", "Weather information lookup"),
        ("news", "News headlines and summaries"),
        ("stock", "Stock price queries"),
        ("calculator", "Mathematical calculations"),
        (
            "structured-development",
            "Structured development workflow with phases (plan -> develop -> test -> review)",
        ),
        (
            "build-project",
            "Project build workflow with version injection",
        ),
        (
            "automated-testing",
            "Automated testing workflow with TestAIServer",
        ),
        (
            "desktop-automation",
            "Windows desktop window operations (window-mcp)",
        ),
        (
            "wsl-operations",
            "WSL environment operations and management",
        ),
        ("dump-analyze", "Dump file analysis and debugging"),
    ]
}

/// Detect the skill structure of a GitHub repository.
/// Returns (index_type, skill_path_pattern, branch).
///
/// (同类横向, quality-hardening goal 冲刺) 改为 async fn 用
/// 【异步】reqwest client：唯一调用方 cmd_source_add 已随之 async 化，经
/// run() 的 block_in_place 臂在 CLI 的 tokio runtime 上驱动（同文件 Search/
/// Install/Learn 臂的既有模式）。reqwest::blocking:Client 内部嵌套 runtime，
/// 在 run_command 的 block_on 上下文 drop 必 panic（#27 同拓扑探针实证，
/// 见 shutdown/tests.rs 探针段）。显式.timeout(30s) 保持与 blocking 默认
/// 超时语义一致。
async fn detect_skill_structure(owner: &str, repo: &str) -> (String, String, String) {
    let branches = ["main", "master"];

    for branch in &branches {
        let base_url = format!("https://api.github.com/repos/{}/{}/contents", owner, repo);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        // Mode A: skills/{slug}/SKILL.md (two-level)
        let skills_url = format!("{}{}?ref={}", base_url, "/skills", branch);
        if let Ok(resp) = client
            .get(&skills_url)
            .header("User-Agent", "nemesisbot")
            .send()
            .await
            && resp.status().is_success()
            // BUG-20261124-007：目录列表响应体有帽读取——与同函数 Mode C
            // （BUG-20261115-025 已修形态）对齐。025 横扫「无第五处」声明
            // 在同函数内即漏网：contents 列表虽有 GitHub 平台条目上界，
            // 外流统一接帽不逐域豁免（handlers/skills.rs 同名函数已同款）。
            && let Ok(data) =
                nemesis_utils::http_cap::read_body_capped(resp, SKILLS_DOWNLOAD_READ_CAP).await
            && let Ok(entries) = serde_json::from_slice::<Vec<serde_json::Value>>(&data)
        {
            let skill_dirs: Vec<&str> = entries
                .iter()
                .filter_map(|e| {
                    if e.get("type").and_then(|v| v.as_str()) == Some("dir") {
                        e.get("name").and_then(|v| v.as_str())
                    } else {
                        None
                    }
                })
                .take(5)
                .collect();

            let mut has_skill_md = false;
            for dir in &skill_dirs {
                let check_url = format!(
                    "{}{}{}{}/SKILL.md?ref={}",
                    base_url, "/skills/", dir, "", branch
                );
                if let Ok(r) = client
                    .get(&check_url)
                    .header("User-Agent", "nemesisbot")
                    .send()
                    .await
                    && r.status().is_success()
                {
                    has_skill_md = true;
                    break;
                }
            }

            if has_skill_md {
                return (
                    "github_api".to_string(),
                    "skills/{slug}/SKILL.md".to_string(),
                    branch.to_string(),
                );
            }
        }

        // Mode B: skills/{author}/{slug}/SKILL.md (three-level)
        // Check if first subdirectory of skills/ contains subdirectories with SKILL.md
        // This is handled by Mode A pattern already for most cases

        // Mode C: skills.json index
        let index_url = format!(
            "https://raw.githubusercontent.com/{}/{}/{}/skills.json",
            owner, repo, branch
        );
        if let Ok(resp) = client
            .get(&index_url)
            .header("User-Agent", "nemesisbot")
            .send()
            .await
            && resp.status().is_success()
            // BUG-20261115-025：索引体有帽读取（registry 源经 skills
            // add-source 用户可配；裸 text() 让失控源 200 态灌内存）。
            // 索引是 KB 级 JSON，1MB 帽余量充足；from_slice 顺带把
            // 非法 UTF-8 拒在解析层（原 lossy 形态替换字符后再解析）。
            && let Ok(data) =
                nemesis_utils::http_cap::read_body_capped(resp, SKILLS_DOWNLOAD_READ_CAP).await
            && serde_json::from_slice::<Vec<serde_json::Value>>(&data).is_ok()
        {
            return (
                "skills_json".to_string(),
                "skills.json".to_string(),
                branch.to_string(),
            );
        }

        // Mode D: {slug}/SKILL.md at root level
        let root_url = format!("{}?ref={}", base_url, branch);
        if let Ok(resp) = client
            .get(&root_url)
            .header("User-Agent", "nemesisbot")
            .send()
            .await
            && resp.status().is_success()
            // BUG-20261124-007：同 Mode A——根目录列表响应体有帽读取。
            && let Ok(data) =
                nemesis_utils::http_cap::read_body_capped(resp, SKILLS_DOWNLOAD_READ_CAP).await
            && let Ok(entries) = serde_json::from_slice::<Vec<serde_json::Value>>(&data)
        {
            let skip_dirs = [
                "src", "pkg", "cmd", "internal", "docs", ".github", "test", "tests", "examples",
                "scripts", "config",
            ];
            let root_dirs: Vec<&str> = entries
                .iter()
                .filter_map(|e| {
                    if e.get("type").and_then(|v| v.as_str()) == Some("dir") {
                        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        if !skip_dirs.contains(&name) && !name.starts_with('.') {
                            Some(name)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
                .take(5)
                .collect();

            for dir in &root_dirs {
                let check_url = format!("{}/{}?ref={}", base_url, dir, branch);
                if let Ok(r) = client
                    .get(&check_url)
                    .header("User-Agent", "nemesisbot")
                    .send()
                    .await
                    && r.status().is_success()
                    && let Ok(sub_entries) = r.json::<Vec<serde_json::Value>>().await
                    && sub_entries.iter().any(|e| {
                        e.get("name").and_then(|v| v.as_str()) == Some("SKILL.md")
                            && e.get("type").and_then(|v| v.as_str()) == Some("file")
                    })
                {
                    return (
                        "github_api".to_string(),
                        format!("{}/SKILL.md", dir),
                        branch.to_string(),
                    );
                }
            }
        }
    }

    // Default fallback
    (
        "github_api".to_string(),
        "skills/{slug}/SKILL.md".to_string(),
        "main".to_string(),
    )
}

// ---------------------------------------------------------------------------
// Command implementations
// ---------------------------------------------------------------------------

fn cmd_list(skills_dir: &std::path::Path) -> Result<()> {
    println!("Installed Skills");
    println!("================");
    if skills_dir.exists() {
        let mut entries: Vec<_> = std::fs::read_dir(skills_dir)?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .collect();
        entries.sort_by_key(|e| e.file_name());

        if entries.is_empty() {
            println!("  No skills installed.");
        } else {
            // Determine builtin skill names
            let builtins: Vec<&str> = get_builtin_skills().iter().map(|(n, _)| *n).collect();

            for entry in &entries {
                let name = entry.file_name().to_string_lossy().to_string();
                let has_skill_md = entry.path().join("SKILL.md").exists();
                let is_forge = name.ends_with("-forge");

                // Determine source type
                let source_type = if is_forge {
                    "forge"
                } else if builtins.contains(&name.as_str()) {
                    "builtin"
                } else {
                    "local"
                };

                // Try to read description from SKILL.md
                let desc = if has_skill_md {
                    std::fs::read_to_string(entry.path().join("SKILL.md"))
                        .ok()
                        .and_then(|content| {
                            content
                                .lines()
                                .find(|l| {
                                    l.trim().starts_with("description:")
                                        || l.trim().starts_with("# ")
                                })
                                .map(|l| {
                                    let l = l.trim();
                                    if l.starts_with('#') {
                                        l.trim_start_matches('#').trim().to_string()
                                    } else {
                                        l.trim_start_matches("description:")
                                            .trim()
                                            .trim_matches('"')
                                            .to_string()
                                    }
                                })
                        })
                        .unwrap_or_default()
                } else {
                    String::new()
                };

                let badge = if is_forge {
                    " (forge)"
                } else if !has_skill_md {
                    " (no SKILL.md)"
                } else {
                    ""
                };
                if desc.is_empty() {
                    println!("  {}{} [{}]", name, badge, source_type);
                } else {
                    println!("  {}{} [{}] - {}", name, badge, source_type, desc);
                }
            }
        }
    } else {
        println!("  Skills directory not found.");
    }
    println!();
    println!("Search for skills: nemesisbot skills search <query>");
    println!("Install a skill: nemesisbot skills install <registry/slug>");
    Ok(())
}

async fn cmd_search(skills_cfg: &std::path::Path, query: &str, limit: usize) -> Result<()> {
    println!("🔍 Searching for '{}' (limit: {})...", query, limit);

    let config = load_registry_config(skills_cfg);
    let manager = nemesis_skills::registry::RegistryManager::from_config(config);

    let registry_names = manager.registries();
    if registry_names.is_empty() {
        println!("  No skill registries configured.");
        println!("  Add a source: nemesisbot skills add-source <github-url>");
        println!("  Or install directly: nemesisbot skills install <owner/repo>");
        return Ok(());
    }

    println!(
        "  Searching {} registry/ies: {}...",
        registry_names.len(),
        registry_names.join(", ")
    );

    match manager.search_all(query, limit).await {
        Ok(grouped_results) => {
            let mut total = 0;
            for group in &grouped_results {
                if group.results.is_empty() {
                    continue;
                }
                println!();
                println!(
                    "  {} ({} result(s){})",
                    group.registry_name,
                    group.results.len(),
                    if group.truncated { ", truncated" } else { "" }
                );
                println!("  {}", "-".repeat(50));
                for (i, result) in group.results.iter().enumerate() {
                    let score = format!("{:.0}%", result.score * 100.0);
                    println!("  {}. {} (score: {})", i + 1, result.slug, score);
                    if !result.display_name.is_empty() {
                        println!("     Name: {}", result.display_name);
                    }
                    if !result.summary.is_empty() {
                        let truncated_summary = if result.summary.chars().count() > 100 {
                            format!("{}...", result.summary.chars().take(97).collect::<String>())
                        } else {
                            result.summary.clone()
                        };
                        println!("     Description: {}", truncated_summary);
                    }
                    println!(
                        "     Install: nemesisbot skills install {}/{}",
                        group.registry_name, result.slug
                    );
                }
                total += group.results.len();
            }
            println!();
            println!(
                "  Total: {} result(s) from {} registry/ies",
                total,
                grouped_results.len()
            );
        }
        Err(e) => {
            println!("  Search failed: {}", e);
            println!();
            println!("  Fallback: Try installing directly from GitHub:");
            println!("    nemesisbot skills install <owner>/<repo>");
        }
    }
    Ok(())
}

/// 主配置 skills 安全策略注入（BUG-20261217-033）：缺文件/缺段 = installer
/// 默认不变；**文件在场但读失败 = 拒绝安装**——安全策略（allow_unsigned/
/// 版本龄闸）不可判定时不得折成「缺段」静默落默认放行。
fn apply_skills_policy(
    installer: &mut nemesis_skills::installer::SkillInstaller,
    main_cfg: &std::path::Path,
) -> Result<()> {
    match nemesis_config::load_config(main_cfg) {
        Ok(cfg) => {
            if let Some(skills) = cfg.skills {
                installer.set_allow_unsigned(skills.allow_unsigned);
                installer.set_age_policy(skills.min_age_days, &skills.min_age_policy);
            }
            Ok(())
        }
        Err(e) => anyhow::bail!(
            "主配置 {} 读取失败，无法确认 skills 安全策略（allow_unsigned/版本龄闸），已拒绝安装: {e}",
            main_cfg.display()
        ),
    }
}

async fn cmd_install(
    skills_dir: &std::path::Path,
    skills_cfg: &std::path::Path,
    main_cfg: &std::path::Path,
    skill_ref: &str,
    yes: bool,
) -> Result<()> {
    // 安装统一走 SkillInstaller 漏斗（验签 → pin → 扫描 →
    // 版本龄 → 审批卡 → lockfile）。registry 解析失败的 GitHub
    // 回退也走漏斗（旧裸 raw 下载路径废弃——绕过供应链检查面）。
    let workspace = skills_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| skills_dir.to_path_buf());
    let mut installer =
        nemesis_skills::installer::SkillInstaller::new(&workspace.to_string_lossy());

    // / 主配置消费：主配置 config.json（home 根，common::config_path）
    // 的 skills 段。缺文件/缺段按默认（allow_unsigned=true、龄闸关）；
    // 读失败拒绝（BUG-20261217-033）。
    // 复查修复：此前读 workspace.join("config.json")——主配置
    // 现行布局在 home 根，CLI 装技能永远读不到用户 skills 安全策略，静默
    // 回落默认放行。
    apply_skills_policy(&mut installer, main_cfg)?;
    // CLI 通路：交互审批卡（yes 跳过）。
    installer.set_install_gate(std::sync::Arc::new(CliInstallGate { yes }));

    let config = load_registry_config(skills_cfg);
    installer.set_registry_manager(nemesis_skills::registry::RegistryManager::from_config(
        config,
    ));

    // GitHub 直连形态：URL / git@ / owner/repo@ref。
    let looks_github = skill_ref.starts_with("https://github.com/")
        || skill_ref.starts_with("http://github.com/")
        || skill_ref.starts_with("git@github.com:")
        || skill_ref.contains('@');
    if looks_github {
        return install_via_github_funnel(&mut installer, skill_ref).await;
    }

    // Parse registry/slug format
    let (registry_name, slug) = if skill_ref.contains('/') {
        let parts: Vec<&str> = skill_ref.splitn(2, '/').collect();
        (parts[0].to_string(), parts[1].to_string())
    } else {
        // Try to find in any registry
        println!("No registry specified. Searching for '{}'...", skill_ref);
        let grouped = installer
            .search_registries(skill_ref, 1)
            .await
            .unwrap_or_default();
        let flat = nemesis_skills::installer::SkillInstaller::flatten_search_results(&grouped);
        if let Some(found) = flat.first() {
            println!("  Found: {} in {}", found.slug, found.registry_name);
            (found.registry_name.clone(), found.slug.clone())
        } else {
            println!("  Skill '{}' not found in any registry.", skill_ref);
            println!("  Trying GitHub fallback...");
            return install_via_github_funnel(&mut installer, skill_ref).await;
        }
    };

    if !installer.has_registry(&registry_name) {
        // 不是已配置 registry 名——按 GitHub owner/repo 直装（漏斗内）。
        println!("  '{}' 不是已配置源，按 GitHub 仓库处理...", registry_name);
        return install_via_github_funnel(&mut installer, skill_ref).await;
    }

    println!("📥 Installing skill: {}/{}", registry_name, slug);
    let _ = std::fs::create_dir_all(skills_dir);

    match installer.install(&registry_name, &slug, "latest").await {
        Ok(result) => {
            println!("  ✅ Installed: {} v{}", slug, result.version);
            println!(
                "  Location: {}",
                workspace.join("skills").join(&slug).display()
            );
            if result.is_suspicious {
                println!("  ⚠ 内容有可疑特征（未拦截，已记录安全检查）");
            }
        }
        Err(e @ nemesis_types::error::NemesisError::Security(_)) => {
            // 安全关裁决**终局**，不做 GitHub fallback（2026-11-16 装时拦
            // e2e 实测发现）：registry 侧已对该内容下了「拦截」结论——
            // fallback 换源安装 = 用另一来源的同名内容绕开该裁决（同名
            // owner/slug 仓库可被第三方占位）；且 fallback 失败的最终错误
            // 是误导性 GitHub 404，诚实的拦截理由反被埋在中间行。可用性类
            // 错误（网络/NotFound）维持既有 fallback 语义不变。
            println!("  ⛔ 被安全关拦截，安装终止（不做 GitHub 回退）：{e}");
            anyhow::bail!("安装失败: {e}");
        }
        Err(e) => {
            println!("  Install from registry failed: {}", e);
            println!("  Trying GitHub fallback...");
            let full_ref = format!("{}/{}", registry_name, slug);
            install_via_github_funnel(&mut installer, &full_ref).await?;
        }
    }
    Ok(())
}

/// GitHub 直装（统一经漏斗：pin+sha256/验签/扫描/审批/lockfile）。
async fn install_via_github_funnel(
    installer: &mut nemesis_skills::installer::SkillInstaller,
    repo_ref: &str,
) -> Result<()> {
    let repo_ref = normalize_repo_ref(repo_ref);
    let outcome = installer
        .install_github(&repo_ref)
        .await
        .map_err(|e| anyhow::anyhow!("安装失败: {e}"))?;
    println!("  ✅ Installed: {}", outcome.slug);
    println!("  Source: {}", outcome.source);
    if !outcome.commit.is_empty() {
        println!(
            "  Pinned commit: {}",
            // commit 来自远端 registry 响应（未验 hex），字符边界安全短显
            //（字节切片在多字节字符中间 panic）。
            outcome.commit.chars().take(12).collect::<String>()
        );
    }
    println!("  Trust: {}", outcome.trust);
    println!("  Files: {}", outcome.files_installed);
    Ok(())
}

/// `owner/repo`、完整 URL、自带 `@ref` 形态统一归一为 `owner/repo[@ref]`。
fn normalize_repo_ref(repo: &str) -> String {
    let repo = repo.trim();
    if repo.contains('@') {
        return repo.to_string();
    }
    match parse_github_url(repo) {
        Ok((owner, name)) => format!("{owner}/{name}"),
        Err(_) => repo.to_string(),
    }
}

/// CLI 通路审批门：打印审批卡 → 交互确认；`--yes` 跳过；非交互
/// stdin 无 `--yes` = 拒绝（脚本/CI 必须显式确认，诚实不猜）。
struct CliInstallGate {
    yes: bool,
}

#[async_trait::async_trait]
impl nemesis_skills::install_gate::InstallGate for CliInstallGate {
    async fn decide(
        &self,
        plan: &nemesis_skills::install_gate::InstallPlan,
    ) -> nemesis_skills::install_gate::InstallDecision {
        use nemesis_skills::install_gate::InstallDecision;

        println!("{}", "─".repeat(60));
        println!("{}", plan.summary());
        println!("{}", "─".repeat(60));

        if self.yes {
            println!("--yes：跳过确认，继续安装");
            return InstallDecision::Approve;
        }

        use std::io::IsTerminal as _;
        if !std::io::stdin().is_terminal() {
            return InstallDecision::Deny {
                reason: "非交互环境需要 --yes 显式确认".to_string(),
            };
        }

        print!("允许安装？[y/N] ");
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_ok() {
            let answer = line.trim().to_ascii_lowercase();
            if answer == "y" || answer == "yes" {
                return InstallDecision::Approve;
            }
        }
        InstallDecision::Deny {
            reason: "用户拒绝了安装".to_string(),
        }
    }

    fn name(&self) -> &str {
        "cli"
    }
}

/// lockfile 漂移检测（缺省全量；name 查单条）。
fn cmd_verify(workspace: &std::path::Path, name: Option<&str>) -> Result<()> {
    let installer = nemesis_skills::installer::SkillInstaller::new(&workspace.to_string_lossy());
    match name {
        Some(name) => {
            let report = installer
                .verify_skill_drift(name)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if report.clean {
                println!("✅ Skill '{name}' 无漂移（与 skills.lock.json 记账一致）");
            } else {
                println!("{}", report.summary());
            }
        }
        None => {
            let all = installer.verify_all_drift();
            if all.is_empty() {
                println!("skills.lock.json 无记账（通过 skills install 安装后自动记账）");
                return Ok(());
            }
            let clean = all.iter().filter(|r| r.clean).count();
            for r in &all {
                if r.clean {
                    println!("  ✅ {}", r.slug);
                } else {
                    println!("  {}", r.summary());
                }
            }
            println!();
            println!(
                "共 {} 个技能，{} 干净，{} 有漂移",
                all.len(),
                clean,
                all.len() - clean
            );
        }
    }
    Ok(())
}

/// Remove a skill（走 SkillInstaller——路径围栏 + lockfile 记账同步移除）。
fn cmd_remove(workspace: &std::path::Path, name: &str) -> Result<()> {
    let installer = nemesis_skills::installer::SkillInstaller::new(&workspace.to_string_lossy());
    match installer.uninstall(name) {
        Ok(()) => println!("🗑️ Skill removed: {}", name),
        Err(nemesis_types::error::NemesisError::NotFound(_)) => {
            println!("Skill not found: {}", name);
        }
        Err(e) => anyhow::bail!("{e}"),
    }
    Ok(())
}

fn cmd_show(skills_dir: &std::path::Path, name: &str) -> Result<()> {
    // 路径安全：裸 join 无闸——读任意 `<target>/SKILL.md`
    //，且无 SKILL.md 时列任意目录文件清单。与 web detail/open_dir 同源同闸。
    nemesis_skills::types::validate_skill_identifier(name)
        .map_err(|e| anyhow::anyhow!("skill name '{}' 非法：{}", name, e))?;
    let skill_dir = skills_dir.join(name);
    if !skill_dir.exists() {
        println!("Skill '{}' not found.", name);
        return Ok(());
    }

    let skill_md = skill_dir.join("SKILL.md");
    if skill_md.exists() {
        let content = std::fs::read_to_string(&skill_md)?;
        println!("Skill: {}", name);
        println!("Path: {}", skill_dir.display());
        println!("{}", "=".repeat(60));
        println!("{}", content);
    } else {
        println!("Skill: {}", name);
        println!("Path: {}", skill_dir.display());
        println!("  (No SKILL.md found)");

        // List files in directory
        if let Ok(entries) = std::fs::read_dir(&skill_dir) {
            // read_dir 纪律同款（plugin trust-list 先例）：目录枚举序是平台
            // 实现细节，文件清单展示显式排序跨平台稳定。
            let mut files: Vec<_> = entries.filter_map(|e| e.ok()).collect();
            files.sort_by_key(|e| e.file_name());
            if !files.is_empty() {
                println!("  Files:");
                for f in &files {
                    println!("    {}", f.file_name().to_string_lossy());
                }
            }
        }
    }
    Ok(())
}

async fn cmd_cache_stats(skills_cfg: &std::path::Path) -> Result<()> {
    let config = load_registry_config(skills_cfg);

    println!("Search Cache Statistics:");
    println!("-------------------------");

    if !config.search_cache.enabled {
        println!("  Cache: disabled");
        println!(
            "  Enable in {} with search_cache.enabled = true",
            skills_cfg.display()
        );
        return Ok(());
    }

    println!("  Max size: {} entries", config.search_cache.max_size);
    println!("  TTL: {} seconds", config.search_cache.ttl_secs);

    // Show runtime cache stats from the file-based cache
    // 修复：此前多拼一层 workspace（得到
    // `<workspace>/workspace/skills/.cache`——无人写入的目录）。缓存目录
    // 唯一依据 = nemesis-path::resolve_skills_cache_dir_in_workspace。
    let cache_dir = nemesis_path::resolve_skills_cache_dir_in_workspace(
        skills_cfg.parent().unwrap().parent().unwrap(),
    );

    // Cache stats file for hit/miss tracking
    let stats_file = cache_dir.join(".stats.json");

    if cache_dir.exists() {
        let entries: Vec<_> = std::fs::read_dir(&cache_dir)?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name() != ".stats.json")
            .collect();
        let count = entries.len();
        let total_size: u64 = entries
            .iter()
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();

        // Read hit/miss stats
        let (hits, misses) = if stats_file.exists() {
            if let Ok(data) = std::fs::read_to_string(&stats_file) {
                let stats: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
                let h = stats.get("hits").and_then(|v| v.as_u64()).unwrap_or(0);
                let m = stats.get("misses").and_then(|v| v.as_u64()).unwrap_or(0);
                (h, m)
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        };

        let total_requests = hits + misses;
        let hit_rate = if total_requests > 0 {
            format!("{:.1}%", (hits as f64 / total_requests as f64) * 100.0)
        } else {
            "N/A".to_string()
        };

        println!(
            "  Entries:      {} / {}",
            count, config.search_cache.max_size
        );
        println!("  Memory Usage: ~{} bytes", total_size);
        println!("  Cache Hits:   {}", hits);
        println!("  Cache Misses: {}", misses);
        println!("  Hit Rate:     {}", hit_rate);

        // Performance rating（fill 档用 saturating_mul：BUG-20261107-025
        // 横向扫——max_size 是 config 来源 i64 无上界，`*80/*50` 溢出
        // debug panic（CLI 假死）；评级展示逻辑，饱和即诚实极端值。）
        let rating = if count == 0 {
            "No entries yet"
        } else if total_requests > 0 && hits as f64 / total_requests as f64 >= 0.8 {
            "Excellent"
        } else if total_requests > 0 && hits as f64 / total_requests as f64 >= 0.5 {
            "Good"
        } else if count >= config.search_cache.max_size.saturating_mul(80) / 100 {
            "Excellent (by fill)"
        } else if count >= config.search_cache.max_size.saturating_mul(50) / 100 {
            "Good (by fill)"
        } else {
            "Low"
        };
        println!("  Performance:  {}", rating);
    } else {
        println!("  Entries:      0 / {}", config.search_cache.max_size);
        println!("  Cache Hits:   0");
        println!("  Cache Misses: 0");
        println!("  Hit Rate:     N/A");
        println!("  Performance:  No entries yet");
    }
    Ok(())
}

async fn cmd_cache_clear(skills_cfg: &std::path::Path) -> Result<()> {
    // 修复：此前多拼一层 workspace（得到
    // `<workspace>/workspace/skills/.cache`——无人写入的目录）。缓存目录
    // 唯一依据 = nemesis-path::resolve_skills_cache_dir_in_workspace。
    let cache_dir = nemesis_path::resolve_skills_cache_dir_in_workspace(
        skills_cfg.parent().unwrap().parent().unwrap(),
    );

    if cache_dir.exists() {
        let count = std::fs::read_dir(&cache_dir)?
            .filter_map(|e| e.ok())
            .count();
        let total_size: u64 = std::fs::read_dir(&cache_dir)?
            .filter_map(|e| e.ok())
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();

        // 韧性删除：缓存目录可能刚被搜索管线写过，瞬时句柄单发会假失败。
        nemesis_utils::fsutil::remove_dir_all_retry(&cache_dir)?;
        println!("Search cache cleared.");
        println!("  Removed: {} entries (~{} bytes freed)", count, total_size);
    } else {
        println!("No cache directory found.");
    }
    Ok(())
}

fn cmd_source_list(skills_cfg: &std::path::Path) -> Result<()> {
    println!("📋 Skill Registries");
    println!("================");

    if !skills_cfg.exists() {
        println!("  No configuration file found.");
        println!("  Add a registry: nemesisbot skills source add <github-url>");
        return Ok(());
    }

    let config = load_registry_config(skills_cfg);
    let mut found_any = false;

    // Show GitHub sources (new format)
    for source in &config.github_sources {
        found_any = true;
        println!(
            "  {} - {} (branch: {}, type: {}, enabled: {})",
            source.name, source.repo, source.branch, source.index_type, source.enabled
        );
    }

    // Show legacy sources
    for source in &config.github_sources_legacy {
        found_any = true;
        println!(
            "  {} - {} (branch: {})",
            source.name, source.url, source.branch
        );
    }

    // Show ClawHub
    if config.clawhub.enabled {
        found_any = true;
        println!("  ClawHub - {} (enabled)", config.clawhub.base_url);
    }

    if !found_any {
        println!("  No registries configured.");
    }
    Ok(())
}

/// (同类横向, quality-hardening goal 冲刺) async 化：见
/// [`detect_skill_structure`] 注释——原同步实现内部 reqwest::blocking 在
/// run_command 的 runtime 上下文 drop 必 panic；现由 run() 的 block_in_place
/// 臂驱动，内部全异步 client（显式 30s 超时 = blocking 默认语义）。
/// GitHub 仓库验证 URL 构造单点（BUG-20261213-039）：full_repo 为
/// owner/repo 两段形态——percent_encode_path 保 `/` 结构逐段编码，
/// percent-encoding 过 nemesis_skills::url_enc 单一真相源
/// （BUG-20261113-162 同族 CLI 旁路）。
fn github_repo_api_url(full_repo: &str) -> String {
    format!(
        "https://api.github.com/repos/{}",
        nemesis_skills::url_enc::percent_encode_path(full_repo)
    )
}

async fn cmd_source_add(skills_cfg: &std::path::Path, url: &str) -> Result<()> {
    let (owner, repo) = parse_github_url(url)?;
    let full_repo = format!("{}/{}", owner, repo);

    println!("➕ Adding skill registry: {} ({})", repo, full_repo);

    // Verify repo exists via GitHub API (retry up to 3 times with 2s delay)
    let api_url = github_repo_api_url(&full_repo);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let max_retries = 3;
    let mut verified = false;

    for attempt in 1..=max_retries {
        match client
            .get(&api_url)
            .header("User-Agent", "nemesisbot")
            .send()
            .await
        {
            Ok(resp) => {
                if resp.status() == reqwest::StatusCode::NOT_FOUND {
                    // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
                    anyhow::bail!("Repository '{}' not found (404).", full_repo);
                } else if resp.status() == reqwest::StatusCode::FORBIDDEN {
                    println!(
                        "Warning: GitHub API rate limit hit. Proceeding without verification."
                    );
                    verified = true;
                    break;
                } else if resp.status().is_success() {
                    verified = true;
                    break;
                } else {
                    println!(
                        "Warning: Could not verify repository (status: {}).",
                        resp.status()
                    );
                    if attempt < max_retries {
                        println!(
                            "  Retrying in 2s... (attempt {}/{})",
                            attempt + 1,
                            max_retries
                        );
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        continue;
                    }
                }
            }
            Err(e) => {
                println!("Warning: Could not verify repository: {}.", e);
                if attempt < max_retries {
                    println!(
                        "  Retrying in 2s... (attempt {}/{})",
                        attempt + 1,
                        max_retries
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
            }
        }
    }

    if !verified {
        println!("Warning: Proceeding without repository verification.");
    }

    // Auto-detect skill structure
    let (index_type, skill_path_pattern, branch) = detect_skill_structure(&owner, &repo).await;
    println!(
        "  Detected structure: {} (pattern: {}, branch: {})",
        index_type, skill_path_pattern, branch
    );

    // Generate unique name
    let name = repo.clone();

    let mut config = load_registry_config(skills_cfg);

    // Check for duplicates
    if config.github_sources.iter().any(|s| s.name == name) {
        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
        anyhow::bail!("Registry source '{}' already exists.", name);
    }

    // Add new GitHub source with detected settings
    config
        .github_sources
        .push(nemesis_skills::types::GitHubSourceConfig {
            name: name.clone(),
            repo: full_repo.clone(),
            enabled: true,
            branch: branch.clone(),
            index_type: index_type.clone(),
            index_path: if index_type == "skills_json" {
                "skills.json".to_string()
            } else {
                String::new()
            },
            skill_path_pattern: skill_path_pattern.clone(),
            timeout_secs: 0,
            max_size: 0,
        });

    // Also add to legacy sources for backward compat
    config
        .github_sources_legacy
        .push(nemesis_skills::types::GithubSource {
            name: name.clone(),
            url: url.to_string(),
            branch: branch.clone(),
        });

    save_registry_config(skills_cfg, &config)?;
    println!(
        "✅ Registry '{}' added: {} (type: {}, pattern: {})",
        name, full_repo, index_type, skill_path_pattern
    );
    Ok(())
}

fn cmd_source_remove(skills_cfg: &std::path::Path, name: &str) -> Result<()> {
    println!("Removing registry: {}", name);

    let mut config = load_registry_config(skills_cfg);

    let before = config.github_sources.len();
    config.github_sources.retain(|s| s.name != name);
    let removed = config.github_sources.len() < before;

    config.github_sources_legacy.retain(|s| s.name != name);

    if removed {
        save_registry_config(skills_cfg, &config)?;
        println!("Registry removed.");
    } else {
        println!("Registry '{}' not found.", name);
    }
    Ok(())
}

/// BUG-20261205-057：steps 形态判定单一真相源（`steps:` YAML 键 ∥ `## `
/// 小节标题——权威模板全为小节形态）。
fn skill_has_steps(content: &str) -> bool {
    content
        .lines()
        .any(|l| l.trim().starts_with("steps:") || l.trim().starts_with("## "))
}

/// BUG-20261205-056：LintWarning → 单行人读形态（matched_text 超 100 字符
/// 截断）。
fn format_lint_warning(w: &nemesis_skills::lint::LintWarning) -> String {
    let line_part = w.line.map(|n| format!(" line {}", n)).unwrap_or_default();
    let file_part = w
        .file
        .as_deref()
        .map(|f| format!(" [file: {}]", f))
        .unwrap_or_default();
    let mut matched = w.matched_text.chars().take(100).collect::<String>();
    if w.matched_text.chars().count() > 100 {
        matched.push('…');
    }
    format!(
        "[{}/{}] {}{}{}: {} (matched: \"{}\")",
        w.severity, w.category, w.pattern_id, line_part, file_part, w.message, matched
    )
}

fn cmd_validate(path: &str) -> Result<()> {
    println!("Validating skill: {}", path);
    let skill_path = std::path::Path::new(path);
    if !skill_path.exists() {
        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
        anyhow::bail!("Path does not exist.");
    }
    let skill_md = if skill_path.is_dir() {
        skill_path.join("SKILL.md")
    } else {
        skill_path.to_path_buf()
    };
    if skill_md.exists() {
        println!("  SKILL.md: found");
        if let Ok(content) = std::fs::read_to_string(&skill_md) {
            let has_name = content
                .lines()
                .any(|l| l.trim().starts_with("name:") || l.trim().starts_with("# "));
            let has_description = content
                .lines()
                .any(|l| l.trim().starts_with("description:"));
            // BUG-20261205-057：steps 双形态（`steps:` YAML 键 ∥ `## ` 小节）——
            // 权威模板（workspace/skills/）全用 `## <Section>` 小节形态，旧单键
            // 检查对整个生态恒 false。
            let has_steps = skill_has_steps(&content);
            println!("  Has name: {}", has_name);
            println!("  Has description: {}", has_description);
            println!("  Has steps: {}", has_steps);

            // Run security check（path 为目录时 lint 整个可执行面，
            // 辅助.md / 脚本里的危险载荷也进诊断结论）
            let skill_name = skill_path.file_name().unwrap_or_default().to_string_lossy();
            let check = if skill_path.is_dir() {
                nemesis_skills::security_check::check_skill_security_dir(
                    skill_path,
                    &content,
                    &skill_name,
                    "",
                )
            } else {
                nemesis_skills::security_check::check_skill_security(&content, &skill_name, "")
            };
            if check.blocked {
                println!("  Security: BLOCKED ({})", check.block_reason);
            } else if !check.lint_result.warnings.is_empty() {
                println!(
                    "  Security: warnings found ({} issues)",
                    check.lint_result.warnings.len()
                );
                // BUG-20261205-056：逐条打印警告内容（severity/category/
                // pattern_id/line/file/message/matched_text），此前只报计数，
                // 八字段诊断全弃——CLI 面看不到任何一条警告长什么样。
                for w in &check.lint_result.warnings {
                    println!("    - {}", format_lint_warning(w));
                }
            } else {
                println!("  Security: OK");
            }
        }
    } else {
        println!("  SKILL.md: not found");
    }
    Ok(())
}

fn cmd_install_builtin(skills_dir: &std::path::Path, name: Option<&str>) -> Result<()> {
    let _ = std::fs::create_dir_all(skills_dir);
    let builtins = get_builtin_skills();

    let to_install: Vec<_> = if let Some(name) = name {
        builtins.into_iter().filter(|(n, _)| *n == name).collect()
    } else {
        builtins
    };

    if to_install.is_empty() {
        println!("Built-in skill '{}' not found.", name.unwrap_or(""));
        println!("Available: nemesisbot skills list-builtin");
        return Ok(());
    }

    for (skill_name, desc) in &to_install {
        let target = skills_dir.join(skill_name);
        if target.exists() {
            println!("  {} (already exists, skipping)", skill_name);
            continue;
        }
        std::fs::create_dir_all(&target)?;

        // BUG-20261205-057：生成物对齐权威形态（frontmatter name/description
        // + `## Steps` 小节）——旧形态（`# ` 标题 + 纯文本描述）被自家
        // validate 判 Has description/Has steps 双 false。
        let skill_md = format!(
            "---\nname: {name}\ndescription: {desc}\n---\n\n# {name}\n\n{desc}\n\n## Steps\n\n1. Follow the workflow defined in this skill\n",
            name = skill_name,
            desc = desc
        );
        std::fs::write(target.join("SKILL.md"), skill_md)?;
        println!("  {} installed", skill_name);
    }

    println!("Done. {} skill(s) processed.", to_install.len());
    Ok(())
}

fn cmd_list_builtin() -> Result<()> {
    println!("Built-in Skills");
    println!("===============");

    let builtins = get_builtin_skills();
    for (name, desc) in &builtins {
        println!("  {} - {}", name, desc);
    }
    println!();
    println!("Install all: nemesisbot skills install-builtin");
    println!("Install one: nemesisbot skills install-builtin <name>");
    Ok(())
}

/// (同类横向, quality-hardening goal 冲刺) async 化：理由同
/// [`cmd_source_add`]——blocking client 在 run_command 的 runtime 上下文
/// drop 必 panic；30s 超时语义保持不变。
async fn cmd_install_clawhub(
    skills_dir: &std::path::Path,
    skills_cfg: &std::path::Path,
    main_cfg: &std::path::Path,
    author: &str,
    skill_name: &str,
    output_name: Option<&str>,
    yes: bool,
) -> Result<()> {
    // 落盘名闸（历史语义保留）：漏斗按规范 slug 落位（skills/<skill>），
    // 自定义安装名与 slug 目录纪律冲突。敌意值（路径穿越等）仍在此处、
    // 任何配置读取/触网之前拒绝。
    if let Some(out) = output_name
        && out != skill_name
    {
        nemesis_skills::types::validate_skill_identifier(out)
            .map_err(|e| anyhow::anyhow!("output name '{out}' 非法：{e}"))?;
        anyhow::bail!(
            "统一漏斗按规范 slug 落位，不支持自定义安装名 '{out}'（将落在 skills/{skill_name}）；如需别名请安装后手动重命名目录"
        );
    }

    println!("Installing openclaw/skills skill via unified funnel: {author}/{skill_name}");
    println!(
        "  Note: This is a legacy command. Prefer 'nemesisbot skills install openclaw/{skill_name}'（同一漏斗）."
    );

    // 与 cmd_install 同源装配（2026-11-16 legacy 命令接入统一漏斗）：
    // 主配置 skills 安全策略 → CLI 审批闸 → registry 合流（含出厂源）。
    // 此前本命令 raw URL 下载后直接落盘，绕过扫描/验签/审批/lockfile 全部
    // 安全面——现代路径有全链防护而 legacy 零防护的漏斗旁路。
    let workspace = skills_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| skills_dir.to_path_buf());
    let mut installer =
        nemesis_skills::installer::SkillInstaller::new(&workspace.to_string_lossy());
    // 主配置 skills 安全策略：读失败拒绝（BUG-20261217-033，同 cmd_install）。
    apply_skills_policy(&mut installer, main_cfg)?;
    installer.set_install_gate(std::sync::Arc::new(CliInstallGate { yes }));
    let config = load_registry_config(skills_cfg);
    // 作者一致性预检只对 {author} 三层模式源有意义（两层源 download_path
    // 无 author 段，作者参数无从校验，诚实跳过）。
    let openclaw_three_layer = config
        .github_sources
        .iter()
        .any(|s| s.name == "openclaw" && s.skill_path_pattern.contains("{author}"));
    installer.set_registry_manager(nemesis_skills::registry::RegistryManager::from_config(
        config,
    ));

    // openclaw 源必须在配置（本命令的内容源就是 openclaw/skills 仓库）。
    // 未配置 = 诚实报错指路，不做任何绕漏斗的直连（旁路正是本次修复对象）。
    if !installer.has_registry("openclaw") {
        anyhow::bail!(
            "openclaw 源未配置，无法经统一漏斗安装：请 `nemesisbot skills add-source https://github.com/openclaw/skills`，或改用 `nemesisbot skills install openclaw/{skill_name}`"
        );
    }

    // 作者一致性预检：三层源安装期 slug 反查 author（BUG-20261111-066 机制，
    // 取树序首个命中作者）——同名 slug 多作者共存时防止静默装错人。
    // search 命中且作者段与请求不符 → 拒；未命中（网络抖动/确实不存在）不硬拒，
    // 交给漏斗安装给出终局诚实错误。
    if openclaw_three_layer {
        let grouped = installer
            .search_registries(skill_name, 10)
            .await
            .unwrap_or_default();
        let flat = nemesis_skills::installer::SkillInstaller::flatten_search_results(&grouped);
        if let Some(hit) = flat
            .iter()
            .find(|r| r.registry_name == "openclaw" && r.slug == skill_name)
            && let Some(actual) = download_path_author(&hit.download_path, skill_name)
            && actual != author
        {
            anyhow::bail!(
                "作者不符：openclaw 上 '{skill_name}' 位于作者 '{actual}' 下（请求 '{author}'）。如确要安装请用：nemesisbot skills install openclaw/{skill_name}"
            );
        }
    }

    println!("📥 Installing skill: openclaw/{skill_name}");
    let _ = std::fs::create_dir_all(skills_dir);
    match installer.install("openclaw", skill_name, "latest").await {
        Ok(result) => {
            println!("  ✅ Installed: {skill_name} v{}", result.version);
            println!(
                "  Location: {}",
                workspace.join("skills").join(skill_name).display()
            );
            if result.is_suspicious {
                println!("  ⚠ 内容有可疑特征（未拦截，已记录安全检查）");
            }
        }
        Err(e) => {
            // 单一内容源语义：本命令不做任何 fallback（含 GitHub 直装）——
            // openclaw 漏斗的失败原因（安全裁决/网络/不存在）就是终局诚实错误。
            println!("  ⛔ 安装失败（openclaw 漏斗，无回退）：{e}");
            anyhow::bail!("安装失败: {e}");
        }
    }
    Ok(())
}

/// 三层源 search 结果的 download_path（`<prefix><author>/<slug>/SKILL.md`）
/// 反推 author 段（作者一致性预检用）。
fn download_path_author(path: &str, slug: &str) -> Option<String> {
    let inner = path.strip_suffix(&format!("/{slug}/SKILL.md"))?;
    let author = inner.rsplit('/').next()?;
    (!author.is_empty()).then(|| author.to_string())
}

// ---------------------------------------------------------------------------
// Main dispatch
// ---------------------------------------------------------------------------

pub fn run(action: SkillsAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let workspace = common::workspace_path(&home);
    let skills_dir = workspace.join("skills");
    let skills_cfg = common::skills_config_path(&home);

    match action {
        SkillsAction::List => cmd_list(&skills_dir)?,
        SkillsAction::Search { query, limit } => {
            let q = query.as_deref().unwrap_or("");
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_search(&skills_cfg, q, limit))
            })?;
        }
        SkillsAction::Install { skill, yes } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_install(
                    &skills_dir,
                    &skills_cfg,
                    &common::config_path(&home),
                    &skill,
                    yes,
                ))
            })?;
        }
        SkillsAction::Verify { name } => cmd_verify(&workspace, name.as_deref())?,
        SkillsAction::Remove { name } => cmd_remove(&workspace, &name)?,
        SkillsAction::Source { action } => match action {
            SourceAction::List => cmd_source_list(&skills_cfg)?,
            // (同类横向, quality-hardening goal 冲刺) add 已 async
            // 化（内部异步 reqwest client），走同文件既有 block_in_place 桥。
            SourceAction::Add { url } => {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(cmd_source_add(&skills_cfg, &url))
                })?;
            }
            SourceAction::Remove { name } => cmd_source_remove(&skills_cfg, &name)?,
        },
        SkillsAction::AddSource { url } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_source_add(&skills_cfg, &url))
            })?;
        }
        SkillsAction::Validate { path } => cmd_validate(&path)?,
        SkillsAction::Show { name } => cmd_show(&skills_dir, &name)?,
        SkillsAction::Cache { action } => match action {
            CacheAction::Stats => {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(cmd_cache_stats(&skills_cfg))
                })?;
            }
            CacheAction::Clear => {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(cmd_cache_clear(&skills_cfg))
                })?;
            }
        },
        SkillsAction::InstallBuiltin { name } => cmd_install_builtin(&skills_dir, name.as_deref())?,
        SkillsAction::ListBuiltin => cmd_list_builtin()?,
        SkillsAction::InstallClawhub {
            author,
            skill_name,
            output_name,
            yes,
        } => {
            // async 桥接，同 block_in_place 既有模式。
            // 2026-11-16 接入统一漏斗：与 Install 同款参数面（skills_cfg/
            // main_cfg/yes），openclaw 漏斗 + 审批卡 + lockfile 全链生效。
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_install_clawhub(
                    &skills_dir,
                    &skills_cfg,
                    &common::config_path(&home),
                    &author,
                    &skill_name,
                    output_name.as_deref(),
                    yes,
                ))
            })?;
        }
        SkillsAction::Learn { source, name } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_learn(
                    &home,
                    &source,
                    name.as_deref(),
                ))
            })?;
        }
    }
    Ok(())
}

/// Learn from a source (directory/URL/conversation/notes) by running the agent
/// with the built-in `learn` skill, which distills the source into a SKILL.md
/// persisted via the `skill_manage` tool. The CLI entry only composes the
/// prompt and runs one agent turn; the agent does the sourcing and the write.
async fn cmd_learn(home: &std::path::Path, source: &str, name: Option<&str>) -> Result<()> {
    let cfg_path = common::config_path(home);
    if !cfg_path.exists() {
        anyhow::bail!(
            "Configuration not found: {}. Run 'nemesisbot onboard default' first.",
            cfg_path.display()
        );
    }
    let cfg = nemesis_config::load_config(&cfg_path)?;

    // ASM-05（横扫存量加固）：agent 手写装配已删除，统一走
    // agent_factory 工厂（run.rs 同范式；安全 8 层/estop/围栏随工厂生效，
    // 不再是安全旁路面）。
    nemesis_config::credentials::set_global_credentials_path(
        nemesis_config::credentials::credentials_path_for_home(home),
    );
    // vault：`vault:<alias>` 解析器同点注入。
    #[cfg(feature = "security")]
    crate::security::vault_runtime::install(home);
    // 主闸裁决已内聚（off 档批）：内部读 raw config.json。
    let security_plugin = crate::security::security_setup::build_security_plugin(home).await;
    // BUG-20261230-011：skills.enabled=false 时 learn 无技能面可用——诚实拒绝
    // 而非带着缺工具的 agent 起跑（漏斗闸对本入口会静默降级为无工具装配，
    // 与驱动提示词「via skills_info 读 learn 技能」直接矛盾）。
    if !nemesis_config::resolve_skills_enabled(&cfg) {
        anyhow::bail!(
            "Skills subsystem disabled (config.json: skills.enabled = false) — 'skills learn' unavailable"
        );
    }
    // BUG-20261216-022 横向同族修：`skills learn` 的驱动提示词明写
    // 「via skills_info 读 learn 技能」，但装配漏 skills_loader/registry =
    // 工具缺席（agent 只能即兴）。与 run/acp/mcp-serve 同源接线。
    let (skills_loader, skills_registry) = crate::agent_factory::maybe_skills_family(home, &cfg);
    let shared = std::sync::Arc::new(crate::agent_factory::SharedResources {
        home: home.to_path_buf(),
        // bot 资产锚定根（BUG-20261226-027）：跟随 workspace（CLI 装配
        // workspace 本就是 bot home，同值）。
        asset_workspace: common::workspace_path(home),
        workspace: common::workspace_path(home),
        config_store: std::sync::Arc::new(nemesis_config::ConfigStore::from_config(
            cfg.clone(),
            cfg_path,
        )),
        security_plugin,
        mcp_enabled: cfg.mcp.as_ref().map(|m| m.enabled).unwrap_or(false),
        mcp_config_path: common::mcp_config_path(home),
        skills_loader,
        skills_registry,
        ..Default::default()
    });
    let agent_loop = crate::agent_factory::build_agent_loop(&shared).map_err(|e| {
        anyhow::anyhow!(
            "Failed to initialize agent (configure an LLM with 'nemesisbot model add'): {}",
            e
        )
    })?;

    let name_hint = name
        .map(|n| format!(" Use '{}' as the skill name (hyphen-case).", n))
        .unwrap_or_default();
    let prompt = format!(
        "Use the 'learn' skill. Read it first via skills_info if you need the full authoring \
         standard. Distill the following source into a reusable SKILL.md and persist it with the \
         skill_manage tool (action=create, content=full SKILL.md incl. YAML frontmatter). Follow \
         the learn skill's standard exactly.{} Pick a sensible hyphen-case name if none is given. \
         Do not ask follow-up questions.\n\nSource:\n{}",
        name_hint, source
    );

    println!("Learning from source: {}", source);
    match agent_loop.process_direct(&prompt, "skills-learn").await {
        Ok(response) => {
            println!();
            println!("{}", response);
        }
        Err(e) => {
            anyhow::bail!("Agent error: {}", e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
