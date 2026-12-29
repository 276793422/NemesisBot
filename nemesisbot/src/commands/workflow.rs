//! Workflow command - manage DAG workflows.
//!
//! Uses nemesis_workflow crate for parsing, validation, and execution.

use crate::common;
use anyhow::Result;

#[derive(clap::Subcommand)]
pub enum WorkflowAction {
    /// List workflows
    List,
    /// Run a workflow
    Run {
        /// Workflow ID or name
        name: String,
        /// Input parameters as positional key=value pairs
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        input: Vec<String>,
    },
    /// Show workflow status
    Status {
        /// Execution ID (omit for recent executions)
        id: Option<String>,
    },
    /// Manage workflow templates
    Template {
        #[command(subcommand)]
        action: Option<TemplateAction>,
    },
    /// Validate a workflow definition
    Validate {
        /// Path to workflow file (YAML or JSON)
        path: String,
    },
}

#[derive(clap::Subcommand)]
pub enum TemplateAction {
    /// List available templates
    List,
    /// Show template details
    Show {
        /// Template name
        name: String,
    },
    /// Create from template
    Create {
        /// Template name
        template: String,
        #[arg(long)]
        output: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse positional key=value arguments into a HashMap.
/// If an argument has no '=', it's stored under key "input" (only first such arg).
fn parse_positional_input(args: &[String]) -> std::collections::HashMap<String, serde_json::Value> {
    let mut map = std::collections::HashMap::new();
    let mut used_input_key = false;
    for arg in args {
        if let Some((key, value)) = arg.split_once('=') {
            let key = key.trim().to_string();
            let value = value.trim().to_string();
            let v = if value == "true" {
                serde_json::Value::Bool(true)
            } else if value == "false" {
                serde_json::Value::Bool(false)
            } else if let Ok(n) = value.parse::<i64>() {
                serde_json::Value::Number(n.into())
            } else if let Ok(n) = value.parse::<f64>() {
                serde_json::from_str(&format!("{}", n)).unwrap_or(serde_json::Value::String(value))
            } else {
                serde_json::Value::String(value)
            };
            map.insert(key, v);
        } else if !used_input_key {
            map.insert("input".to_string(), serde_json::Value::String(arg.clone()));
            used_input_key = true;
        }
    }
    map
}

/// Recursively scan workspace for workflow files (.yaml/.yml/.json), skipping "executions/" dir.
fn scan_workflow_files(workflow_dir: &std::path::Path) -> Vec<(String, std::path::PathBuf)> {
    let mut files = Vec::new();
    if !workflow_dir.exists() {
        return files;
    }

    fn scan_recursive(dir: &std::path::Path, files: &mut Vec<(String, std::path::PathBuf)>) {
        let extensions = [".yaml", ".yml", ".json"];
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                // 目录链接环守卫（BUG-20261110-059 同源家族，BUG-20261116-024
                // 横扫补漏）：DirEntry::file_type() 不穿越链接，Path::is_dir()
                // 跟随链接——环下同子树以 loop/loop/... 假路径重复枚举直到
                // OS 路径上限。跳过目录链接；普通 symlink 文件照常列出。
                if entry
                    .file_type()
                    .map(|t| t.is_symlink() && path.is_dir())
                    .unwrap_or(false)
                {
                    continue;
                }
                if path.is_dir() {
                    // Skip executions directory
                    let dir_name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    if dir_name != "executions" {
                        scan_recursive(&path, files);
                    }
                } else {
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    if extensions.iter().any(|ext| name.ends_with(ext)) {
                        let display_name = name
                            .trim_end_matches(".yaml")
                            .trim_end_matches(".yml")
                            .trim_end_matches(".json")
                            .to_string();
                        files.push((display_name, path));
                    }
                }
            }
        }
    }

