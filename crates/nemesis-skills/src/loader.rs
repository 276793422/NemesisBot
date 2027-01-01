//! Skill loader - scans directories and parses SKILL.md frontmatter.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use nemesis_types::error::{NemesisError, Result};
use regex::Regex;
use tracing::{debug, warn};

use crate::lint::SkillLinter;
use crate::types::SkillInfo;

const MAX_DESCRIPTION_LENGTH: usize = 1024;

/// SKILL.md 读取帽（BUG-20261229-007 整读族）：与 [`crate::lint::MAX_SURFACE_FILE_BYTES`]
/// 及 pipe_cap 家族帽（1 MiB）同值。技能元数据提取/load_skill 注入走
/// [`nemesis_utils::fsutil::read_text_capped`]（截尾保头 + 文末诚实标记）
/// ——SKILL.md 是 LLM 可写/可装内容，全文读回无帽 = 内存耗尽族。
const SKILL_MD_READ_CAP: usize = crate::lint::MAX_SURFACE_FILE_BYTES as usize;

/// Validates a skill name: alphanumeric with hyphens.
fn is_valid_name(name: &str) -> bool {
    // 形态规则单一真相源在 types::validate_skill_name_shape（安装面同源
    // 消费，BUG-20261201-166：两闸分裂 = 装上但永不可见的僵尸技能）。
    crate::types::validate_skill_name_shape(name).is_ok()
}

/// XML-escape special characters.
///
/// Mirrors Go `escapeXML`. Public for reuse by external callers.
pub fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Metadata extracted from a SKILL.md file's YAML/JSON frontmatter.
///
/// Mirrors the Go `SkillMetadata` struct from `module/skills/loader.go`.
#[derive(Debug, Clone)]
pub struct SkillMetadata {
    /// Skill name (from frontmatter or directory name).
    pub name: String,
    /// Skill description.
    pub description: String,
}

/// Extract the raw frontmatter string from SKILL.md content.
///
/// Returns the content between the opening `---` and closing `---` delimiters,
/// or an empty string if no frontmatter is found.
///
/// Supports Unix (`\n`), Windows (`\r\n`), and classic Mac (`\r`) line endings.
pub fn extract_frontmatter(content: &str) -> String {
    // BUG-20261109-036：`^` 锚定 haystack 开头，BOM（非 whitespace，trim
    // 不剥）前缀会让正则不命中 → 调用方误判「无 frontmatter」静默丢
    // description。入口剥 BOM（Windows 记事本保存形态）。
    let content = nemesis_utils::fsutil::strip_bom(content);
    let re = Regex::new(r"(?s)^---[\r\n]+(.*?)[\r\n]+---").unwrap();
    if let Some(captures) = re.captures(content)
        && let Some(m) = captures.get(1)
    {
        return m.as_str().to_string();
    }
    String::new()
}

/// Parse simple YAML key: value content into a HashMap.
///
/// Each line should be in the format `key: value`. Lines starting with `#`
/// are treated as comments and skipped. Values may be optionally quoted
/// with single or double quotes.
///
/// Normalizes line endings to handle `\n` (Unix), `\r\n` (Windows), and `\r` (classic Mac).
pub fn parse_simple_yaml(content: &str) -> std::collections::HashMap<String, String> {
    let mut result = std::collections::HashMap::new();

    // Normalize line endings
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");

    for line in normalized.split('\n') {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim().to_string();
            let value = value.trim().to_string();
            // Strip surrounding quotes if present
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(&value)
                .to_string();
            result.insert(key, value);
        }
    }

    result
}

