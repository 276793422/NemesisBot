//! Forge tools - agent tool definitions and Execute logic for the self-learning system.
//!
//! Defines tools that can be registered with the agent's tool registry.
//! 2026-11-06 单工具收编：8 个旧 `forge_*` 名（reflect / create / update /
//! list / evaluate / build_mcp / share / learning_status）合并为单个
//! `forge` 工具 + `action` 判别字段；executor 侧对旧名做 `forge_` 前缀
//! 归一（存量测试与调用方不迁移仍可用）。

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use nemesis_types::utils;

use crate::forge::Forge;
use crate::mcp_installer::MCPInstaller;

// ---------------------------------------------------------------------------
// Tool definition types
// ---------------------------------------------------------------------------

/// Tool definition for forge operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgeTool {
    /// Tool name.
    pub name: String,
    /// Tool description.
    pub description: String,
    /// Tool parameter schema (JSON Schema).
    pub parameters: serde_json::Value,
}

/// Result of executing a forge tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgeToolResult {
    /// Whether the execution succeeded.
    pub success: bool,
    /// Result content (markdown or error message).
    pub content: String,
}

impl ForgeToolResult {
    /// Create a successful result.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            success: true,
            content: content.into(),
        }
    }

    /// Create an error result.
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            success: false,
            content: message.into(),
        }
    }
}

/// Returns all forge tool definitions.
///
/// 2026-11-06 收编为单工具多 action 形态（用户拍板，对齐 board_issue /
/// skills_ops 哲学）：8 个 `forge_*` 工具名收成一个 `forge` 工具，
/// 子命令走 `action` 判别字段。`ForgeToolExecutor::execute` 同步做
/// `forge_` 前缀归一（旧名仍被接受——存量测试/调用点零迁移）。
pub fn forge_tool_definitions() -> Vec<ForgeTool> {
    vec![ForgeTool {
        name: "forge".into(),
        description: "Forge self-learning: reflect on experience, create/update/evaluate artifacts, build MCP servers, share reports, view learning status".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["reflect", "create", "update", "list", "evaluate", "build_mcp", "share", "learning_status"],
                    "description": "Sub-command: reflect=analyze experience; create=new artifact; update=edit artifact; list=list artifacts; evaluate=quality check; build_mcp=build/install/uninstall MCP; share=share reflection report; learning_status=view status",
                },
                "period": {"type": "string", "default": "today", "description": "reflect: Analysis period: today, week, all"},
                "focus": {"type": "string", "default": "all", "description": "reflect: Focus type: skill, script, mcp, all"},
                "type": {"type": "string", "enum": ["skill", "script", "mcp"], "description": "create: artifact kind; list: filter by kind (default all)"},
                "name": {"type": "string", "description": "create: artifact name"},
                "content": {"type": "string", "description": "create: artifact content; update: new content"},
                "description": {"type": "string", "description": "create: artifact description"},
                "test_cases": {"type": "array", "description": "create: Test cases (required for script/mcp types)"},
                "category": {"type": "string", "default": "utils", "description": "create: artifact category"},
                "language": {"type": "string", "default": "python", "description": "create: Language for MCP: python or go"},
                "id": {"type": "string", "description": "update/evaluate/build_mcp: artifact id"},
                "change_description": {"type": "string", "description": "update: change description"},
                "rollback_version": {"type": "string", "description": "update: Rollback to a specific version"},
                "status": {"type": "string", "description": "list: Filter by status: draft, active, deprecated"},
                "mode": {"type": "string", "enum": ["build", "install", "uninstall"], "default": "build", "description": "build_mcp: sub-mode"},
                "report_path": {"type": "string", "description": "share: reflection report path"},
            },
            "required": ["action"],
        }),
    }]
}

// ---------------------------------------------------------------------------
// Three-stage validation pipeline (matching Go's Static/Functional/Quality stages)
// ---------------------------------------------------------------------------

/// Result of a single static validation check.
#[derive(Debug, Clone)]
struct StaticCheck {
    name: String,
    passed: bool,
    detail: Option<String>,
}

/// Result of Stage 1: Static Validation.
#[derive(Debug, Clone)]
struct StaticValidationResult {
    passed: bool,
    checks: Vec<StaticCheck>,
}

/// Result of Stage 2: Functional Validation.
#[derive(Debug, Clone)]
struct FunctionalValidationResult {
    passed: bool,
    tests_run: u32,
    tests_passed: u32,
    errors: Vec<String>,
}

/// A single quality dimension score.
#[derive(Debug, Clone)]
struct QualityDimension {
    name: String,
    score: i32,
    max_score: i32,
    note: Option<String>,
}

/// Result of Stage 3: Quality Assessment.
#[derive(Debug, Clone)]
struct QualityAssessmentResult {
    score: i32,
    dimensions: Vec<QualityDimension>,
}

/// Stage 1: Static validation checks content structure, required sections, and syntax.
fn static_validation(content: &str, kind: &ArtifactKind) -> StaticValidationResult {
    let mut checks = Vec::new();
    let mut all_passed = true;

    // Check 1: Non-empty content
    let non_empty = !content.trim().is_empty();
    checks.push(StaticCheck {
        name: "Content non-empty".into(),
        passed: non_empty,
        detail: if non_empty {
            Some(format!("{} bytes", content.len()))
        } else {
            Some("Content is empty or whitespace-only".into())
        },
    });
    if !non_empty {
        all_passed = false;
    }

    // Check 2: Minimum content length
    let min_len = content.len() >= 50;
    checks.push(StaticCheck {
        name: "Minimum content length".into(),
        passed: min_len,
        detail: if min_len {
            Some(format!("{} bytes (>= 50 minimum)", content.len()))
        } else {
            Some(format!("{} bytes (< 50 minimum)", content.len()))
        },
    });
    if !min_len {
        all_passed = false;
    }

    // Check 3: Type-specific structure
    match kind {
        ArtifactKind::Skill => {
            // Skills should have markdown structure
            let has_sections = content.contains("## ") || content.contains("# ");
            checks.push(StaticCheck {
                name: "Skill has headings".into(),
                passed: has_sections,
                detail: if has_sections {
                    Some("Contains markdown headings".into())
                } else {
                    Some("Missing markdown headings".into())
                },
            });
            if !has_sections {
                all_passed = false;
            }

            let has_lists = content.contains("- ") || content.contains("* ");
            checks.push(StaticCheck {
                name: "Skill has list items".into(),
                passed: has_lists,
                detail: if has_lists {
                    Some("Contains list items".into())
                } else {
                    None
                },
            });
            // Lists are recommended but not required
        }
        ArtifactKind::Script => {
            // Scripts should have a shebang or main entry
            let has_shebang = content.starts_with("#!/");
            let has_entry = content.contains("def main")
                || content.contains("function main")
                || content.contains("func main");
            let has_valid_entry = has_shebang || has_entry;
            checks.push(StaticCheck {
                name: "Script has entry point".into(),
                passed: has_valid_entry,
                detail: if has_shebang {
                    Some("Has shebang line".into())
                } else if has_entry {
                    Some("Has main function".into())
                } else {
                    Some("No shebang or main function found".into())
                },
            });
            if !has_valid_entry {
                all_passed = false;
            }
        }
        ArtifactKind::Mcp => {
            // MCP servers should have server-related code
            let has_server = content.contains("Server")
                || content.contains("server")
                || content.contains("tool(")
                || content.contains("@tool");
            checks.push(StaticCheck {
                name: "MCP has server setup".into(),
                passed: has_server,
                detail: if has_server {
                    Some("Contains server initialization".into())
                } else {
                    Some("No server setup detected".into())
                },
            });
            if !has_server {
                all_passed = false;
            }

            let has_handler = content.contains("def ")
                || content.contains("func ")
                || content.contains("async def ");
            checks.push(StaticCheck {
                name: "MCP has handler functions".into(),
                passed: has_handler,
                detail: if has_handler {
                    Some("Contains handler functions".into())
                } else {
                    Some("No handler functions detected".into())
                },
            });
            if !has_handler {
                all_passed = false;
            }
        }
    }

    // Check 4: No syntax-level issues (basic checks)
    let line_count = content.lines().count();
    let has_reasonable_lines = line_count >= 3;
    checks.push(StaticCheck {
        name: "Reasonable line count".into(),
        passed: has_reasonable_lines,
        detail: Some(format!("{} lines", line_count)),
    });
    if !has_reasonable_lines {
        all_passed = false;
    }

    // Check 5: Security scan（F- 同类扫）——危险命令 +
    // 硬编码密钥拦在晋升闸前。本函数是 forge_evaluate 的 Stage 1，此前纯
    // 结构检查：手工编辑/历史落盘/未设闸时期写入的危险内容可 Draft→Active
    // 晋升为 agent 指令。规则与写盘闸同源（StaticValidator::security_errors）。
    let sec_errors = crate::validator::StaticValidator::new().security_errors(content);
    checks.push(StaticCheck {
        name: "Security scan".into(),
        passed: sec_errors.is_empty(),
        detail: if sec_errors.is_empty() {
            None
        } else {
            Some(sec_errors.join("; "))
        },
    });
    if !sec_errors.is_empty() {
        all_passed = false;
    }

    StaticValidationResult {
        passed: all_passed,
        checks,
    }
}