    scan_recursive(workflow_dir, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

/// A parsed template: (name, description, definition JSON).
type Template = (String, String, serde_json::Value);

/// Search for template files on disk and return them.
///
/// Looks in two locations:
/// 1. `exe_dir/templates/` - bundled templates shipped with the binary
/// 2. `<home>/workspace/workflow/templates/` - user-defined templates
///
/// Files must be YAML (.yaml/.yml) or JSON (.json) and parse into a Workflow
/// definition matching the nemesis_workflow crate's format.
///
/// （BUG-20261126-085）home 由调用方显式传入（run() 里按 `--local` 解析一次）——
/// 此前硬编码 `resolve_home(false)`，`--local` 实例的模板发现被静默指到默认
/// home（本地模板不可见 / 列出别的实例的模板）。
fn load_templates_from_disk(home: &std::path::Path) -> Vec<Template> {
    let mut templates = Vec::new();
    let mut seen_names = std::collections::HashSet::new();

    let search_dirs = {
        let mut dirs = Vec::new();

        // exe_dir/templates/
        if let Ok(exe_path) = std::env::current_exe()
            && let Some(exe_dir) = exe_path.parent()
        {
            dirs.push(exe_dir.join("templates"));
        }

        // <home>/workspace/workflow/templates/
        dirs.push(
            common::workspace_path(home)
                .join("workflow")
                .join("templates"),
        );

        dirs
    };

    for search_dir in &search_dirs {
        if !search_dir.exists() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(search_dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }

                let ext = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_string())
                    .unwrap_or_default();
                if ext != "yaml" && ext != "yml" && ext != "json" {
                    continue;
                }

                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();

                if name.is_empty() || seen_names.contains(&name) {
                    continue;
                }

                // Try to parse the file as a Workflow
                match nemesis_workflow::parser::parse_file(&path) {
                    Ok(wf) => {
                        seen_names.insert(name.clone());
                        let desc = wf.description.clone();
                        let definition =
                            serde_json::to_value(&wf).unwrap_or(serde_json::Value::Null);
                        templates.push((name, desc, definition));
                    }
                    Err(e) => {
                        eprintln!(
                            "  Warning: Failed to parse template {}: {}",
                            path.display(),
                            e
                        );
                    }
                }
            }
        }
    }

    templates.sort_by(|a, b| a.0.cmp(&b.0));
    templates
}

/// Get the hardcoded default template definitions (fallback when no disk templates found).
fn get_default_templates() -> Vec<Template> {
    vec![
        (
            "researcher".to_string(),
            "Research and summarize a topic".to_string(),
            serde_json::json!({
                "name": "researcher",
                "description": "Research and summarize a topic",
                "version": "1.0.0",
                "nodes": [
                    {"id": "search", "node_type": "tool", "config": {"tool_name": "web_search"}, "depends_on": []},
                    {"id": "analyze", "node_type": "llm", "config": {"prompt": "Analyze and summarize the research findings"}, "depends_on": ["search"]},
                    {"id": "report", "node_type": "tool", "config": {"tool_name": "file_write"}, "depends_on": ["analyze"]}
                ],
                "edges": [
                    {"from_node": "search", "to_node": "analyze"},
                    {"from_node": "analyze", "to_node": "report"}
                ]
            }),
        ),
        (
            "coder".to_string(),
            "Code generation with review".to_string(),
            serde_json::json!({
                "name": "coder",
                "description": "Code generation with review",
                "version": "1.0.0",
                "nodes": [
                    {"id": "generate", "node_type": "llm", "config": {"prompt": "Generate code based on requirements"}, "depends_on": []},
                    {"id": "review", "node_type": "llm", "config": {"prompt": "Review the generated code for quality and correctness"}, "depends_on": ["generate"]},
                    {"id": "save", "node_type": "tool", "config": {"tool_name": "file_write"}, "depends_on": ["review"]}
                ],
                "edges": [
                    {"from_node": "generate", "to_node": "review"},
                    {"from_node": "review", "to_node": "save", "condition": "approved"}
                ]
            }),
        ),
        (
            "monitor".to_string(),
            "Monitor a system or service".to_string(),
            serde_json::json!({
                "name": "monitor",
                "description": "Monitor a system or service",
                "version": "1.0.0",
                "nodes": [
                    {"id": "check", "node_type": "tool", "config": {"tool_name": "http_request"}, "depends_on": []},
                    {"id": "evaluate", "node_type": "condition", "config": {"expression": "status != 200"}, "depends_on": ["check"]},
                    {"id": "alert", "node_type": "tool", "config": {"tool_name": "send_alert"}, "depends_on": ["evaluate"]}
                ],
                "edges": [
                    {"from_node": "check", "to_node": "evaluate"},
                    {"from_node": "evaluate", "to_node": "alert", "condition": "true"}
                ]
            }),
        ),
        (
            "collector".to_string(),
            "Collect and process data".to_string(),
            serde_json::json!({
                "name": "collector",
                "description": "Collect and process data",
                "version": "1.0.0",
                "nodes": [
                    {"id": "fetch", "node_type": "tool", "config": {"tool_name": "http_request"}, "depends_on": []},
                    {"id": "transform", "node_type": "transform", "config": {"expression": "data.items"}, "depends_on": ["fetch"]},
                    {"id": "store", "node_type": "tool", "config": {"tool_name": "file_write"}, "depends_on": ["transform"]}
                ],
                "edges": [
                    {"from_node": "fetch", "to_node": "transform"},
                    {"from_node": "transform", "to_node": "store"}
                ]
            }),
        ),
        (
            "translator".to_string(),
            "Translate content between languages".to_string(),
            serde_json::json!({
                "name": "translator",
                "description": "Translate content between languages",
                "version": "1.0.0",
                "nodes": [
                    {"id": "translate", "node_type": "llm", "config": {"prompt": "Translate the content"}, "depends_on": []},
                    {"id": "review", "node_type": "llm", "config": {"prompt": "Review translation quality"}, "depends_on": ["translate"]}
                ],
                "edges": [
                    {"from_node": "translate", "to_node": "review"}
                ]
            }),
        ),
    ]
}