/// Parse skill metadata from a SKILL.md file path.
///
/// Reads the file, extracts the frontmatter, and returns a `SkillMetadata`
/// with the name and description. If no frontmatter is found, the name
/// defaults to the parent directory name.
///
/// Mirrors the Go `getSkillMetadata()` method.
pub fn get_skill_metadata(skill_path: &Path) -> Option<SkillMetadata> {
    // BUG-20261229-007：整读族封顶（截尾保头，frontmatter 在头部不受影响）。
    let content = nemesis_utils::fsutil::read_text_capped(skill_path, SKILL_MD_READ_CAP).ok()?;

    let frontmatter = extract_frontmatter(&content);
    if frontmatter.is_empty() {
        // No frontmatter; use directory name
        let name = skill_path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        return Some(SkillMetadata {
            name,
            description: String::new(),
        });
    }

    // Try JSON first (for backward compatibility)
    #[derive(serde::Deserialize)]
    struct JsonMeta {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        description: Option<String>,
    }

    if let Ok(json_meta) = serde_json::from_str::<JsonMeta>(&frontmatter)
        && (json_meta.name.is_some() || json_meta.description.is_some())
    {
        return Some(SkillMetadata {
            name: json_meta.name.unwrap_or_default(),
            description: json_meta.description.unwrap_or_default(),
        });
    }

    // Fall back to simple YAML parsing
    let yaml_map = parse_simple_yaml(&frontmatter);
    Some(SkillMetadata {
        name: yaml_map.get("name").cloned().unwrap_or_default(),
        description: yaml_map.get("description").cloned().unwrap_or_default(),
    })
}

/// Loads skills from filesystem directories.
///
/// Supports three skill directories with priority:
/// 1. Workspace skills (project-level)
/// 2. Global skills (~/.nemesisbot/skills)
/// 3. Built-in skills
///
/// Higher-priority skills override lower-priority ones by name.
pub struct SkillsLoader {
    #[allow(dead_code)]
    workspace: PathBuf,
    workspace_skills: PathBuf,
    global_skills: PathBuf,
    builtin_skills: PathBuf,
    enable_security: bool,
    linter: Option<SkillLinter>,
    /// 禁用技能清单（#56 处置联动前置交付，2026-12-05）。在册名字从
    /// 供给面（list_skills / load_skill → 技能上下文注入与技能族工具）
    /// 过滤，load 返回 None = not-found 语义（诚实不存在，不暴露「被
    /// 禁用」状态差异）。持久化真相源 = config.json
    /// `agents.skills_disabled[]`（构造点播种 + 处置执行器追加）。
    disabled: parking_lot::RwLock<std::collections::HashSet<String>>,
}