/// Stage 3: Quality assessment combining multiple dimensions.
fn quality_assessment(content: &str, kind: &ArtifactKind) -> QualityAssessmentResult {
    let mut dimensions = Vec::new();
    let mut total_score: i32 = 0;

    // Dimension 1: Content completeness (0-25)
    let completeness_score = {
        let mut s = 0i32;
        let len = content.len();
        if len > 500 {
            s += 10;
        } else if len > 200 {
            s += 5;
        }
        if content.lines().count() > 15 {
            s += 8;
        } else if content.lines().count() > 5 {
            s += 4;
        }
        match kind {
            ArtifactKind::Skill => {
                if content.contains("## ") {
                    s += 4;
                }
                if content.contains("- ") || content.contains("* ") {
                    s += 3;
                }
            }
            ArtifactKind::Script => {
                if content.contains("#!") {
                    s += 4;
                }
                if content.contains("echo ") || content.contains("print(") {
                    s += 3;
                }
            }
            ArtifactKind::Mcp => {
                if content.contains("Server") || content.contains("server") {
                    s += 4;
                }
                if content.contains("if __name__") || content.contains("func main") {
                    s += 3;
                }
            }
        }
        s.min(25)
    };
    dimensions.push(QualityDimension {
        name: "Content completeness".into(),
        score: completeness_score,
        max_score: 25,
        note: Some(format!(
            "{} bytes, {} lines",
            content.len(),
            content.lines().count()
        )),
    });
    total_score += completeness_score;

    // Dimension 2: Error handling (0-25)
    let error_handling_score = {
        let mut s = 0i32;
        if content.contains("error") || content.contains("Error") || content.contains("err") {
            s += 8;
        }
        if content.contains("try") || content.contains("catch") || content.contains("except") {
            s += 8;
        }
        if content.contains("handle") || content.contains("Handle") {
            s += 5;
        }
        if content.contains("return")
            && (content.contains("error") || content.contains("nil") || content.contains("None"))
        {
            s += 4;
        }
        s.min(25)
    };
    dimensions.push(QualityDimension {
        name: "Error handling".into(),
        score: error_handling_score,
        max_score: 25,
        note: if error_handling_score > 0 {
            Some("Has error handling patterns".into())
        } else {
            Some("No error handling detected".into())
        },
    });
    total_score += error_handling_score;

    // Dimension 3: Documentation (0-25)
    let documentation_score = {
        let mut s = 0i32;
        let comment_lines = content
            .lines()
            .filter(|l| {
                l.trim().starts_with('#')
                    || l.trim().starts_with("//")
                    || l.trim().starts_with("/*")
                    || l.trim().starts_with("* ")
                    || l.trim().starts_with("'''")
                    || l.trim().starts_with("\"\"\"")
            })
            .count();
        if comment_lines >= 3 {
            s += 10;
        } else if comment_lines >= 1 {
            s += 5;
        }
        if content.contains("README") || content.contains("Usage") || content.contains("usage") {
            s += 5;
        }
        if content.contains("description")
            || content.contains("Description")
            || content.contains("docstring")
        {
            s += 5;
        }
        if content.contains("```") {
            s += 5;
        }
        s.min(25)
    };
    dimensions.push(QualityDimension {
        name: "Documentation".into(),
        score: documentation_score,
        max_score: 25,
        note: None,
    });
    total_score += documentation_score;

    // Dimension 4: Code quality (0-25)
    let code_quality_score = {
        let mut s = 0i32;
        // Consistent indentation
        let spaces = content.lines().filter(|l| l.starts_with("  ")).count();
        let tabs = content.lines().filter(|l| l.starts_with('\t')).count();
        if spaces > 0 || tabs > 0 {
            s += 5;
        }

        // Function/method definitions
        let fn_count = content.matches("def ").count()
            + content.matches("func ").count()
            + content.matches("fn ").count();
        if fn_count > 0 {
            s += 8;
        }

        // Type hints or type annotations
        if content.contains(": str")
            || content.contains(": int")
            || content.contains("-> ")
            || content.contains(": String")
            || content.contains(": i32")
        {
            s += 7;
        }

        // Return statements
        if content.contains("return ") {
            s += 5;
        }

        s.min(25)
    };
    dimensions.push(QualityDimension {
        name: "Code quality".into(),
        score: code_quality_score,
        max_score: 25,
        note: None,
    });
    total_score += code_quality_score;

    QualityAssessmentResult {
        score: total_score.min(100),
        dimensions,
    }
}

// ---------------------------------------------------------------------------
// Tool Executor
// ---------------------------------------------------------------------------

/// Executes a forge tool by name, delegating to the Forge subsystems.
pub struct ForgeToolExecutor {
    forge: Arc<Forge>,
}

impl ForgeToolExecutor {
    /// Create a new executor backed by the given Forge instance.
    pub fn new(forge: Arc<Forge>) -> Self {
        Self { forge }
    }

    /// Execute a tool by name with the provided arguments.
    ///
    /// 名字归一（2026-11-06 单工具收编配套）：带 `forge_` 前缀的旧工具名
    /// 直接剥前缀映射到 action（存量测试/调用点零迁移）；合并后的裸名
    /// `forge` 从 args 的 `action` 判别字段取子命令。
    pub async fn execute(&self, tool_name: &str, args: &serde_json::Value) -> ForgeToolResult {
        let action = tool_name
            .strip_prefix("forge_")
            .unwrap_or_else(|| args["action"].as_str().unwrap_or(""));
        match action {
            "reflect" => self.execute_reflect(args).await,
            "create" => self.execute_create(args).await,
            "update" => self.execute_update(args).await,
            "list" => self.execute_list(args).await,
            "evaluate" => self.execute_evaluate(args).await,
            "build_mcp" => self.execute_build_mcp(args).await,
            "share" => self.execute_share(args).await,
            "learning_status" => self.execute_learning_status(args).await,
            _ => ForgeToolResult::err(format!(
                "Unknown forge tool: {} (action: {:?}; valid actions: reflect, create, update, list, evaluate, build_mcp, share, learning_status)",
                tool_name, action
            )),
        }
    }

    // -- forge_reflect ------------------------------------------------------

    async fn execute_reflect(&self, args: &serde_json::Value) -> ForgeToolResult {
        let period = args["period"].as_str().unwrap_or("today").to_string();
        let focus = args["focus"].as_str().unwrap_or("all").to_string();

        // 与调度反思循环同源读盘（BUG 批次 2026-11-14）：此前只读 collector
        // 内存——gateway 重启后内存清零而磁盘 experiences.jsonl 满载历史，
        // agent 调 reflect 得到静默空报告（同名 reflect 两个真相源）。现读
        // 盘（ExperienceStore::read_recent，与 forge.rs:217 调度循环同源）；
        // 读取失败或盘空但内存非空（持久化失败场景）回落内存并诚实注记，
        // 不谎报全量。
        let limit = self.forge.config().collection.max_experiences.max(1);
        let store =
            crate::experience_store::ExperienceStore::from_forge_dir(self.forge.forge_dir());
        let (experiences, mut output) = match store.read_recent(limit).await {
            Ok(exps) if !exps.is_empty() => (exps, String::new()),
            Ok(_) => {
                let mem = self.forge.collector().experiences();
                if mem.is_empty() {
                    return ForgeToolResult::ok(format!(
                        "## Reflection Report\n\n\
                         Period: {period} (label only — history is not filtered by period)\n\
                         Focus: {focus} (label only — history is not filtered by focus)\n\n\
                         No experiences recorded yet.\n"
                    ));
                }
                (
                    mem,
                    "> ⚠ Disk experience log is empty — showing in-memory records from this process only.\n\n"
                        .to_string(),
                )
            }
            Err(e) => (
                self.forge.collector().experiences(),
                format!(
                    "> ⚠ Failed to read disk experience log ({e}) — showing in-memory records from this process only.\n\n"
                ),
            ),
        };

        // Use the reflector to generate a reflection
        let reflector = crate::reflector::Reflector::new();
        let reflection = reflector.generate_reflection(&experiences);

        output.push_str("## Reflection Report\n\n");
        output.push_str(&format!(
            "Period: {period} (label only — history is not filtered by period)\n\
             Focus: {focus} (label only — history is not filtered by focus)\n\n"
        ));

        for insight in &reflection.insights {
            output.push_str(&format!("- {}\n", insight));
        }

        if !reflection.recommendations.is_empty() {
            output.push_str("\n### Recommendations\n\n");
            for rec in &reflection.recommendations {
                output.push_str(&format!("- {}\n", rec));
            }
        }

        ForgeToolResult::ok(output)
    }