/// Get templates: first try loading from disk, fall back to hardcoded defaults.
fn get_templates(home: &std::path::Path) -> Vec<Template> {
    let disk_templates = load_templates_from_disk(home);
    if !disk_templates.is_empty() {
        return disk_templates;
    }
    get_default_templates()
}

/// Count execution files in the executions directory.
fn count_executions(workflow_dir: &std::path::Path) -> usize {
    let exec_dir = workflow_dir.join("executions");
    if !exec_dir.exists() {
        return 0;
    }
    std::fs::read_dir(&exec_dir)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_type().map(|t| t.is_file()).unwrap_or(false)
                        && e.file_name().to_string_lossy().ends_with(".json")
                })
                .count()
        })
        .unwrap_or(0)
}

/// Format a DateTime<Local> for display.
fn format_datetime(dt: &chrono::DateTime<chrono::Local>) -> String {
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

// ---------------------------------------------------------------------------
// Command implementations
// ---------------------------------------------------------------------------

fn cmd_list(workflow_dir: &std::path::Path) -> Result<()> {
    println!("Workflow Engine");
    println!();

    let files = scan_workflow_files(workflow_dir);
    let total_execs = count_executions(workflow_dir);

    if files.is_empty() {
        println!("  Registered Workflows (0):");
        println!();
        println!("  No workflows defined.");
        println!("  Create one from a template: nemesisbot workflow template create <name>");
    } else {
        println!("  Registered Workflows ({}):", files.len());
        println!();
        println!(
            "  {:<22} {:<8} {:<40} Triggers",
            "Name", "Version", "Description"
        );
        println!(
            "  {}{}{}{}",
            "-".repeat(22),
            "-".repeat(8),
            "-".repeat(40),
            "-".repeat(15)
        );

        for (name, path) in &files {
            // Try to load metadata
            if let Ok(wf) = nemesis_workflow::parser::parse_file(path) {
                let desc = if wf.description.len() > 37 {
                    let cut = nemesis_types::utils::floor_char_boundary(&wf.description, 34);
                    format!("{}...", &wf.description[..cut])
                } else if wf.description.is_empty() {
                    "-".to_string()
                } else {
                    wf.description.clone()
                };
                let triggers: Vec<&str> = wf
                    .triggers
                    .iter()
                    .map(|t| t.trigger_type.as_str())
                    .collect();
                let trigger_str = if triggers.is_empty() {
                    "none".to_string()
                } else {
                    triggers.join(", ")
                };
                println!(
                    "  {:<22} {:<8} {:<40} {}",
                    name, wf.version, desc, trigger_str
                );
            } else {
                println!("  {:<22} {:<8} {:<40} none", name, "?", "(parse error)");
            }
        }
    }

    println!();
    println!("  Total executions: {}", total_execs);
    Ok(())
}

async fn cmd_run(
    home: &std::path::Path,
    workflow_dir: &std::path::Path,
    name: &str,
    input_args: &[String],
) -> Result<()> {
    // home 供墙钟预算与 sandbox world 读取 config.json（A 批批 4 起无条件消费）。
    #[cfg(not(feature = "sandbox"))]
    let _ = home;
    println!("Running workflow: {}", name);

    // Find the workflow file
    let wf_path = if std::path::Path::new(name).exists() {
        std::path::PathBuf::from(name)
    } else {
        // Search in workflow dir
        let candidates = [
            workflow_dir.join(format!("{}.yaml", name)),
            workflow_dir.join(format!("{}.yml", name)),
            workflow_dir.join(format!("{}.json", name)),
        ];
        let mut found = candidates.into_iter().find(|p| p.exists());

        // If not found in workspace, try exe_dir/templates/ as fallback
        if found.is_none()
            && let Ok(exe_path) = std::env::current_exe()
            && let Some(exe_dir) = exe_path.parent()
        {
            let template_dir = exe_dir.join("templates");
            for ext in &["yaml", "yml", "json"] {
                let p = template_dir.join(format!("{}.{}", name, ext));
                if p.exists() {
                    found = Some(p);
                    break;
                }
            }
        }

        found.ok_or_else(|| anyhow::anyhow!("Workflow '{}' not found", name))?
    };

    // Parse the workflow
    let workflow = nemesis_workflow::parser::parse_file(&wf_path)
        .map_err(|e| anyhow::anyhow!("Parse error: {}", e))?;
    println!(
        "  Loaded: {} (v{}, {} nodes)",
        workflow.name,
        workflow.version,
        workflow.nodes.len()
    );

    // Validate
    if let Err(e) = nemesis_workflow::parser::validate(&workflow) {
        println!("  Validation error: {}", e);
        return Err(anyhow::anyhow!("Workflow validation failed"));
    }
    println!("  Validation: OK");

    // Parse input from positional args
    let input_map = parse_positional_input(input_args);
    if !input_map.is_empty() {
        println!("  Input: {:?}", input_map);
    }

    // Create engine and run. new_arc（非 new）：注册真实 sub_workflow 执行器
    // ——new() 的 stub 会让子工作流节点恒 Failed "no engine configured"。
    // new_arc_strict（BUG-20261229-014）：生产裸引擎 llm 诚实闸——默认 llm
    // 执行器是测试 mock（无模型调用伪造成功），含 llm 节点拒绝启动。
    let engine = nemesis_workflow::engine::WorkflowEngine::new_arc_strict();

    // 墙钟保险丝（A 批批 4）：`workflow.wall_clock_budget_secs`（缺省
    // 3600，0=关）——超时执行由引擎看门狗取消，落 Failed + 原因注记。
    // config 缺失/不可解析 → 缺省 3600，不阻断 run。
    // 诚实边界：CLI 是独立短生命周期进程，estop 状态无人触发（死开关，
    // 行为等同 gateway estop 未按）；wall clock 预算独立生效。工具节点
    // 不经 dispatch 瀑布（无 agent loop 可挂），安全闸=注册表既有语义。
    let wall_clock_budget = nemesis_config::ConfigStore::load(&home.join("config.json"))
        .ok()
        .map(|store| {
            store
                .handle()
                .read()
                .workflow
                .clone()
                .unwrap_or_default()
                .wall_clock_budget_secs
        })
        .unwrap_or_else(|| nemesis_config::WorkflowRuntimeConfig::default().wall_clock_budget_secs);
    engine.set_wall_clock_budget_secs(wall_clock_budget);
    if wall_clock_budget > 0 {
        println!("  Wall clock budget: {}s", wall_clock_budget);
    }

    // 统一执行世界：CLI 裸引擎此前是执行体隔离的逃逸路径——script
    // 节点落到 `ScriptNodeExecutor::new()` 的裸 spawn，executor.sandbox=true
    // 也拦不住。executor 分离开（+ `sandbox` feature）时挂上与 gateway 同一
    // 条开关链的 ExecutionWorld：script 节点经 executor 子进程/Sandboxie 盒，
    // 引擎控制面写盘限 {home}/workspace/workflow 子树。
    // 同时把 parallel/loop 从 stub 升级为真组合执行器（stub 会把 script 子
    // 节点 inline 裸跑、把 llm 等子类型静默跳过；升级后 script 子节点同样
    // 走 world，llm 等裸引擎没有执行器的子类型显式报错而非假成功）。
    // config.json 缺失/不可解析 → 无 world（保持旧行为），不阻断 run。
    #[cfg(feature = "sandbox")]
    {
        use nemesis_sandbox::exec_world::ExecutionWorld as _;
        let workflow_root = workflow_dir
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| workflow_dir.to_path_buf());
        let world = nemesis_config::ConfigStore::load(&home.join("config.json"))
            .ok()
            .and_then(|store| {
                // 知识库句柄（天工系统 v1；2026-11-26 UAT 横扫围栏透传 +
                // 2026-11-27 第三轮横扫子进程重定向接线）：world 通道子进程
                // 围栏双根 + 重定向 env 都由装配函数从句柄单源派生（与
                // gateway 侧同源；handle 现构造读一次配置）。
                let ws = home.join("workspace");
                let kh = std::sync::Arc::new(nemesis_agent::knowledge::KnowledgeHandle::new(
                    nemesis_path::resolve_workspace_knowledge_config_path_in_workspace(&ws),
                ));
                crate::exec_world::build_workflow_world(
                    home,
                    &home.join("workspace"),
                    vec![workflow_root.clone()],
                    vec![home.join("workspace")],
                    Vec::new(),
                    store.handle(),
                    Some(&kh),
                )
                .ok()
                .flatten()
            });
        match world {
            Some(world) => {
                println!(
                    "  Execution world: {} ({})",
                    world.name(),
                    world.spawn_semantics()
                );
                engine.set_execution_world(world);
                engine.install_composite_node_executors();
            }
            None => {
                println!(
                    "  Execution world: none (executor separation off; scripts run in-process)"
                );
            }
        }
    }
    let workflow_name = workflow.name.clone();
    engine
        .register_workflow(workflow)
        .map_err(|e| anyhow::anyhow!("Registration error: {}", e))?;

    println!("  Executing...");
    // (, quality-hardening goal 冲刺) 查找键必须与注册键同源：
    // register_workflow 按文件内 `name` 字段注册（engine.rs:1193
    // `workflows.insert(workflow.name.clone(),...)`），此处原样传用户输入的
    // `name`——传绝对路径（428-429 分支）或文件名与内部 name 不一致时必然
    // "workflow not found"。改用解析出的 workflow.name，与注册同一真相源。
    let result = engine
        .run(
            &workflow_name,
            input_map,
            Some(nemesis_workflow::types::TriggerSource::Cli),
        )
        .await
        .map_err(|e| anyhow::anyhow!("Execution error: {}", e))?;

    // Display result with timestamps and duration
    println!();
    println!("  Execution ID:    {}", result.id);
    println!("  State:           {}", result.state);
    println!("  Started:         {}", format_datetime(&result.started_at));
    if let Some(ended) = result.ended_at {
        println!("  Ended:           {}", format_datetime(&ended));
        let duration = ended.signed_duration_since(result.started_at);
        let millis = duration.num_milliseconds();
        if millis < 1000 {
            println!("  Duration:        {}ms", millis);
        } else {
            println!("  Duration:        {:.3}s", millis as f64 / 1000.0);
        }
    }
    if let Some(ref error) = result.error {
        println!("  Error:           {}", error);
    }

    // Show node results
    if !result.node_results.is_empty() {
        println!();
        println!("  Node Results:");
        for (node_id, nr) in &result.node_results {
            let error_str = nr.error.as_deref().unwrap_or("");
            if error_str.is_empty() {
                println!("    [{}] {}", node_id, nr.state);
            } else {
                println!("    [{}] {} - {}", node_id, nr.state, error_str);
            }
        }
    }

    // Save execution record
    let exec_dir = workflow_dir.join("executions");
    let _ = std::fs::create_dir_all(&exec_dir);
    let exec_path = exec_dir.join(format!("{}.json", result.id));
    std::fs::write(
        &exec_path,
        serde_json::to_string_pretty(&result).unwrap_or_default(),
    )?;
    println!();
    println!("  Execution saved: {}", exec_path.display());

    Ok(())
}