impl SkillsLoader {
    /// Create a new SkillsLoader with three skill directories.
    pub fn new(workspace: &str, global_skills: &str, builtin_skills: &str) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            workspace_skills: PathBuf::from(workspace).join("skills"),
            global_skills: PathBuf::from(global_skills),
            builtin_skills: PathBuf::from(builtin_skills),
            enable_security: false,
            linter: None,
            disabled: parking_lot::RwLock::new(std::collections::HashSet::new()),
        }
    }

    /// Enable security scanning during skill listing.
    pub fn enable_security(&mut self) {
        self.enable_security = true;
        self.linter = Some(SkillLinter::new());
    }

    /// 播种禁用清单（#56 前置交付，gateway 装配期一次：config.json
    /// `agents.skills_disabled[]` → 内存态）。后续运行期增删走
    /// [`Self::set_disabled`]。
    pub fn seed_disabled(&self, names: &[String]) {
        let mut set = self.disabled.write();
        set.extend(names.iter().cloned());
    }

    /// 启停单个技能的禁用态（#56 disable_skill 动作写入点；恢复 =
    /// `false` 摘除）。
    pub fn set_disabled(&self, name: &str, disabled: bool) {
        let mut set = self.disabled.write();
        if disabled {
            set.insert(name.to_string());
        } else {
            set.remove(name);
        }
    }

    /// 当前禁用清单快照（WSAPI/投影用；顺序不保证，按名消费）。
    pub fn disabled_skills(&self) -> Vec<String> {
        let set = self.disabled.read();
        set.iter().cloned().collect()
    }

    /// Run security scanning on a skill's content.
    ///
    /// If security scanning is not enabled or no linter is configured,
    /// this is a no-op. Otherwise it lints the skill's executable surface
    /// (SKILL.md + all auxiliary.md + script forms under the skill
    /// directory) and updates the `SkillInfo` with the lint score and
    /// warning status. Falls back to single-file scanning when the path has
    /// no usable parent directory.
    ///
    /// Mirrors the Go `scanSkillSecurity()` method.
    pub fn scan_skill_security(&self, info: &mut SkillInfo, skill_file: &Path) {
        if !self.enable_security {
            return;
        }
        let Some(ref linter) = self.linter else {
            return;
        };
        let lint_result = match skill_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        {
            Some(dir) => linter.lint_dir(dir, &info.name),
            None => {
                // 裸单文件路径（无目录上下文）：回落单文件扫描；读失败/
                // 超帽保持历史语义（不评分，lint_score 留 None）。
                // BUG-20261229-007：对齐 lint_dir 的 MAX_SURFACE_FILE_BYTES
                // 帽——截尾扫描会漏掉尾部的警告 = 假满分，超限整跳。
                match skill_file.metadata() {
                    Ok(m) if m.len() > crate::lint::MAX_SURFACE_FILE_BYTES => return,
                    _ => {}
                }
                match std::fs::read_to_string(skill_file) {
                    Ok(content) => linter.lint(&content),
                    Err(_) => return,
                }
            }
        };
        info.lint_score = Some(lint_result.score);
        info.has_warnings = !lint_result.warnings.is_empty();
    }

    /// List all skills from workspace, global, and builtin directories.
    ///
    /// Workspace skills override global, which override builtin (by name).
    /// 禁用清单内的技能不出现（#56 disable_skill 供给面过滤）。
    pub fn list_skills(&self) -> Vec<SkillInfo> {
        let mut skills = Vec::new();
        let disabled = self.disabled.read().clone();

        // 1. Workspace skills (highest priority)
        self.scan_directory_into(
            &self.workspace_skills,
            "workspace",
            &mut skills,
            &HashSet::new(),
        );

        // 2. Global skills - skipped if already present in workspace
        let workspace_names: HashSet<String> = skills
            .iter()
            .filter(|s| s.source == "workspace")
            .map(|s| s.name.clone())
            .collect();
        self.scan_directory_into(&self.global_skills, "global", &mut skills, &workspace_names);

        // 3. Built-in skills - skipped if already present in workspace or global
        let existing_names: HashSet<String> = skills
            .iter()
            .filter(|s| s.source == "workspace" || s.source == "global")
            .map(|s| s.name.clone())
            .collect();
        self.scan_directory_into(
            &self.builtin_skills,
            "builtin",
            &mut skills,
            &existing_names,
        );

        // BUG-20261214-010：禁用过滤必须收口在三级扫描全部完成之后——只滤
        // workspace 臂会让 global/builtin 禁用技能漏进列表（load_skill 按名
        // 返回 None = 列表可见、加载 not-found 供给面自相矛盾）；收口在末尾
        // 还保证禁用的 workspace 条目继续占名遮蔽 global/builtin 同名条目
        // （名字键控禁用语义：同名三源同隐）。
        skills.retain(|s| !disabled.contains(&s.name));

        skills
    }

    /// Load a single skill's content by name, stripping frontmatter.
    ///
    /// Priority order: workspace -> global -> builtin.
    /// 禁用清单内的名字返回 None（= not-found 语义，#56 disable_skill
    /// 供给面过滤——不暴露「被禁用」状态差异）。
    pub fn load_skill(&self, name: &str) -> Option<String> {
        if self.disabled.read().contains(name) {
            return None;
        }
        // BUG-20261204-035：两级链接闸（技能目录 + SKILL.md 本体）——
        // read_to_string 跟随链接，界外全文曾直读进 LLM 注入。路径段
        // [a-z0-9_-] 等既有校验在 callers 侧，这里按链接面 fail-closed。
        let readable = |path: &Path| -> Option<String> {
            let dir_link = path
                .parent()
                .and_then(|p| std::fs::symlink_metadata(p).ok())
                .map(|m| m.is_symlink())
                .unwrap_or(true);
            let file_link = std::fs::symlink_metadata(path)
                .map(|m| m.is_symlink())
                .unwrap_or(true);
            if dir_link || file_link {
                return None;
            }
            // BUG-20261229-007：整读族封顶（截尾保头 + 文末标记）——全文进 LLM 注入。
            nemesis_utils::fsutil::read_text_capped(path, SKILL_MD_READ_CAP).ok()
        };

        // 1. Workspace
        let path = self.workspace_skills.join(name).join("SKILL.md");
        if let Some(content) = readable(&path) {
            return Some(Self::strip_frontmatter(&content));
        }

        // 2. Global
        let path = self.global_skills.join(name).join("SKILL.md");
        if let Some(content) = readable(&path) {
            return Some(Self::strip_frontmatter(&content));
        }

        // 3. Built-in
        let path = self.builtin_skills.join(name).join("SKILL.md");
        if let Some(content) = readable(&path) {
            return Some(Self::strip_frontmatter(&content));
        }

        None
    }

    /// Load multiple skills and format them as context for LLM injection.
    ///
    /// Returns a formatted string with skill contents separated by dividers.
    pub fn load_skills_for_context(&self, skill_names: &[String]) -> String {
        if skill_names.is_empty() {
            return String::new();
        }

        let parts: Vec<String> = skill_names
            .iter()
            .filter_map(|name| {
                self.load_skill(name)
                    .map(|content| format!("### Skill: {}\n\n{}", name, content))
            })
            .collect();

        parts.join("\n\n---\n\n")
    }

    /// Build an XML-formatted summary of all available skills.
    ///
    /// Output format:
    /// ```xml
    /// <skills>
    ///   <skill>
    ///     <name>...</name>
    ///     <description>...</description>
    ///     <location>...</location>
    ///     <source>...</source>
    ///   </skill>
    /// </skills>
    /// ```
    pub fn build_skills_summary(&self) -> String {
        let all_skills = self.list_skills();
        if all_skills.is_empty() {
            return String::new();
        }

        let mut lines = Vec::new();
        lines.push("<skills>".to_string());

        for s in &all_skills {
            let escaped_name = escape_xml(&s.name);
            let escaped_desc = escape_xml(&s.description);
            let escaped_path = escape_xml(&s.path);

            lines.push("  <skill>".to_string());
            lines.push(format!("    <name>{}</name>", escaped_name));
            lines.push(format!("    <description>{}</description>", escaped_desc));
            lines.push(format!("    <location>{}</location>", escaped_path));
            lines.push(format!("    <source>{}</source>", s.source));
            if self.enable_security && (s.lint_score.unwrap_or(0.0) > 0.0 || s.has_warnings) {
                lines.push(format!(
                    "    <security_score>{:.0}</security_score>",
                    s.lint_score.unwrap_or(0.0) * 100.0
                ));
            }
            lines.push("  </skill>".to_string());
        }

        lines.push("</skills>".to_string());
        lines.join("\n")
    }

    /// Scan a single skill directory for its SKILL.md file.
    fn scan_single_skill(&self, skill_dir: &Path) -> Result<SkillInfo> {
        let skill_md = skill_dir.join("SKILL.md");
        // BUG-20261229-007：整读族封顶（截尾保头，frontmatter 解析不受影响）。
        let content = nemesis_utils::fsutil::read_text_capped(&skill_md, SKILL_MD_READ_CAP)?;
        let dir_name = skill_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".to_string());

        let (frontmatter, _body) = Self::parse_frontmatter(&content);

        let name = frontmatter
            .get("name")
            .cloned()
            .unwrap_or_else(|| dir_name.clone());
        let description = frontmatter.get("description").cloned().unwrap_or_default();

        Ok(SkillInfo {
            name,
            path: skill_dir.to_string_lossy().to_string(),
            source: "local".to_string(),
            description,
            lint_score: None,
            has_warnings: false,
        })
    }

    /// Scan a directory for skills and add them to the skills list,
    /// skipping any names already in the `skip_names` set.
    fn scan_directory_into(
        &self,
        dir: &Path,
        source: &str,
        skills: &mut Vec<SkillInfo>,
        skip_names: &HashSet<String>,
    ) {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };

        // 级内输出按名字排序：read_dir 枚举序是平台实现细节（
        // NTFS 字典序 vs ext4 哈希序）——SkillsInfoTool 的 find 命中与注入 LLM
        // 的技能摘要顺序必须跨平台确定。只排序本级新增段，级间优先序保持。
        let batch_start = skills.len();

        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            let path = entry.path();

            // BUG-20261204-035：链接条目跳过——junction 过 is_dir()（跟随）
            // 曾把界外目录当技能，frontmatter 经 scan_single_skill 注入 LLM。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }

            if !path.is_dir() {
                continue;
            }

            let skill_md = path.join("SKILL.md");
            if !skill_md.exists() {
                debug!("Skipping directory without SKILL.md: {}", path.display());
                continue;
            }

            let mut info = match self.scan_single_skill(&path) {
                Ok(info) => info,
                Err(e) => {
                    warn!("Failed to load skill from {}: {}", path.display(), e);
                    continue;
                }
            };

            // Validate name
            if !is_valid_name(&info.name) {
                warn!("Invalid skill name from {}: {}", source, info.name);
                continue;
            }
            // 声明名与目录名等值校验——列表（本链路）信
            // frontmatter 声明名，而 load_skill（按名拼 `join(name)` 读目录）、
            // install/uninstall/lockfile/drift 与 Dashboard 列表全部以**目录名**
            // 为 slug 真相源。声明名 ≠ 目录名时列表展示的名字 load_skill 读不到
            // 内容（skills_info 显示 "(no content available)"）、uninstall 按列表
            // 名找不到目录。skip 对齐 is_valid_name 失败同形态。
            let dir_name = Path::new(&info.path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if info.name != dir_name {
                warn!(
                    "Skill name mismatch from {} (dir '{}'): frontmatter name '{}' != directory name — skipped",
                    source, dir_name, info.name
                );
                continue;
            }
            if info.description.is_empty() || info.description.len() > MAX_DESCRIPTION_LENGTH {
                warn!(
                    "Invalid skill description from {} (name: {})",
                    source, info.name
                );
                continue;
            }

            // Skip if already loaded from a higher-priority source
            if skip_names.contains(&info.name) {
                continue;
            }

            // Override source
            info.source = source.to_string();

            // Run security scan if enabled（走 scan_skill_security 的
            // 目录可执行面实现，此处不再内联单文件逻辑）.
            self.scan_skill_security(&mut info, &skill_md);

            debug!(
                "Loaded skill: {} from {} ({})",
                info.name, info.path, source
            );
            skills.push(info);
        }

        skills[batch_start..].sort_by(|a, b| a.name.cmp(&b.name));
    }

    /// Parse frontmatter from SKILL.md content.
    ///
    /// Expects content to optionally start with `---` delimiters. Supports two
    /// frontmatter formats:
    ///
    /// **YAML** (simple key: value):
    /// ```markdown
    /// ---
    /// name: My Skill
    /// description: Does things
    /// ---
    /// ```
    ///
    /// **JSON** (object with "name" and "description"):
    /// ```markdown
    /// ---
    /// {"name": "My Skill", "description": "Does things"}
    /// ---
    /// ```
    ///
    /// JSON frontmatter is tried first (for backward compatibility with the Go
    /// implementation), then falls back to simple YAML key: value parsing.
    ///
    /// Returns a map of key-value pairs and the remaining body text.
    fn parse_frontmatter(content: &str) -> (std::collections::HashMap<String, String>, String) {
        let mut map = std::collections::HashMap::new();
        // BUG-20261109-036：`trim_start` 不剥 BOM（非 whitespace），BOM
        // 前缀会让 `starts_with("---")` 误判「无 frontmatter」静默丢
        // name/description。入口剥 BOM（同 extract_frontmatter）。
        let trimmed = nemesis_utils::fsutil::strip_bom(content).trim_start();

        if !trimmed.starts_with("---") {
            return (map, content.to_string());
        }

        // Find the closing ---
        let after_first = &trimmed[3..];
        if let Some(end_idx) = after_first.find("---") {
            let frontmatter_str = after_first[..end_idx].trim();
            let body = after_first[end_idx + 3..].trim().to_string();

            // Try JSON first (for backward compatibility with Go version)
            if let Ok(json_map) = Self::parse_json_frontmatter(frontmatter_str) {
                return (json_map, body);
            }

            // Fall back to simple YAML parsing
            for line in frontmatter_str.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, value)) = line.split_once(':') {
                    let key = key.trim().to_string();
                    let value = value.trim().to_string();
                    // Strip surrounding quotes if present
                    let value = value
                        .strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                        .unwrap_or(&value)
                        .to_string();
                    map.insert(key, value);
                }
            }

            return (map, body);
        }

        (map, content.to_string())
    }

    /// Attempt to parse frontmatter as JSON.
    ///
    /// Returns `Ok(map)` if the frontmatter is valid JSON with "name" and/or
    /// "description" fields, or `Err` if parsing fails (not valid JSON or
    /// neither field present).
    fn parse_json_frontmatter(
        frontmatter: &str,
    ) -> std::result::Result<std::collections::HashMap<String, String>, ()> {
        #[derive(serde::Deserialize)]
        struct JsonFrontmatter {
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            description: Option<String>,
        }

        let parsed: JsonFrontmatter = serde_json::from_str(frontmatter).map_err(|_| ())?;

        // Only use JSON result if at least one field was present
        if parsed.name.is_none() && parsed.description.is_none() {
            return Err(());
        }

        let mut map = std::collections::HashMap::new();
        if let Some(name) = parsed.name {
            map.insert("name".to_string(), name);
        }
        if let Some(description) = parsed.description {
            map.insert("description".to_string(), description);
        }
        Ok(map)
    }

    /// Strip frontmatter from SKILL.md content, returning only the body.
    fn strip_frontmatter(content: &str) -> String {
        // BUG-20261109-036：同 extract_frontmatter——BOM 前缀让 `^---` 正则
        // 失配，围栏剥不掉，load_skill 返回的正文带着 BOM+frontmatter 注入
        // agent 上下文（提示污染）。与 extract 同入口剥 BOM，两者判定一致。
        let content = nemesis_utils::fsutil::strip_bom(content);
        let re = Regex::new(r"(?s)^---[\r\n]+(.*?)[\r\n]+---[\r\n]*").unwrap();
        re.replace_all(content, "").to_string()
    }

    /// Scans the given root directory for skill directories.
    ///
    /// Each skill is expected to be a subdirectory containing a `SKILL.md` file.
    /// The frontmatter of `SKILL.md` is parsed for `name` and `description` fields.
    /// If frontmatter is absent, the directory name is used as the skill name.
    pub fn scan_directory(root: &Path) -> Result<Vec<SkillInfo>> {
        if !root.exists() {
            return Err(NemesisError::Config(format!(
                "Skills directory does not exist: {}",
                root.display()
            )));
        }

        if !root.is_dir() {
            return Err(NemesisError::Config(format!(
                "Path is not a directory: {}",
                root.display()
            )));
        }

        let mut skills = Vec::new();

        let entries = std::fs::read_dir(root).map_err(|e| {
            NemesisError::Config(format!(
                "Failed to read directory {}: {}",
                root.display(),
                e
            ))
        })?;

        for entry in entries {
            let entry = entry.map_err(NemesisError::Io)?;
            let path = entry.path();

            // BUG-20261204-035：链接条目跳过（static 扫描面同族——安装校验
            // 链路同样不得把界外目录当技能）。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }

            if !path.is_dir() {
                continue;
            }

            let skill_md = path.join("SKILL.md");
            if !skill_md.exists() {
                debug!("Skipping directory without SKILL.md: {}", path.display());
                continue;
            }

            match Self::scan_single_skill_static(&path, &skill_md) {
                Ok(skill) => {
                    debug!("Loaded skill: {} from {}", skill.name, skill.path);
                    skills.push(skill);
                }
                Err(e) => {
                    warn!("Failed to load skill from {}: {}", path.display(), e);
                }
            }
        }

        Ok(skills)
    }

    /// Static helper to load a single skill (no &self needed).
    fn scan_single_skill_static(skill_dir: &Path, skill_md: &Path) -> Result<SkillInfo> {
        // BUG-20270102-002：整读族封顶（BUG-20261229-007 横向漏点——成员版 :429 同形态已帽）。
        let content = nemesis_utils::fsutil::read_text_capped(skill_md, SKILL_MD_READ_CAP)?;
        let dir_name = skill_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".to_string());

        let (frontmatter, _body) = Self::parse_frontmatter(&content);

        let name = frontmatter.get("name").cloned().unwrap_or(dir_name.clone());
        let description = frontmatter.get("description").cloned().unwrap_or_default();

        Ok(SkillInfo {
            name,
            path: skill_dir.to_string_lossy().to_string(),
            source: "local".to_string(),
            description,
            lint_score: None,
            has_warnings: false,
        })
    }
}

#[cfg(test)]
mod tests;