    // -- forge_create -------------------------------------------------------

    async fn execute_create(&self, args: &serde_json::Value) -> ForgeToolResult {
        let artifact_type = args["type"].as_str().unwrap_or("").to_string();
        let name = args["name"].as_str().unwrap_or("").to_string();
        let content = args["content"].as_str().unwrap_or("").to_string();
        let description = args["description"].as_str().unwrap_or("").to_string();

        if artifact_type.is_empty() || name.is_empty() || content.is_empty() {
            return ForgeToolResult::err("type, name, content are required fields");
        }

        // Validate: scripts and MCP require test_cases
        if (artifact_type == "script" || artifact_type == "mcp")
            && args.get("test_cases").is_none_or(|v| v.is_null())
        {
            return ForgeToolResult::err(
                "Script and MCP types require test_cases. Provide test cases and retry.",
            );
        }

        // Validate artifact type
        match artifact_type.as_str() {
            "skill" | "script" | "mcp" => {}
            _ => {
                return ForgeToolResult::err(
                    "type must be 'skill', 'script', or 'mcp'".to_string(),
                );
            }
        }

        // Sanitize name（路径穿越修复）：旧实现只
        // `to_lowercase().replace(' ', "-")`——`../`、`..\`、`C:x` 全部透传，
        // 下游 `forge/skills/{name}`、`scripts/{category}/{name}`、
        // `mcp/{name}` 三处 join 全是可穿越写面（agent 可直接调本工具）。
        // 与 learning_engine 蒸馏名同一规则（slugify_skill_name 单一真相
        // 源）：折叠为安全 kebab 段，全非法名诚实报错。
        let name = crate::forge::slugify_skill_name(&name);
        if name.is_empty() {
            return ForgeToolResult::err(
                "name contains no usable characters after sanitization (need [a-z0-9_-])",
            );
        }

        // Windows 保留设备名闸（BUG-20261123-035）：slugify 对 "nul"/"con"
        // 等恒等放行，script 型工件裸名 FILE 写入（下方 forge/scripts/{name}
        // 段尾无扩展名）在 Windows 报成功而数据永不落盘 = 静默丢数据面；
        // skill/mcp 型目录创建响亮失败但错误信息 cryptic。与 web/CLI
        // test/optimize 同一判定统一拒绝。
        if let Err(msg) = crate::forge::valid_skill_dir_name(&name) {
            return ForgeToolResult::err(msg);
        }

        // Use shared CreateSkill method for skill type (matching Go's behavior:
        // t.forge.CreateSkill(ctx, name, content, description, nil))
        if artifact_type == "skill" {
            match self
                .forge
                .create_skill(&name, &content, &description, Vec::new())
            {
                Ok(artifact) => {
                    let status = format!("{:?}", artifact.status);
                    let mut validation_info = String::new();
                    if self.forge.config().validation.auto_validate {
                        validation_info
                            .push_str(&format!("\n- Auto-validation: enabled (status={})", status));
                    }
                    return ForgeToolResult::ok(format!(
                        "Forge artifact created:\n- Type: skill\n- Name: {}\n- Path: forge/skills/{}/SKILL.md\n- Status: {}\n- ID: {}{}",
                        name, name, status, artifact.id, validation_info
                    ));
                }
                Err(e) => {
                    return ForgeToolResult::err(format!("Failed to create skill: {}", e));
                }
            }
        }

        // Non-skill types: inline creation logic (script/mcp)
        use nemesis_types::forge::{Artifact, ArtifactKind, ArtifactStatus};

        let kind = match artifact_type.as_str() {
            "script" => ArtifactKind::Script,
            "mcp" => ArtifactKind::Mcp,
            _ => unreachable!(), // skill already handled above
        };

        // Security gate (F-): block dangerous commands / hardcoded secrets
        // BEFORE writing script/mcp content to disk.
        let sec_errors = crate::validator::StaticValidator::new().security_errors(&content);
        if !sec_errors.is_empty() {
            return ForgeToolResult::err(format!(
                "Content failed security validation: {}",
                sec_errors.join("; ")
            ));
        }

        let forge_dir = self.forge.workspace().join("forge");
        let artifact_path = match artifact_type.as_str() {
            "script" => {
                // category 同样是路径段（此前完全未消毒，`../` 可越出
                // scripts/ 目录），同一 slug 规则。
                let category =
                    crate::forge::slugify_skill_name(args["category"].as_str().unwrap_or("utils"));
                let category = if category.is_empty() {
                    "utils"
                } else {
                    &category
                };
                let category = category.to_string();
                // category 同为路径段（scripts/ 下目录），保留名同闸
                // （BUG-20261123-035 横向面）：目录创建响亮失败，但明确
                // 拒绝优先于 cryptic OS error。
                if let Err(msg) = crate::forge::valid_skill_dir_name(&category) {
                    return ForgeToolResult::err(msg);
                }
                forge_dir.join("scripts").join(category).join(&name)
            }
            "mcp" => {
                let language = args["language"].as_str().unwrap_or("python");
                let ext = if language == "go" { "go" } else { "py" };
                let entry = if language == "go" { "main" } else { "server" };
                forge_dir
                    .join("mcp")
                    .join(&name)
                    .join(format!("{}.{}", entry, ext))
            }
            _ => forge_dir.join(&name),
        };

        // Create directory and write content
        if let Some(parent) = artifact_path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        // BUG-20261218-013：工件主内容原子写——撕裂 = 损坏工件静默入册。
        if let Err(e) =
            nemesis_utils::write_file_atomic_async(&artifact_path, content.as_bytes(), 0o644).await
        {
            return ForgeToolResult::err(format!("Failed to write artifact file: {}", e));
        }

        // Generate MCP project structure files
        if artifact_type == "mcp" {
            let language = args["language"].as_str().unwrap_or("python");
            if let Some(mcp_dir) = artifact_path.parent() {
                // 脚手架文件写失败 WARN 留痕（横扫族 C 四轮，2026-11-06）：
                // test_cases.json 是用户显式传入的意图，静默丢失 = forge test
                // 永远「无 tests 诚实跳过」且无线索；README/requirements/go.mod
                // 装饰性但同面留痕。
                async fn write_scaffold(dir: &std::path::Path, file: &str, content: &str) {
                    let p = dir.join(file);
                    if let Err(e) = tokio::fs::write(&p, content).await {
                        tracing::warn!(
                            path = %p.display(),
                            error = %e,
                            "[forge_tools] scaffold write failed"
                        );
                    }
                }
                match language {
                    "python" => {
                        write_scaffold(mcp_dir, "requirements.txt", "mcp>=1.0.0\n").await;
                        let readme = format!(
                            "# {}\n\nForge-generated MCP server.\n\n## Usage\n\n```bash\nuv run server.py\n```\n",
                            name
                        );
                        write_scaffold(mcp_dir, "README.md", &readme).await;
                    }
                    "go" => {
                        let go_mod = format!("module forge-mcp-{}\n\ngo 1.21\n", name);
                        write_scaffold(mcp_dir, "go.mod", &go_mod).await;
                    }
                    _ => {}
                }
            }
        }

        // Write test cases if provided
        if let Some(test_cases) = args.get("test_cases")
            && !test_cases.is_null()
            && let Ok(test_data) = serde_json::to_string_pretty(test_cases)
            && let Some(parent) = artifact_path.parent()
        {
            let test_dir = parent.join("tests");
            let _ = tokio::fs::create_dir_all(&test_dir).await; // 尽力而为：缺目录由写失败 WARN 浮出
            if let Err(e) = tokio::fs::write(test_dir.join("test_cases.json"), test_data).await {
                tracing::warn!(
                    path = %test_dir.join("test_cases.json").display(),
                    error = %e,
                    "[forge_tools] test_cases.json write failed (forge test will skip honestly)"
                );
            }
        }

        // Register in registry
        let artifact = Artifact {
            id: format!("{}-{}", artifact_type, name),
            name: name.clone(),
            kind,
            version: "1.0".to_string(),
            status: ArtifactStatus::Draft,
            content: content.clone(),
            tool_signature: Vec::new(),
            created_at: chrono::Local::now().to_rfc3339(),
            updated_at: chrono::Local::now().to_rfc3339(),
            usage_count: 0,
            last_degraded_at: None,
            success_rate: 0.0,
            consecutive_observing_rounds: 0,
            deployed_at: None,
            last_efficacy: None,
        };

        let artifact_id = self.forge.registry().add(artifact);

        // Auto-validate if configured (run test runner as a basic pipeline)
        let mut validation_info = String::new();
        if self.forge.config().validation.auto_validate {
            let test_runner = crate::test_runner::TestRunner::new();
            let artifact = self.forge.registry().get(&artifact_id).unwrap();
            let result = test_runner.run_tests(&artifact);

            validation_info.push_str(&format!(
                "\n- Validation: Stage2={} (passed {}/{})",
                result.stage.passed, result.tests_passed, result.tests_run
            ));

            // Update status based on validation
            let new_status = if result.stage.passed {
                ArtifactStatus::Active
            } else {
                ArtifactStatus::Draft
            };
            self.forge.registry().update(&artifact_id, |a| {
                a.status = new_status;
            });
        }

        // Auto-register MCP to config.mcp.json if active (mirrors Go behavior)
        if artifact_type == "mcp" {
            let final_artifact = self.forge.registry().get(&artifact_id);
            if let Some(ref a) = final_artifact
                && matches!(a.status, nemesis_types::forge::ArtifactStatus::Active)
                && let Some(installer) = self.forge.mcp_installer()
            {
                let _mcp_dir = artifact_path.parent().unwrap_or(&artifact_path);
                let command = if args["language"].as_str() == Some("go") {
                    "go".to_string()
                } else {
                    "uv".to_string()
                };
                // `go run <file>` 和 `uv run <file>` share the same args;
                // the command itself (see above) carries the difference.
                // 复查：必须传**绝对路径**——此前传裸文件名，
                // MCP server 进程以 gateway 的 CWD 启动，`uv run server.py`
                // 只有在 CWD 恰好等于 mcp 目录时才能命中；与 execute_build_mcp
                // 安装臂（同文件下方，绝对路径）口径对齐。
                let cmd_args = vec![
                    "run".to_string(),
                    artifact_path.to_string_lossy().to_string(),
                ];
                match installer.install(&name, &command, cmd_args) {
                    Ok(()) => {
                        validation_info.push_str("\n- MCP auto-registered to config.mcp.json");
                    }
                    Err(e) => {
                        validation_info.push_str(&format!(
                            "\n- MCP registration failed: {} (please register manually)",
                            e
                        ));
                    }
                }
            }
        }

        // 诚实化：installer 未注入时 Active MCP 不会落 config.mcp.json。
        // 此前静默——create 报告「成功」而用户等一个不存在的注册。当前
        // init_mcp_installer 无生产接线点（gateway 不构造），该臂是常态
        // 而非异常，必须让调用方（LLM/用户）知道要手动注册。
        if artifact_type == "mcp"
            && self
                .forge
                .registry()
                .get(&artifact_id)
                .is_some_and(|a| matches!(a.status, nemesis_types::forge::ArtifactStatus::Active))
            && self.forge.mcp_installer().is_none()
        {
            validation_info.push_str(
                "\n- MCP auto-registration unavailable: no installer wired in this context (register manually in config.mcp.json)",
            );
        }

        // Determine final status
        let final_status = self
            .forge
            .registry()
            .get(&artifact_id)
            .map(|a| format!("{:?}", a.status))
            .unwrap_or_else(|| "draft".to_string());

        ForgeToolResult::ok(format!(
            "Forge artifact created:\n- Type: {}\n- Name: {}\n- Path: {}\n- Status: {}\n- ID: {}{}",
            artifact_type,
            name,
            artifact_path.display(),
            final_status,
            artifact_id,
            validation_info
        ))
    }