fn cmd_status(workflow_dir: &std::path::Path, id: Option<&str>) -> Result<()> {
    let exec_dir = workflow_dir.join("executions");

    match id {
        Some(exec_id) => {
            let exec_path = exec_dir.join(format!("{}.json", exec_id));
            if !exec_path.exists() {
                println!("Execution '{}' not found.", exec_id);
                return Ok(());
            }
            let data = std::fs::read_to_string(&exec_path)?;
            let exec: serde_json::Value = serde_json::from_str(&data)?;

            // Formatted detail view
            println!("Workflow Execution Detail");
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            println!(
                "  Execution ID:    {}",
                exec.get("id").and_then(|v| v.as_str()).unwrap_or("?")
            );
            println!(
                "  Workflow:        {}",
                exec.get("workflow_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
            );
            println!(
                "  State:           {}",
                exec.get("state").and_then(|v| v.as_str()).unwrap_or("?")
            );

            if let Some(started) = exec.get("started_at").and_then(|v| v.as_str()) {
                println!("  Started:         {}", started);
            }
            if let Some(ended) = exec.get("ended_at").and_then(|v| v.as_str()) {
                println!("  Ended:           {}", ended);
                // Try to calculate duration
                if let Some(started) = exec.get("started_at").and_then(|v| v.as_str()) {
                    let start_ok = chrono::DateTime::parse_from_rfc3339(started)
                        .map(|dt| dt.with_timezone(&chrono::Local));
                    let end_ok = chrono::DateTime::parse_from_rfc3339(ended)
                        .map(|dt| dt.with_timezone(&chrono::Local));
                    if let (Ok(start_dt), Ok(end_dt)) = (start_ok, end_ok) {
                        let duration = end_dt.signed_duration_since(start_dt);
                        let millis = duration.num_milliseconds();
                        if millis < 1000 {
                            println!("  Duration:        {}ms", millis);
                        } else {
                            println!("  Duration:        {:.3}s", millis as f64 / 1000.0);
                        }
                    }
                }
            }
            if let Some(error) = exec.get("error").and_then(|v| v.as_str())
                && !error.is_empty()
            {
                println!("  Error:           {}", error);
            }

            // Show input
            if let Some(input) = exec.get("input")
                && let Some(obj) = input.as_object()
                && !obj.is_empty()
            {
                println!();
                println!("  Input:");
                for (k, v) in obj {
                    println!("    {}: {}", k, v);
                }
            }

            // Show variables
            if let Some(vars) = exec.get("variables")
                && let Some(obj) = vars.as_object()
                && !obj.is_empty()
            {
                println!();
                println!("  Variables:");
                for (k, v) in obj {
                    println!("    {}: {}", k, v);
                }
            }

            // Show node results
            if let Some(node_results) = exec.get("node_results").and_then(|v| v.as_object())
                && !node_results.is_empty()
            {
                println!();
                println!("  Node Results:");
                for (node_id, nr) in node_results {
                    let state = nr.get("state").and_then(|v| v.as_str()).unwrap_or("?");
                    println!("    [{}] {}", node_id, state);
                    if let Some(started) = nr.get("started_at").and_then(|v| v.as_str())
                        && let Some(ended) = nr.get("ended_at").and_then(|v| v.as_str())
                    {
                        println!("      Started: {}  Ended: {}", started, ended);
                    }
                    if let Some(error) = nr.get("error").and_then(|v| v.as_str())
                        && !error.is_empty()
                    {
                        println!("      Error: {}", error);
                    }
                    if let Some(output) = nr.get("output") {
                        let output_str = output.to_string();
                        if output_str != "null" && !output_str.is_empty() {
                            let truncated = if output_str.len() > 200 {
                                let cut =
                                    nemesis_types::utils::floor_char_boundary(&output_str, 197);
                                format!("{}...", &output_str[..cut])
                            } else {
                                output_str
                            };
                            println!("      Output: {}", truncated);
                        }
                    }
                }
            }
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
        }
        None => {
            println!("Workflow Executions");
            println!("===================");

            if !exec_dir.exists() {
                println!("  No executions found.");
                return Ok(());
            }

            let mut entries: Vec<_> = std::fs::read_dir(&exec_dir)?
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_type().map(|t| t.is_file()).unwrap_or(false)
                        && e.file_name().to_string_lossy().ends_with(".json")
                })
                .collect();

            entries.sort_by_key(|e| {
                std::fs::metadata(e.path())
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
            });
            entries.reverse();

            if entries.is_empty() {
                println!("  No executions found.");
            } else {
                println!("  {:<38} {:<20} {:<12} Started", "ID", "Workflow", "State");
                println!(
                    "  {}{}{}{}",
                    "-".repeat(38),
                    "-".repeat(20),
                    "-".repeat(12),
                    "-".repeat(20)
                );
                for entry in entries.iter().take(20) {
                    let data = std::fs::read_to_string(entry.path())?;
                    if let Ok(exec) = serde_json::from_str::<serde_json::Value>(&data) {
                        let id = exec.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                        let wf = exec
                            .get("workflow_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("?");
                        let state = exec.get("state").and_then(|v| v.as_str()).unwrap_or("?");
                        let started = exec
                            .get("started_at")
                            .and_then(|v| v.as_str())
                            .unwrap_or("?");
                        // Trim the timestamp for display. get() 边界安全横扫
                        // 裸 [..19] 只被字节数门保护，记录里
                        // 的 started_at 一旦出现字节 19 落在多字节字符中间
                        // 的形态（手工编辑/异常数据）会 panic——退化取全串。
                        let started_short = started.get(..19).unwrap_or(started);
                        println!("  {:<38} {:<20} {:<12} {}", id, wf, state, started_short);
                    }
                }
                println!();
                println!("  Total: {} execution(s)", entries.len());
            }
        }
    }
    Ok(())
}