    // -- forge_update -------------------------------------------------------

    async fn execute_update(&self, args: &serde_json::Value) -> ForgeToolResult {
        let id = args["id"].as_str().unwrap_or("").to_string();
        let mut content = args["content"].as_str().unwrap_or("").to_string();
        let mut change_desc = args["change_description"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let rollback_version = args["rollback_version"].as_str().unwrap_or("").to_string();

        if id.is_empty() {
            return ForgeToolResult::err("id is required");
        }

        let artifact = match self.forge.registry().get(&id) {
            Some(a) => a,
            None => return ForgeToolResult::err(format!("Artifact {} does not exist", id)),
        };

        // Handle rollback
        if !rollback_version.is_empty() {
            let forge_dir = self.forge.workspace().join("forge");
            let artifact_path = resolve_artifact_path(&forge_dir, &artifact);
            match version::load_snapshot(&artifact_path, &rollback_version).await {
                Ok(snapshot) => {
                    content = snapshot;
                    change_desc = format!("Rollback to version {}", rollback_version);
                }
                Err(e) => {
                    return ForgeToolResult::err(format!("Failed to load version snapshot: {}", e));
                }
            }
        }

        if content.is_empty() {
            return ForgeToolResult::err("content or rollback_version is required");
        }

        // F- 安全闸（同类扫）：agent 可调的更新面在写盘前
        // 过 security_errors——content 直写 forge 文件且 Skill 类同步到活
        // workspace/skills/（agent 指令面），比 create 路径更需要闸。回滚
        // 快照同样过闸（快照可能出自未设闸时期的落盘内容）。
        let sec_errors = crate::validator::StaticValidator::new().security_errors(&content);
        if !sec_errors.is_empty() {
            return ForgeToolResult::err(format!(
                "security gate rejected update: {}",
                sec_errors.join("; ")
            ));
        }

        // Save version snapshot before updating（fail-closed，BUG 批次
        // 2026-11-14）：此前 `let _ = save_snapshot(...)` 把读/写失败全部
        // 吞掉——Windows AV/索引器瞬时句柄持有工件文件时，空 .bak 落盘且
        // 伪装成功，用户 rollback 会恢复出空内容（回滚链在本次更新后失
        // 守）。现快照失败即拒绝更新并诚实报因；NotFound = 盘上无旧内容
        // （新工件/历史已删），快照无意义，放行。
        let forge_dir = self.forge.workspace().join("forge");
        let artifact_path = resolve_artifact_path(&forge_dir, &artifact);
        if let Err(e) = version::save_snapshot(&artifact_path, &artifact.version).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return ForgeToolResult::err(format!(
                "update aborted: failed to snapshot current v{} before writing (rollback chain protection): {}",
                artifact.version, e
            ));
        }

        // Update file on disk
        // BUG-20261218-013：工件主内容原子写——快照护住旧版，正文撕裂仍
        // 是静默损坏（回滚链在用户察觉前失效）。
        if let Err(e) =
            nemesis_utils::write_file_atomic_async(&artifact_path, content.as_bytes(), 0o644).await
        {
            return ForgeToolResult::err(format!("Failed to update file: {}", e));
        }

        // Update registry
        let new_version = increment_version(&artifact.version);
        let _ = self.forge.registry().update(&id, |a| {
            a.version = new_version.clone();
            a.content = content.clone();
        });

        // Update skill copy if it's a skill type
        if artifact.kind == ArtifactKind::Skill {
            // 复查：目录段必须 slug——registry 可能装着
            // 历史污染名（`../x` 等；resolve_artifact_path 只护了
            // forge/ 主副本），这里拼 workspace/skills/ 同样是名字当路径段。
            // slugify 对合法 kebab 名恒等，对穿越序列消解。
            let skill_slug = crate::forge::slugify_skill_name(&artifact.name);
            if skill_slug.is_empty() {
                return ForgeToolResult::err(format!(
                    "Artifact {} has an unusable name (slugifies to empty); skill copy skipped",
                    id
                ));
            }
            let skills_dir = self
                .forge
                .workspace()
                .join("skills")
                .join(format!("{}-forge", skill_slug));
            // 副本失败 WARN 留痕不回滚：registry 内容已在上方更新、forge 主
            // 副本在，缺副本=skills 列表看不见新版（横扫族 C 四轮，2026-11-06）。
            // 原子落盘（BUG-20261123-007）：副本是 skills 列表消费的权威载荷，
            // 走家族唯一真相源（async 版委托 sync 单点）；失败 WARN 留痕
            // 不回滚语义不变。
            let copy_result: Result<(), String> = match tokio::fs::create_dir_all(&skills_dir).await
            {
                Ok(()) => {
                    nemesis_utils::file::write_file_atomic_async(
                        &skills_dir.join("SKILL.md"),
                        content.as_bytes(),
                        0o644,
                    )
                    .await
                }
                Err(e) => Err(e.to_string()),
            };
            if let Err(e) = copy_result {
                tracing::warn!(
                    path = %skills_dir.display(),
                    error = %e,
                    "[forge_tools] skill copy update failed (registry content updated)"
                );
            }
        }

        // Re-register MCP if active after update (mirrors Go behavior)
        if artifact.kind == ArtifactKind::Mcp {
            let updated = self.forge.registry().get(&id);
            if let Some(ref a) = updated
                && matches!(a.status, nemesis_types::forge::ArtifactStatus::Active)
            {
                match self.forge.mcp_installer() {
                    Some(installer) => {
                        // 同类收口（全文复查）：与 create 臂同
                        // 口径——绝对路径 + 按入口扩展名选 command（main.go →
                        // go，server.py → uv）+ 安装失败诚实 warn。此前传裸
                        // file_name（`uv run server.py` 只有 gateway CWD 恰好
                        // 等于 mcp 目录才命中）且 `let _ =` 吞掉写盘失败。
                        let command = if artifact_path
                            .extension()
                            .map(|e| e == "go")
                            .unwrap_or(false)
                        {
                            "go"
                        } else {
                            "uv"
                        };
                        let cmd_args = vec![
                            "run".to_string(),
                            artifact_path.to_string_lossy().to_string(),
                        ];
                        if let Err(e) = installer.install(&artifact.name, command, cmd_args) {
                            tracing::warn!(
                                "[Forge] MCP '{}' re-registration failed: {} (register manually)",
                                artifact.name,
                                e
                            );
                        }
                    }
                    // 诚实化：installer 未注入 = 热注册跳过，warn 不静默
                    //（与 create 侧「unavailable」注记同语义）。
                    None => tracing::warn!(
                        "[Forge] MCP '{}' is Active but no installer is wired; auto re-registration skipped",
                        artifact.name
                    ),
                }
            }
        }

        let rollback_info = if !rollback_version.is_empty() {
            format!(" (rolled back from {})", rollback_version)
        } else {
            String::new()
        };

        ForgeToolResult::ok(format!(
            "Artifact {} updated to version {}{}: {}",
            id, new_version, rollback_info, change_desc
        ))
    }

    // -- forge_list ---------------------------------------------------------

    async fn execute_list(&self, args: &serde_json::Value) -> ForgeToolResult {
        let artifact_type = args["type"].as_str().unwrap_or("all").to_string();
        let status_filter = args["status"].as_str().unwrap_or("").to_string();

        use nemesis_types::forge::{ArtifactKind, ArtifactStatus};

        let kind_filter = match artifact_type.as_str() {
            "skill" => Some(ArtifactKind::Skill),
            "script" => Some(ArtifactKind::Script),
            "mcp" => Some(ArtifactKind::Mcp),
            _ => None,
        };

        let mut artifacts = self.forge.registry().list(kind_filter, None);

        // Apply status filter
        if !status_filter.is_empty() {
            let target_status = match status_filter.as_str() {
                "draft" => ArtifactStatus::Draft,
                "active" => ArtifactStatus::Active,
                "deprecated" => ArtifactStatus::Archived,
                "testing" => ArtifactStatus::Observing,
                "observing" => ArtifactStatus::Observing,
                "degraded" => ArtifactStatus::Degraded,
                _ => {
                    return ForgeToolResult::err(format!(
                        "Unknown status filter: {}",
                        status_filter
                    ));
                }
            };
            artifacts.retain(|a| a.status == target_status);
        }

        if artifacts.is_empty() {
            return ForgeToolResult::ok("No Forge artifacts found");
        }

        let mut output = format!("Total {} Forge artifacts:\n\n", artifacts.len());
        output.push_str("| ID | Type | Name | Version | Status | Usage Count | Success Rate |\n");
        output.push_str("|-----|------|------|---------|--------|-------------|-------------|\n");
        for a in &artifacts {
            let sr = if a.usage_count > 0 {
                let total = a.usage_count + a.consecutive_observing_rounds as u64;
                format!("{:.0}%", a.usage_count as f64 / total.max(1) as f64 * 100.0)
            } else {
                "N/A".to_string()
            };
            output.push_str(&format!(
                "| {} | {:?} | {} | {} | {:?} | {} | {} |\n",
                a.id, a.kind, a.name, a.version, a.status, a.usage_count, sr
            ));
        }

        ForgeToolResult::ok(output)
    }

    // -- forge_evaluate -----------------------------------------------------

    async fn execute_evaluate(&self, args: &serde_json::Value) -> ForgeToolResult {
        let id = args["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() {
            return ForgeToolResult::err("id is required");
        }

        let artifact = match self.forge.registry().get(&id) {
            Some(a) => a,
            None => return ForgeToolResult::err(format!("Artifact {} does not exist", id)),
        };

        let old_status = format!("{:?}", artifact.status);

        // Try to read content from file first, fallback to stored content
        let forge_dir = self.forge.workspace().join("forge");
        let artifact_path = resolve_artifact_path(&forge_dir, &artifact);
        let file_content = tokio::fs::read_to_string(&artifact_path)
            .await
            .unwrap_or_else(|_| artifact.content.clone());

        // --- Stage 1: Static Validation ---
        let stage1 = static_validation(&file_content, &artifact.kind);

        // --- Stage 2: Functional Validation ---
        let test_runner = crate::test_runner::TestRunner::new();
        let mut eval_artifact = artifact.clone();
        eval_artifact.content = file_content.clone();
        let test_result = test_runner.run_tests(&eval_artifact);
        let stage2 = FunctionalValidationResult {
            passed: test_result.stage.passed,
            tests_run: test_result.tests_run,
            tests_passed: test_result.tests_passed,
            errors: test_result.stage.errors.clone(),
        };

        // --- Stage 3: Quality Assessment ---
        let stage3 = quality_assessment(&file_content, &artifact.kind);

        // Determine new status based on all three stages. Quality gate reads
        // `config.forge.json` `validation.min_quality_score` —
        // the pipeline path (create auto_validate / learning_engine) already
        // consumed the same key; the hardcoded 60 here made the config key
        // half-effective depending on which path evaluated the artifact.
        use nemesis_types::forge::ArtifactStatus;
        let min_score = self.forge.config().validation.min_quality_score;
        // Local quality_assessment scores in i32; clamp before comparing to
        // the u32 config threshold (same key consumed by pipeline::determine_status).
        let quality_ok = stage3.score.max(0) as u32 >= min_score;
        let new_status = if stage1.passed && stage2.passed && quality_ok {
            ArtifactStatus::Active
        } else if stage1.passed && stage2.passed {
            ArtifactStatus::Observing
        } else {
            // Stage 1 failed, or later stages failed: stay as Draft either way.
            ArtifactStatus::Draft
        };

        // Update registry with validation results
        self.forge.registry().update(&id, |a| {
            a.status = new_status;
        });

        // Format results
        let mut output = format!("## Forge Artifact Evaluation: {}\n\n", id);
        output.push_str(&format!(
            "**Status: {} -> {:?}**\n\n",
            old_status, new_status
        ));

        // Stage 1: Static validation
        output.push_str("### Stage 1: Static Validation\n");
        output.push_str(&format!(
            "- **{}**\n",
            if stage1.passed { "Passed" } else { "Failed" }
        ));
        for check in &stage1.checks {
            output.push_str(&format!(
                "  - {}: {}\n",
                check.name,
                if check.passed { "OK" } else { "FAIL" }
            ));
            if let Some(ref detail) = check.detail {
                output.push_str(&format!("    - {}\n", detail));
            }
        }

        // Stage 2: Functional validation
        output.push_str("\n### Stage 2: Functional Validation\n");
        if stage2.tests_run > 0 {
            output.push_str(&format!(
                "- **{}** ({}/{} tests passed)\n",
                if stage2.passed { "Passed" } else { "Failed" },
                stage2.tests_passed,
                stage2.tests_run
            ));
        } else {
            output.push_str("- Skipped (no tests available)\n");
        }
        for e in &stage2.errors {
            output.push_str(&format!("  - Error: {}\n", e));
        }

        // Stage 3: Quality assessment
        output.push_str("\n### Stage 3: Quality Assessment\n");
        output.push_str(&format!("- **Score: {}/100**\n", stage3.score));
        for dim in &stage3.dimensions {
            output.push_str(&format!(
                "  - {}: {}/{} {}\n",
                dim.name,
                dim.score,
                dim.max_score,
                if dim.score >= dim.max_score / 2 {
                    "(good)"
                } else {
                    "(needs improvement)"
                }
            ));
            if let Some(ref note) = dim.note {
                output.push_str(&format!("    - {}\n", note));
            }
        }

        output.push_str(&format!("\n**New status: {:?}**\n", new_status));

        ForgeToolResult::ok(output)
    }