fn cmd_template_show(name: &str, home: &std::path::Path) -> Result<()> {
    let templates = get_templates(home);
    let found = templates.iter().find(|(n, _, _)| *n == name);

    match found {
        Some((name, desc, definition)) => {
            println!("Template: {}", name);
            println!("Description: {}", desc);
            // Show node count and trigger count
            if let Some(nodes) = definition.get("nodes").and_then(|v| v.as_array()) {
                println!("Nodes: {}", nodes.len());
            }
            if let Some(triggers) = definition.get("triggers").and_then(|v| v.as_array()) {
                println!("Triggers: {}", triggers.len());
            }
            println!();
            println!(
                "{}",
                serde_json::to_string_pretty(definition).unwrap_or_default()
            );
        }
        None => {
            println!("Template '{}' not found.", name);
            println!("Available templates:");
            for (n, desc, _) in &templates {
                println!("  {} - {}", n, desc);
            }
        }
    }
    Ok(())
}

fn cmd_template_create(
    workflow_dir: &std::path::Path,
    template: &str,
    output: Option<&str>,
    home: &std::path::Path,
) -> Result<()> {
    let templates = get_templates(home);
    let found = templates.iter().find(|(n, _, _)| *n == template);

    match found {
        Some((_, _, definition)) => {
            let out = output.unwrap_or(template);
            let out_path =
                if out.ends_with(".yaml") || out.ends_with(".yml") || out.ends_with(".json") {
                    workflow_dir.join(out)
                } else {
                    workflow_dir.join(format!("{}.yaml", out))
                };

            let _ = std::fs::create_dir_all(workflow_dir);

            if out_path.extension().map(|e| e == "json").unwrap_or(false) {
                std::fs::write(
                    &out_path,
                    serde_json::to_string_pretty(definition).unwrap_or_default(),
                )?;
            } else {
                // Write as YAML
                let yaml = serde_yaml::to_string(definition).unwrap_or_default();
                std::fs::write(&out_path, yaml)?;
            }

            println!(
                "Workflow created from template '{}' -> {}",
                template,
                out_path.display()
            );
            println!(
                "Edit the file to customize, then run: nemesisbot workflow run {}",
                out
            );
        }
        None => {
            println!("Template '{}' not found.", template);
            println!("Available templates:");
            for (n, desc, _) in &templates {
                println!("  {} - {}", n, desc);
            }
        }
    }
    Ok(())
}