    // -- forge_build_mcp ----------------------------------------------------

    async fn execute_build_mcp(&self, args: &serde_json::Value) -> ForgeToolResult {
        let id = args["id"].as_str().unwrap_or("").to_string();
        // 2026-11-06 单工具收编：`action` 让位给合并工具的 action 判别字段，
        // build_mcp 子模式改读 `mode`（旧 `forge_build_mcp` 独立工具时代该
        // 参数叫 action）。
        let action = args["mode"].as_str().unwrap_or("build").to_string();

        if id.is_empty() {
            return ForgeToolResult::err("id is required");
        }

        let artifact = match self.forge.registry().get(&id) {
            Some(a) => a,
            None => return ForgeToolResult::err(format!("Artifact {} does not exist", id)),
        };

        use nemesis_types::forge::ArtifactKind;
        if artifact.kind != ArtifactKind::Mcp {
            return ForgeToolResult::err(format!("Artifact {} is not an MCP type", id));
        }

        let forge_dir = self.forge.workspace().join("forge");
        let artifact_path = resolve_artifact_path(&forge_dir, &artifact);

        match action.as_str() {
            "build" => {
                // Read content from file
                let file_content = tokio::fs::read_to_string(&artifact_path)
                    .await
                    .unwrap_or_else(|_| artifact.content.clone());

                // F- 安全闸（BUG-20261129-047，家族同类扫漏网补齐）：build
                // 臂同样是 Draft→Active 晋升面——盘上内容可被手工编辑
                //（create 写盘闸只护当时的写入内容，事后编辑不经过工具面），
                // 此前 stage1 只查非空，危险内容（curl|bash/硬编码密钥）
                // 可经 build 晋升 Active，随后被 update 臂按 Active 自动
                // 重注册进 config.mcp.json。晋升前过 security_errors（与
                // evaluate Stage 1 同源），危险内容不晋升 + 输出诚实报因。
                let sec_errors =
                    crate::validator::StaticValidator::new().security_errors(&file_content);

                // Run validation pipeline
                let test_runner = crate::test_runner::TestRunner::new();
                let mut eval_artifact = artifact.clone();
                eval_artifact.content = file_content.clone();
                let result = test_runner.run_tests(&eval_artifact);

                let stage1_passed = !file_content.is_empty() && sec_errors.is_empty();
                let stage2_passed = result.stage.passed;

                use nemesis_types::forge::ArtifactStatus;
                let new_status = if stage1_passed && stage2_passed {
                    ArtifactStatus::Active
                } else {
                    ArtifactStatus::Draft
                };

                self.forge.registry().update(&id, |a| {
                    a.status = new_status;
                });

                let mut output = format!("MCP build validation: {}\n", id);
                output.push_str(&format!(
                    "Status: {:?} → {:?}\n",
                    artifact.status, new_status
                ));
                output.push_str(&format!(
                    "- Static validation: {}\n",
                    if stage1_passed { "passed" } else { "failed" }
                ));
                // 诚实报因：stage1 失败时区分是空内容还是安全闸拦截。
                if !sec_errors.is_empty() {
                    output.push_str(&format!("  - Security scan: {}\n", sec_errors.join("; ")));
                }
                output.push_str(&format!(
                    "- Functional validation: {} ({}/{} tests)\n",
                    if stage2_passed { "passed" } else { "failed" },
                    result.tests_passed,
                    result.tests_run
                ));

                ForgeToolResult::ok(output)
            }
            "install" => {
                // Register MCP to config.mcp.json — actually write the config.
                let mcp_dir = artifact_path
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| artifact_path.clone());

                // Determine the command and args for the MCP server entry
                let entry_name = format!("forge-{}", artifact.name);
                let (command, args_vec) = if mcp_dir.join("server.py").exists() {
                    (
                        "python".to_string(),
                        vec![mcp_dir.join("server.py").to_string_lossy().to_string()],
                    )
                } else if mcp_dir.join("main.go").exists() {
                    (
                        "go".to_string(),
                        vec![
                            "run".to_string(),
                            mcp_dir.join("main.go").to_string_lossy().to_string(),
                        ],
                    )
                } else {
                    (
                        "python".to_string(),
                        vec![artifact_path.to_string_lossy().to_string()],
                    )
                };

                // 单一真相源对齐：注册走 MCPInstaller（标准
                // `servers` 形状 + 写串行锁 + 更新保字段）。此前裸写
                // `mcpServers` map 形状——若文件已是标准 `servers` 数组形态，
                // 宽容解析只认 `servers` 键，这份注册整段隐形（装了等于没装）。
                let installer = MCPInstaller::new(self.forge.workspace());
                match installer.install(&entry_name, &command, args_vec.clone()) {
                    Ok(()) => ForgeToolResult::ok(format!(
                        "MCP server '{}' installed to config.mcp.json\n- Command: {}\n- Args: {:?}\n- Path: {}",
                        entry_name,
                        command,
                        args_vec,
                        installer.config_path().display()
                    )),
                    Err(e) => ForgeToolResult::err(format!("Failed to write MCP config: {}", e)),
                }
            }
            "uninstall" => {
                // Remove MCP from config.mcp.json（同走 MCPInstaller 统一定义）。
                let entry_name = format!("forge-{}", artifact.name);
                let installer = MCPInstaller::new(self.forge.workspace());

                if !installer.config_path().exists() {
                    return ForgeToolResult::ok(format!(
                        "MCP server '{}' was not installed (config.mcp.json does not exist)",
                        entry_name
                    ));
                }

                // 配置文件在但条目不在（含文件只有无 `servers` 键的顶层字段）：
                // 宽容解析得空表 → 按已卸载诚实回话。装载/写盘失败 loud 报错，
                // 不静默当成功。
                let was_installed = installer.is_installed(&entry_name);
                match installer.uninstall(&entry_name) {
                    Ok(()) if was_installed => ForgeToolResult::ok(format!(
                        "MCP server '{}' removed from config.mcp.json",
                        entry_name
                    )),
                    Ok(()) => ForgeToolResult::ok(format!(
                        "MCP server '{}' was not in config.mcp.json (already uninstalled)",
                        entry_name
                    )),
                    Err(e) => ForgeToolResult::err(format!("Failed to update MCP config: {}", e)),
                }
            }
            _ => ForgeToolResult::err(format!(
                "Unknown action: {} (supported: build, install, uninstall)",
                action
            )),
        }
    }

    // -- forge_share --------------------------------------------------------

    async fn execute_share(&self, args: &serde_json::Value) -> ForgeToolResult {
        // Check if bridge is configured
        match self.forge.bridge() {
            Some(bridge) => {
                let report_path = args["report_path"].as_str().unwrap_or("").to_string();

                // Find latest report if path is empty
                let report_path = if report_path.is_empty() {
                    match find_latest_report(self.forge.workspace()) {
                        Some(path) => path,
                        None => {
                            return ForgeToolResult::err(
                                "No reflection report found. Run forge (action=reflect) first.",
                            );
                        }
                    }
                } else {
                    // Validate report_path is within reflections directory
                    let reflections_dir = self.forge.workspace().join("forge").join("reflections");
                    let abs_path = PathBuf::from(&report_path);
                    // fail-open 修复：旧逻辑 `if let Ok(canonicalize)`
                    // 在路径不存在 / 表示差异（8.3 短名）时**整体跳过守卫**，
                    // reflections 目录外的任意路径都能流进 share 上报给集群
                    // 对端。canonicalize_for_compare 无条件解析（不存在路径借
                    // 最长存在祖先对齐表示），守卫恒生效。
                    let canonical = nemesis_path::paths::canonicalize_for_compare(&abs_path);
                    let refl_canonical =
                        nemesis_path::paths::canonicalize_for_compare(&reflections_dir);
                    if !canonical.starts_with(&refl_canonical) {
                        return ForgeToolResult::err(
                            "report_path must be within forge reflections directory",
                        );
                    }
                    report_path
                };

                let report = serde_json::json!({
                    "source": bridge.local_node_id(),
                    "report_path": report_path,
                    "timestamp": chrono::Local::now().to_rfc3339(),
                });

                match bridge.share_reflection(report).await {
                    Ok(count) => ForgeToolResult::ok(format!(
                        "Reflection report shared with {} peers",
                        count
                    )),
                    Err(e) => ForgeToolResult::err(format!("Share failed: {}", e)),
                }
            }
            None => ForgeToolResult::ok(
                "Forge cluster sharing is not enabled. Ensure cluster mode is on and bridge is configured.",
            ),
        }
    }

    // -- forge_learning_status ----------------------------------------------

    async fn execute_learning_status(&self, _args: &serde_json::Value) -> ForgeToolResult {
        let config = self.forge.config();

        // 运行时开关以 learning_enabled 旗标为准（BUG 批次 2026-11-14）：
        // config 是 Forge::new 时的冻结镜像——Dashboard/WSAPI learning.toggle
        // 双写磁盘+旗标后，学习循环按旗标走（forge.rs is_learning_enabled），
        // 此处若读 config 镜像会误报（开而报未开/关而报 Enabled）。
        if !self.forge.is_learning_enabled() {
            return ForgeToolResult::ok(
                "Forge closed-loop learning is not enabled. Toggle it on via the Dashboard Forge page (or config.forge.json learning.enabled + gateway restart).",
            );
        }

        let mut output = String::from("## Forge Closed-Loop Learning Status\n\n");
        output.push_str("- Learning engine: Enabled\n");
        output.push_str(&format!(
            "- Min pattern frequency: {}\n",
            config.learning.min_pattern_frequency
        ));

        // 学习对话状态（自学习铺路批次三）：二级闸 + 预算一行带出。
        output.push_str(&format!(
            "- Learn dialogue: {}（budget {} tokens/call）\n",
            if config.learn.enabled {
                "enabled"
            } else {
                "disabled"
            },
            config.learn.budget_tokens
        ));

        // Latest cycle info
        if let Some(le) = self.forge.learning_engine() {
            if let Some(cycle) = le.get_latest_cycle() {
                output.push_str("\n### Latest Learning Cycle\n");
                output.push_str(&format!("- ID: {}\n", cycle.id));
                output.push_str(&format!("- Started: {}\n", cycle.started_at));
                if let Some(ref completed) = cycle.completed_at {
                    output.push_str(&format!("- Completed: {}\n", completed));
                }
                output.push_str(&format!("- Patterns found: {}\n", cycle.patterns_found));
                output.push_str(&format!("- Actions taken: {}\n", cycle.actions_taken));
            } else {
                output.push_str("\nNo learning cycle recorded yet.\n");
            }
        }

        // Show active artifacts
        let artifacts = self.forge.registry().list(None, None);
        let active: Vec<_> = artifacts
            .iter()
            .filter(|a| {
                a.status == nemesis_types::forge::ArtifactStatus::Active
                    && !a.tool_signature.is_empty()
            })
            .collect();

        if !active.is_empty() {
            output.push_str(&format!(
                "\n### Active Learning Artifacts ({})\n\n",
                active.len()
            ));
            output.push_str("| ID | Name | Tool Signature | Usage Count | Success Rate |\n");
            output.push_str("|-----|------|----------------|-------------|-------------|\n");
            for a in &active {
                let sig = a.tool_signature.join("->");
                let truncated = utils::truncate(&sig, 30);
                let sr = if a.usage_count > 0 {
                    let total = a.usage_count + a.consecutive_observing_rounds as u64;
                    format!("{:.0}%", a.usage_count as f64 / total.max(1) as f64 * 100.0)
                } else {
                    "N/A".to_string()
                };
                output.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    a.id, a.name, truncated, a.usage_count, sr
                ));
            }
        }

        ForgeToolResult::ok(output)
    }
}

// ---------------------------------------------------------------------------
// Helper functions
// ---------------------------------------------------------------------------

use nemesis_types::forge::ArtifactKind;

/// Resolve the on-disk path for an artifact based on its type and name.
///
/// name 在使用点过统一 slug+占位规则（`forge::slug_or_placeholder`，单一
/// 真相源）——注册表是磁盘态数据，历史遗留的中毒名（旧 create 弱消毒时期
/// 写入的 `../x` 等）从这里流进 execute_update/evaluate/build_mcp 的读写
/// 路径仍可越出 forge 目录。合法名（slug 产物）经 slugify 后逐字节不变，
/// 零行为差异；空 slug = 纯符号中毒名，占位段把读路径诚实未命中、写路径
/// 关在 forge 子目录内。
fn resolve_artifact_path(
    forge_dir: &std::path::Path,
    artifact: &nemesis_types::forge::Artifact,
) -> PathBuf {
    let name = crate::forge::slug_or_placeholder(&artifact.name);
    match artifact.kind {
        ArtifactKind::Skill => forge_dir.join("skills").join(name).join("SKILL.md"),
        ArtifactKind::Script => resolve_script_path(forge_dir, &name),
        ArtifactKind::Mcp => {
            // Try both Python and Go entry points
            let mcp_dir = forge_dir.join("mcp").join(name);
            if mcp_dir.join("server.py").exists() {
                mcp_dir.join("server.py")
            } else if mcp_dir.join("main.go").exists() {
                mcp_dir.join("main.go")
            } else {
                mcp_dir.join("server.py")
            }
        }
    }
}

/// Script 类 artifact 的落盘路径解析。
///
/// create 落 `scripts/{category}/{name}`（category 段未进 Artifact 结构，
/// 无法精确还原），本函数此前恒返回扁平形态 `scripts/{name}`——update 把
/// 新内容写到 scripts/ 直下的错位新文件、原 category 文件永不更新，
/// registry.content 却更新正确（内存态「自愈」假象）；evaluate 读不到
/// 错位文件静默 fallback registry.content，漂移被掩盖。现在两级探测：
/// 扁平形态在场优先（历史扁平数据兼容），否则扫 `scripts/*/` 一层找
/// create 形态的同名文件（多命中按路径字典序取首个，read_dir 结果显式
/// 排序保证跨平台确定性），都无 → 扁平形态 fallback（update 的新建语义
/// 与磁盘空场景既有测试钉住的行为一致）。update/回滚走对路径后，
/// version 快照链（save_snapshot 以本路径为底读旧内容）随之恢复健康。
fn resolve_script_path(forge_dir: &std::path::Path, name: &str) -> PathBuf {
    let flat = forge_dir.join("scripts").join(name);
    if flat.is_file() {
        return flat;
    }
    let Ok(entries) = std::fs::read_dir(forge_dir.join("scripts")) else {
        return flat;
    };
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .map(|d| d.join(name))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.into_iter().next().unwrap_or(flat)
}