fn cmd_validate(path: &str) -> Result<()> {
    println!("Validating workflow: {}", path);
    let wf_path = std::path::Path::new(path);
    // 裁决型命令：校验失败必须以非零退码上抛（BUG-20261125-010）——与 run
    // 路径的 validate 失败语义（print + return Err）对齐；此前三个失败分支
    // 全部 rc=0，脚本/CI 无法用退码区分「校验通过」与「校验否决」。
    if !wf_path.exists() {
        println!("  Error: File not found.");
        return Err(anyhow::anyhow!("Workflow file not found: {}", path));
    }

    // Parse
    match nemesis_workflow::parser::parse_file(wf_path) {
        Ok(wf) => {
            println!("  Valid format: yes");
            println!("  Name: {}", wf.name);
            println!("  Version: {}", wf.version);
            println!("  Nodes: {}", wf.nodes.len());
            println!("  Edges: {}", wf.edges.len());
            println!("  Triggers: {}", wf.triggers.len());

            // Validate
            match nemesis_workflow::parser::validate(&wf) {
                Ok(()) => {
                    println!("  Validation: PASSED");
                }
                Err(e) => {
                    println!("  Validation: FAILED");
                    println!("    {}", e);
                    return Err(anyhow::anyhow!("Workflow validation failed"));
                }
            }
        }
        Err(e) => {
            println!("  Error: Parse failed - {}", e);
            return Err(anyhow::anyhow!("Workflow parse failed: {}", e));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Main dispatch
// ---------------------------------------------------------------------------

pub fn run(action: WorkflowAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let workflow_dir = common::workspace_path(&home)
        .join("workflow")
        .join("definitions");

    match action {
        WorkflowAction::List => cmd_list(&workflow_dir)?,
        WorkflowAction::Run { name, input } => {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(cmd_run(
                    &home,
                    &workflow_dir,
                    &name,
                    &input,
                ))
            })?;
        }
        WorkflowAction::Status { id } => cmd_status(&workflow_dir, id.as_deref())?,
        WorkflowAction::Template { action } => {
            match action {
                None => {
                    // Default: list templates (Go behavior)
                    println!("Workflow Templates");
                    println!("==================");
                    let templates = get_templates(&home);
                    for (name, desc, def) in &templates {
                        let nodes = def
                            .get("nodes")
                            .and_then(|v| v.as_array())
                            .map(|a| a.len())
                            .unwrap_or(0);
                        let triggers = def
                            .get("triggers")
                            .and_then(|v| v.as_array())
                            .map(|a| a.len())
                            .unwrap_or(0);
                        println!(
                            "  {} - {} ({} nodes, {} triggers)",
                            name, desc, nodes, triggers
                        );
                    }
                    println!();
                    println!("Show details: nemesisbot workflow template show <name>");
                    println!("Create: nemesisbot workflow template create <name>");
                }
                Some(TemplateAction::List) => {
                    println!("Workflow Templates");
                    println!("==================");
                    let templates = get_templates(&home);
                    for (name, desc, def) in &templates {
                        let nodes = def
                            .get("nodes")
                            .and_then(|v| v.as_array())
                            .map(|a| a.len())
                            .unwrap_or(0);
                        let triggers = def
                            .get("triggers")
                            .and_then(|v| v.as_array())
                            .map(|a| a.len())
                            .unwrap_or(0);
                        println!(
                            "  {} - {} ({} nodes, {} triggers)",
                            name, desc, nodes, triggers
                        );
                    }
                    println!();
                    println!("Show details: nemesisbot workflow template show <name>");
                    println!("Create: nemesisbot workflow template create <name>");
                }
                Some(TemplateAction::Show { name }) => cmd_template_show(&name, &home)?,
                Some(TemplateAction::Create { template, output }) => {
                    cmd_template_create(&workflow_dir, &template, output.as_deref(), &home)?
                }
            }
        }
        WorkflowAction::Validate { path } => cmd_validate(&path)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests;