/// Find the latest reflection report in the workspace.
fn find_latest_report(workspace: &std::path::Path) -> Option<String> {
    let reflections_dir = workspace.join("forge").join("reflections");
    if !reflections_dir.exists() {
        return None;
    }

    let mut latest: Option<(std::time::SystemTime, String)> = None;
    if let Ok(entries) = std::fs::read_dir(&reflections_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            // BUG-20261204-035：链接条目跳过——.md 命名 junction 走
            // entry.metadata()（链接自身 mtime）曾赢 latest 被读进 forge 流。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if path.extension().map(|e| e == "md").unwrap_or(false)
                && let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
            {
                let is_newer = latest.as_ref().is_none_or(|(t, _)| modified > *t);
                if is_newer {
                    latest = Some((modified, path.to_string_lossy().to_string()));
                }
            }
        }
    }
    // Also check subdirectories
    if let Ok(entries) = std::fs::read_dir(&reflections_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            // BUG-20261204-035：链接条目跳过——junction 过 is_dir()（跟随）
            // 曾把界外 .md 路径选进 latest。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if path.is_dir()
                && let Ok(sub_entries) = std::fs::read_dir(&path)
            {
                for sub_entry in sub_entries.flatten() {
                    let sub_path = sub_entry.path();
                    if sub_path.extension().map(|e| e == "md").unwrap_or(false)
                        && let Ok(meta) = sub_entry.metadata()
                        && let Ok(modified) = meta.modified()
                    {
                        let is_newer = latest.as_ref().is_none_or(|(t, _)| modified > *t);
                        if is_newer {
                            latest = Some((modified, sub_path.to_string_lossy().to_string()));
                        }
                    }
                }
            }
        }
    }

    latest.map(|(_, p)| p)
}

/// Compute a heuristic quality score for an artifact.
/// Legacy heuristic quality scoring (retained for backward compatibility with existing tests).
#[allow(dead_code)]
fn compute_quality_score(content: &str, kind: &ArtifactKind) -> (i32, String) {
    let len = content.len();
    let mut notes = Vec::new();

    // Base score from content length
    let len_score = if len > 500 {
        25
    } else if len > 200 {
        15
    } else if len > 50 {
        5
    } else {
        0
    };

    // Structure score
    let mut struct_score = 0;
    match kind {
        ArtifactKind::Skill => {
            if content.contains("---") {
                struct_score += 15;
            }
            if content.contains("## ") {
                struct_score += 10;
            }
            if content.contains("- ") {
                struct_score += 5;
            }
        }
        ArtifactKind::Script => {
            if content.contains("#!/") {
                struct_score += 10;
            }
            if content.contains("echo ") || content.contains("test ") || content.contains("assert")
            {
                struct_score += 10;
            }
        }
        ArtifactKind::Mcp => {
            if content.contains("Server(") || content.contains("server") {
                struct_score += 10;
            }
            if content.contains("def ") || content.contains("func ") {
                struct_score += 10;
            }
        }
    }

    // Quality indicators
    let mut quality_score = 0;
    if content.contains("error") || content.contains("Error") || content.contains("handle") {
        quality_score += 5;
        notes.push("Has error handling".to_string());
    }
    if content.lines().count() > 10 {
        quality_score += 5;
    }

    let total = (len_score + struct_score + quality_score).min(100);
    if notes.is_empty() {
        notes.push(format!(
            "Content: {} bytes, {} lines",
            len,
            content.lines().count()
        ));
    }

    (total, notes.join("; "))
}

/// Increment a semver-like version string.
pub fn increment_version(version: &str) -> String {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() < 2 {
        return format!("{}.1", version);
    }
    let last_idx = parts.len() - 1;
    if let Ok(mut minor) = parts[last_idx].parse::<u32>() {
        minor += 1;
        let mut result_parts: Vec<String> =
            parts[..last_idx].iter().map(|s| s.to_string()).collect();
        result_parts.push(minor.to_string());
        result_parts.join(".")
    } else {
        format!("{}.1", version)
    }
}

/// Save a version snapshot of an artifact file (synchronous).
///
/// Creates a `.versions/` subdirectory under the artifact's parent directory
/// and copies the artifact content to `{version}.bak`.
pub fn save_version_snapshot(artifact_path: &str, version: &str) -> std::io::Result<()> {
    fence_version_segment(version)?;
    let path = std::path::Path::new(artifact_path);
    let versions_dir = path.parent().unwrap_or(path).join(".versions");
    std::fs::create_dir_all(&versions_dir)?;

    // 横扫族 C 五轮（2026-11-06）：读失败不再静默落空——空 .bak 伪装成
    // 有效备份，restore 会恢复出空文件（回滚点被毁）。读失败诚实上抛，
    // 由调用方决定处置；NotFound 也在内（工件不存在时快照无意义）。
    let content = std::fs::read_to_string(path)?;
    let snapshot_path = versions_dir.join(format!("{}.bak", version));
    // BUG-20261218-013：快照写原子化（撕裂 .bak = 回滚点被毁且伪装有效，
    // 读失败族 2026-11-14 修复的写侧半边）。
    nemesis_utils::write_file_atomic(&snapshot_path.to_string_lossy(), content.as_bytes(), 0o644)
        .map_err(std::io::Error::other)?;
    Ok(())
}

/// Load a version snapshot (synchronous).
///
/// Reads the snapshot content from `.versions/{version}.bak` under the
/// artifact's parent directory.
pub fn load_version_snapshot(artifact_path: &str, version: &str) -> std::io::Result<String> {
    fence_version_segment(version)?;
    let path = std::path::Path::new(artifact_path);
    let snapshot_path = path
        .parent()
        .unwrap_or(path)
        .join(".versions")
        .join(format!("{}.bak", version));
    std::fs::read_to_string(&snapshot_path)
}

/// version 段落盘/读盘前的单段围栏（P 轮复查补配）。
///
/// version 会拼成 `.versions/{version}.bak`（快照面）与
/// `{name}-{version}/`（export 面）的路径段：`rollback_version` 是 agent
/// 工具入参（LLM 可控，`../../x` 直接给 load 面 .bak 后缀的越界读原语），
/// `artifact.version` 来自磁盘态注册表（历史遗留毒版本经 increment_version
/// 原样携带分隔符向后续传播）。围栏复用跨入口统一定义
/// `forge::valid_skill_dir_name`（拒分隔符/盘符/`.`/`..`/Win32 尾点空格
/// 族；合法版本 "1.0"/"1.0.2"/"1.0-beta" 全通过，零行为差异）。
fn fence_version_segment(version: &str) -> std::io::Result<()> {
    if let Err(msg) = crate::forge::valid_skill_dir_name(version) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid version segment: {msg}"),
        ));
    }
    Ok(())
}

/// Version snapshot operations.
pub mod version {
    use std::path::Path;

    /// Save a version snapshot of an artifact file.
    pub async fn save_snapshot(artifact_path: &Path, version: &str) -> std::io::Result<()> {
        super::fence_version_segment(version)?;
        let versions_dir = artifact_path
            .parent()
            .unwrap_or(artifact_path)
            .join(".versions");
        tokio::fs::create_dir_all(&versions_dir).await?;

        // 横扫族 C 五轮（2026-11-06）回扫补漏（BUG 批次 2026-11-14）：同族
        // 修复此前落在零生产调用的同步孪生 `save_version_snapshot` 上，本
        // 异步版才是生产唯一实装——读失败 unwrap_or_default 会写空 .bak
        // 伪装成有效备份，restore 恢复出空文件（回滚点被毁，双重故障全被
        // 吞）。对齐同步孪生：读失败诚实上抛（NotFound 在内——工件不存在
        // 时快照无意义），由调用方决定处置。
        let content = tokio::fs::read_to_string(artifact_path).await?;
        let snapshot_path = versions_dir.join(format!("{}.bak", version));
        // BUG-20261218-013：快照写原子化（同同步孪生；撕裂 .bak 伪装有效
        // 备份）。
        nemesis_utils::write_file_atomic_async(&snapshot_path, content.as_bytes(), 0o644)
            .await
            .map_err(std::io::Error::other)?;
        Ok(())
    }

    /// Load a version snapshot.
    pub async fn load_snapshot(artifact_path: &Path, version: &str) -> std::io::Result<String> {
        super::fence_version_segment(version)?;
        let snapshot_path = artifact_path
            .parent()
            .unwrap_or(artifact_path)
            .join(".versions")
            .join(format!("{}.bak", version));
        tokio::fs::read_to_string(&snapshot_path).await
    }
}

#[cfg(test)]
mod tests;
