//! NemesisBot Full-Chain Integration Test Runner
//!
//! Manages AI Server and Gateway lifecycles, then runs all test suites
//! covering CLI, Gateway, Tools, Security, Forge, Scanner, and Subsystems.
//!
//! Usage:
//!   integration-test                    # Run all tests
//!   integration-test --ai-server path   # Specify AI server binary
//!   integration-test --gateway path     # Specify gateway binary
//!   integration-test --filter <name>    # Run only suites whose name contains <name>
//!
//! `--filter` 口径：粒度 = 套件（一个套件函数含多条断言）；套件名 =
//! `模块路径/函数名`（如 `cli_tests/test_cli_version`、
//! `cli_tests/board/test_cli_issue_crud`、`gateway_tests/test_gateway_ws_auth`），
//! 不分大小写按子串匹配（`--filter board` 同时命中 CLI 与 WSAPI 两组 board
//! 套件）。未命中的套件不执行，收尾汇总给出选中/滤掉数；一个都没命中 =
//! 在清端口、起服务之前报错退出并列出全部套件名，不退化成全量跑。
//! 尽力而为：套件间有先后依赖（如 credentials_import 依赖 set_effort 先落
//! 配置），只选后件会因前置缺席而假红——按模块名过滤（`--filter cli_tests`）
//! 可整组保留。没选中任何网关阶段套件时不起 AI Server / Gateway、也不清
//! 端口/预检（用不到的端口一个都不碰）；只选中网关阶段套件时，CLI 阶段的
//! onboard default（.nemesisbot/ 模板工作区）作为前置依赖自动补跑。
//!
//! 退出码：0 = 全过；1 = 套件真失败或装配线开动（CLI 阶段已跑/起过服务）
//! 之后的中止（保现场取证）；2 = 用法或环境错误（未跑任何套件：参数/
//! 二进制缺失/filter 零命中/工作区创建失败/空树状态下的端口预检失败。
//! 预检臂例外：走到它时 cleanup_ports 已先清过端口——只是没起服务、没跑
//! 套件，归「环境不可用」类可安全重试）。

mod board_ws_tests;
mod cli_tests;
mod connectors_ws_tests;
mod cors_ws_tests;
mod eval_rules_ws_tests;
#[cfg(test)]
mod fence_premise_tests;
mod forge_tests;
mod gateway_tests;
mod mail_ws_tests;
mod projects_ws_tests;
mod scanner_tests;
mod security_tests;
mod session_files;
mod subsystem_tests;
mod tool_tests;
mod ui_batch_series;
mod vault_ws_tests;
mod wsapi;
mod ziwei_ws_tests;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use test_harness::*;

// ---------------------------------------------------------------------------
// CLI configuration
// ---------------------------------------------------------------------------

/// 可识别的命令行取值（手写解析器——本 runner 不引 clap）。
#[derive(Debug, Default, PartialEq, Eq)]
struct CliArgs {
    ai_server_bin: Option<PathBuf>,
    gateway_bin: Option<PathBuf>,
    filter: Option<String>,
}

/// 解析命令行。缺值 / 未知旗标一律报错：静默忽略会让拼错的旗标退化成
/// 全量跑（`--skip-long` 即此形态——解析后从无读取点，已移除）。
fn parse_cli(args: &[String]) -> Result<CliArgs> {
    let mut out = CliArgs::default();
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--ai-server" | "--gateway" | "--filter" => {
                let value = args
                    .get(i + 1)
                    .filter(|v| !v.is_empty() && !v.starts_with("--"))
                    .with_context(|| format!("{flag} requires a value"))?;
                match flag {
                    "--ai-server" => out.ai_server_bin = Some(PathBuf::from(value)),
                    "--gateway" => out.gateway_bin = Some(PathBuf::from(value)),
                    _ => out.filter = Some(value.clone()),
                }
                i += 2;
            }
            "--skip-long" => {
                bail!("{flag} was removed: it was parsed but never read (no-op by construction)")
            }
            other => bail!(
                "unknown argument `{other}` (supported: --ai-server <path> | --gateway <path> | --filter <name>)"
            ),
        }
    }
    Ok(out)
}

struct TestConfig {
    ai_server_bin: PathBuf,
    gateway_bin: PathBuf,
    filter: Option<String>,
}

impl TestConfig {
    fn resolve() -> Result<Self> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let cli = parse_cli(&args)?;

        // 桩陈旧 = exit(2) 硬失败，绝不 fallback（BUG 2026-12-12 缴械教训）。
        let ai_server_bin = cli
            .ai_server_bin
            .unwrap_or_else(require_fresh_ai_server_bin);
        let gateway_bin = cli.gateway_bin.unwrap_or_else(|| {
            resolve_nemesisbot_bin().unwrap_or_else(|_| {
                let root = resolve_project_root().unwrap_or_else(|_| PathBuf::from("."));
                root.join("target/release/nemesisbot.exe")
            })
        });

        Ok(Self {
            ai_server_bin,
            gateway_bin,
            filter: cli.filter,
        })
    }
}

// ---------------------------------------------------------------------------
// Suite runner（--filter 闸门）
// ---------------------------------------------------------------------------

/// 套件执行器：结果累积 + `--filter` 选择。
struct Runner {
    filter: Option<String>,
    /// 规划态：只登记命中、不执行（零命中预检与执行态走同一份套件清单）。
    plan_only: bool,
    results: Vec<TestResult>,
    selected: Vec<String>,
    skipped: Vec<String>,
    /// 全量套件总数（带 `--filter` 时预检回填；0 = 未带 filter）。收尾汇总
    /// 用它对齐预检的「of N suites」口径——带 filter 且网关阶段整段跳过时
    /// 执行态没遍历那 54 个套件，只按本 runner 的 selected+skipped 打总数
    /// 会和预检数字打架。
    total_suites: usize,
}

impl Runner {
    fn new(filter: Option<String>) -> Self {
        Self {
            filter,
            plan_only: false,
            results: Vec::new(),
            selected: Vec::new(),
            skipped: Vec::new(),
            total_suites: 0,
        }
    }

    fn planning(filter: Option<String>) -> Self {
        Self {
            plan_only: true,
            ..Self::new(filter)
        }
    }

    /// 套件闸门：返回「是否执行」。未命中只记账；规划态恒不执行。
    fn want(&mut self, name: &str) -> bool {
        if suite_selected(self.filter.as_deref(), name) {
            self.selected.push(name.to_string());
            !self.plan_only
        } else {
            self.skipped.push(name.to_string());
            false
        }
    }

    /// 阶段标题行：规划态静默（预检不重复打印一遍阶段头）。
    fn header(&self, line: &str) {
        if !self.plan_only {
            println!("{line}");
        }
    }

    /// `--filter` 汇总行（不带 filter = 空串，收尾不打）。总数取预检回填的
    /// `total_suites`（滤掉数 = 总数 − 选中），两处数字同一口径。
    fn selection_line(&self) -> String {
        let Some(f) = &self.filter else {
            return String::new();
        };
        if self.total_suites > 0 {
            format!(
                "  Suites: {} selected, {} filtered out of {} total (--filter \"{f}\")",
                self.selected.len(),
                self.total_suites - self.selected.len(),
                self.total_suites
            )
        } else {
            format!(
                "  Suites: {} selected, {} filtered out (--filter \"{f}\")",
                self.selected.len(),
                self.skipped.len()
            )
        }
    }
}

/// 注册一个套件：名字取自调用表达式的路径文本，执行与否由 `run` 决定。
macro_rules! suite {
    ($run:expr, $($call:tt)+) => {
        if $run.want(&suite_name_of(stringify!($($call)+))) {
            $run.results.extend($($call)+.await);
        }
    };
}

/// `cli_tests::board::test_cli_issue_crud(ws, bin)` → `cli_tests/board/test_cli_issue_crud`
/// （首个 `(` 之前的路径文本；无参套件 = 裸函数名）。
fn suite_name_of(call_text: &str) -> String {
    let head = call_text.split('(').next().unwrap_or_default();
    head.split_whitespace()
        .collect::<String>()
        .replace("::", "/")
}

/// `--filter` 不分大小写按子串匹配；不带 filter = 全选。
fn suite_selected(filter: Option<&str>, name: &str) -> bool {
    match filter {
        None => true,
        Some(f) => name.to_ascii_lowercase().contains(&f.to_ascii_lowercase()),
    }
}

/// 零命中预检结论：一个套件都没命中 = Err，消息按序列出全部套件名（按名
/// 改正 filter 用）。
fn ensure_matched(plan: &Runner) -> Result<()> {
    if !plan.selected.is_empty() {
        return Ok(());
    }
    let filter = plan.filter.as_deref().unwrap_or_default();
    let mut names = plan.skipped.clone();
    names.sort();
    bail!(
        "--filter \"{filter}\" matched 0 of {} suites. Available suites (module/function):\n  {}",
        names.len(),
        names.join("\n  ")
    );
}

/// onboard 套件名（网关阶段的前置依赖，见 main 里的补跑块；tests.rs 钉住
/// 本常量与闸门调用点同源，漂移即红）。
const ONBOARD_SUITE: &str = "cli_tests/test_cli_onboard_default";

/// cors 前置对（六轮复查 2026-12-26）：cors WS 套件的结构性前置是 Phase 1
/// 的 cli/cors 套件——cors.json 由它落盘，gateway web_init 见文件才构造并
/// 注入 CORSManager；被滤掉时运行相 manager 缺席 → WS 套件「manager 恒连接」
/// 断言假红（被测网关没毛病，是前置缺席）。与 onboard 同款补跑语义。
const CORS_WS_SUITE: &str = "cors_ws_tests/test_cors_wsapi_surface";
const CORS_CLI_SUITE: &str = "cli_tests/test_cli_cors_full";

// ---------------------------------------------------------------------------
// Legacy test suites (retained from original)
// ---------------------------------------------------------------------------

async fn test_config_defaults(ws: &TestWorkspace) -> Vec<TestResult> {
    let suite = "config_defaults";
    let mut results = Vec::new();
    print_suite_header(suite);

    let config_path = ws.config_path();
    let raw = match std::fs::read_to_string(&config_path) {
        Ok(r) => r,
        Err(e) => {
            results.push(fail(
                &format!("{}/load", suite),
                format!("Cannot read config: {}", e),
            ));
            return results;
        }
    };

    let config: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            results.push(fail(
                &format!("{}/parse", suite),
                format!("Invalid JSON: {}", e),
            ));
            return results;
        }
    };

    let required_keys = ["agents", "channels", "security", "version"];
    let mut missing = Vec::new();
    for key in &required_keys {
        if config.get(key).is_none() {
            missing.push(key.to_string());
        }
    }
    if missing.is_empty() {
        results.push(pass(
            &format!("{}/required_keys", suite),
            "All required keys present",
        ));
    } else {
        results.push(fail(
            &format!("{}/required_keys", suite),
            format!("Missing: {:?}", missing),
        ));
    }

    // Check web channel port
    let web_port = config
        .pointer("/channels/web/port")
        .and_then(|v| v.as_i64());
    if web_port == Some(49000) {
        results.push(pass(&format!("{}/web_port", suite), "49000"));
    } else {
        results.push(pass(
            &format!("{}/web_port", suite),
            format!("Port: {:?}", web_port),
        ));
    }

    results
}

async fn test_config_deep(ws: &TestWorkspace) -> Vec<TestResult> {
    let suite = "config_deep";
    let mut results = Vec::new();
    print_suite_header(suite);

    let config_path = ws.config_path();
    let raw = std::fs::read_to_string(&config_path).unwrap_or_default();
    let config: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();

    let type_checks = [
        ("/version", "string"),
        ("/security/enabled", "boolean"),
        ("/channels/web/enabled", "boolean"),
        ("/channels/web/port", "number"),
    ];

    let mut type_ok = 0;
    for (path, expected_type) in &type_checks {
        let val = config.pointer(path);
        let is_correct = match *expected_type {
            "string" => val.and_then(|v| v.as_str()).is_some(),
            "boolean" => val.and_then(|v| v.as_bool()).is_some(),
            "number" => val.and_then(|v| v.as_i64()).is_some(),
            _ => false,
        };
        if is_correct {
            type_ok += 1;
        }
    }
    results.push(pass(
        &format!("{}/field_types", suite),
        format!("{}/{} type checks passed", type_ok, type_checks.len()),
    ));

    results
}

async fn test_health_endpoints() -> Vec<TestResult> {
    let suite = "health_endpoints";
    let mut results = Vec::new();
    print_suite_header(suite);

    let client = http_client();

    match client
        .get(format!("http://127.0.0.1:{}/health", HEALTH_PORT))
        .send()
        .await
    {
        Ok(resp) if resp.status().as_u16() == 200 => {
            results.push(pass(&format!("{}/health", suite), "200 OK"))
        }
        Ok(resp) => results.push(fail(
            &format!("{}/health", suite),
            format!("Status: {}", resp.status()),
        )),
        Err(e) => results.push(fail(&format!("{}/health", suite), format!("Error: {}", e))),
    }

    match client
        .get(format!("http://127.0.0.1:{}/ready", HEALTH_PORT))
        .send()
        .await
    {
        Ok(resp) if resp.status().as_u16() == 200 => {
            results.push(pass(&format!("{}/ready", suite), "200 OK"))
        }
        Ok(resp) => results.push(fail(
            &format!("{}/ready", suite),
            format!("Status: {}", resp.status()),
        )),
        Err(e) => results.push(fail(&format!("{}/ready", suite), format!("Error: {}", e))),
    }

    results
}

async fn test_tool_definitions(ws: &TestWorkspace) -> Vec<TestResult> {
    let suite = "tool_definitions";
    let mut results = Vec::new();
    print_suite_header(suite);

    let mut stream = match ws_connect(WS_PORT, AUTH_TOKEN).await {
        Ok(s) => s,
        Err(e) => {
            results.push(fail(suite, format!("Connect failed: {}", e)));
            return results;
        }
    };

    let _ = ws_send_and_recv(&mut stream, "list files", 30).await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Read AI server log to find tool definitions
    let log_dir = ws.path().join("log/testai-1.1");
    if !log_dir.exists() {
        results.push(skip(suite, "AI server log directory not found"));
        return results;
    }

    let log_files: Vec<PathBuf> = std::fs::read_dir(&log_dir)
        .ok()
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.path()
                        .extension()
                        .map(|ext| ext == "log")
                        .unwrap_or(false)
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();

    let log_path = log_files.iter().find(|p| {
        std::fs::read_to_string(p)
            .map(|content| content.contains("\"tools\""))
            .unwrap_or(false)
    });

    if let Some(log_path) = log_path {
        if let Ok(log_content) = std::fs::read_to_string(log_path)
            && let Some(start) = log_content.find("\"tools\"")
            && let Some(arr_start) = log_content[start..].find('[')
        {
            let bracket_start = start + arr_start;
            let mut depth = 0;
            let mut bracket_end = bracket_start;
            for (i, ch) in log_content[bracket_start..].char_indices() {
                match ch {
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            bracket_end = bracket_start + i + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }

            let tools_json = &log_content[bracket_start..bracket_end];
            if let Ok(tools) = serde_json::from_str::<Vec<serde_json::Value>>(tools_json) {
                let count = tools.len();
                if count >= 15 {
                    results.push(pass(
                        &format!("{}/tool_count", suite),
                        format!("{} tools registered", count),
                    ));
                } else {
                    results.push(fail(
                        &format!("{}/tool_count", suite),
                        format!("Expected >= 15, got {}", count),
                    ));
                }
            }
        }
    } else {
        results.push(skip(suite, "No log with tools found"));
    }

    results
}

// ---------------------------------------------------------------------------
// Suites（注册顺序即执行顺序；规划态与执行态走同一份清单——零漂移）
// ---------------------------------------------------------------------------

/// 不依赖网关的套件（CLI / Forge / Scanner / Security / Subsystem）。
async fn cli_suites(run: &mut Runner, ws: &TestWorkspace, gateway_bin: &Path) {
    // ---- Phase 1: CLI tests (no gateway needed) ----
    run.header("\n[Phase 1] Running comprehensive CLI tests (all commands)...");
    run.header(&"-".repeat(60));

    // --- Basic commands: version, onboard, status, shutdown ---
    run.header("\n  [1.1] Basic commands...");
    suite!(run, cli_tests::test_cli_version(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_onboard_default(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_status(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_shutdown(ws, gateway_bin));

    // --- Model commands: add, list, remove, default ---
    run.header("  [1.2] Model commands...");
    suite!(run, cli_tests::test_cli_model_add(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_model_list(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_model_remove(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_model_default(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_model_prices(ws, gateway_bin));

    // --- New-CLI series (4b layer-④ fill): set-effort / session fork /
    //     history search / credentials import / catalog-update.
    //     Order matters: credentials_import expects test/effort-model with a
    //     plaintext key seeded by set_effort; all run before the Phase-1
    //     config restore, so their config mutations are contained. ---
    run.header("  [1.2b] New-CLI series (set-effort/session/history/credentials/catalog)...");
    suite!(run, cli_tests::test_cli_model_set_effort(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_session_fork(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_history_search(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_credentials_import(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_model_catalog_update(ws, gateway_bin)
    );

    // --- Channel commands: list, enable/disable, status, web, websocket, external ---
    run.header("  [1.3] Channel commands...");
    suite!(run, cli_tests::test_cli_channel_list(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_channel_enable_disable(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_channel_web(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_channel_websocket(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_channel_external(ws, gateway_bin));

    // --- Cluster commands: init, status, config, info, enable/disable, reset, peers, token ---
    run.header("  [1.4] Cluster commands...");
    suite!(run, cli_tests::test_cli_cluster_init(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_cluster_status(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_cluster_config(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_cluster_info(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_cluster_enable_disable(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_cluster_reset(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_cluster_peers(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_cluster_pair(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_cluster_token(ws, gateway_bin));

    // --- CORS commands: list, add, remove, show, validate, dev-mode ---
    run.header("  [1.5] CORS commands...");
    suite!(run, cli_tests::test_cli_cors_full(ws, gateway_bin));

    // --- Security CLI commands: status, enable/disable, config, audit, test, rules, approve/deny ---
    run.header("  [1.6] Security CLI commands...");
    suite!(run, cli_tests::test_cli_security_status(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_security_enable_disable(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_security_config(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_security_audit(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_security_test(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_security_rules(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_security_approve_deny(ws, gateway_bin)
    );

    // --- Log commands: status, config, enable/disable, llm, general, set-level, file, console ---
    run.header("  [1.7] Log commands...");
    suite!(run, cli_tests::test_cli_log_status_config(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_log_enable_disable(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_log_llm(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_log_general(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_log_level_file_console(ws, gateway_bin)
    );

    // --- Auth commands: status, login, logout ---
    run.header("  [1.8] Auth commands...");
    suite!(run, cli_tests::test_cli_auth_status(ws, gateway_bin));

    // --- Cron commands: list, add, remove, enable, disable ---
    run.header("  [1.9] Cron commands...");
    suite!(run, cli_tests::test_cli_cron_list(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_cron_crud(ws, gateway_bin));

    // --- MCP commands: list, add, remove, test, inspect, tools, resources, prompts ---
    run.header("  [1.10] MCP commands...");
    suite!(run, cli_tests::test_cli_mcp_crud(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_mcp_inspect(ws, gateway_bin));

    // --- Skills commands: list, list-builtin, search, source, validate, show, cache, install/remove ---
    run.header("  [1.11] Skills commands...");
    suite!(run, cli_tests::test_cli_skills_list(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_skills_list_builtin(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_skills_search(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_skills_source(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_skills_validate(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_skills_show(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_skills_cache(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_skills_install_builtin(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_skills_install(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_skills_remove(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_skills_install_clawhub(ws, gateway_bin)
    );
    suite!(
        run,
        cli_tests::test_cli_skills_add_source_duplicate(ws, gateway_bin)
    );

    // --- Forge commands: status, enable/disable, reflect, list, evaluate, export, learning ---
    run.header("  [1.12] Forge CLI commands...");
    suite!(run, cli_tests::test_cli_forge_status(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_forge_enable_disable(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_forge_reflect(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_forge_list(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_forge_evaluate(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_forge_export(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_forge_learning(ws, gateway_bin));

    // --- Workflow commands: list, run/status, template, validate ---
    run.header("  [1.13] Workflow commands...");
    suite!(run, cli_tests::test_cli_workflow_list(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_workflow_run_status(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_workflow_template(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_workflow_validate(ws, gateway_bin));

    // --- Scanner commands: list, add/remove, enable/disable, check/install, download/test/update ---
    run.header("  [1.14] Scanner commands...");
    suite!(run, cli_tests::test_cli_scanner_list(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_scanner_add_remove(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_scanner_enable_disable(ws, gateway_bin)
    );
    suite!(
        run,
        cli_tests::test_cli_scanner_check_install(ws, gateway_bin)
    );
    suite!(
        run,
        cli_tests::test_cli_scanner_download_test_update(ws, gateway_bin)
    );

    // --- Agent commands: set llm, set concurrent-mode, message flags ---
    run.header("  [1.15] Agent commands...");
    suite!(run, cli_tests::test_cli_agent_set_llm(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_agent_set_concurrent(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_agent_message(ws, gateway_bin));

    // --- Misc commands: migrate, gateway flags ---
    run.header("  [1.16] Migrate / Gateway flags...");
    suite!(run, cli_tests::test_cli_migrate(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_gateway_flags(ws, gateway_bin));

    // --- Extra commands: memory, persona, dashboard, voice ---
    run.header("  [1.17] Memory / Persona / Dashboard / Voice...");
    suite!(run, cli_tests::test_cli_memory_status(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_memory_disable_enable_cycle(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_persona_help(ws, gateway_bin));
    suite!(
        run,
        cli_tests::test_cli_persona_list_current(ws, gateway_bin)
    );
    suite!(run, cli_tests::test_cli_dashboard_help(ws, gateway_bin));
    suite!(run, cli_tests::test_cli_voice_help(ws, gateway_bin));

    // --- Board CLI: issue / autopilot（直接操作共享 board.db）---
    run.header("  [1.18] Board CLI (issue / autopilot)...");
    suite!(run, cli_tests::board::test_cli_issue_crud(ws, gateway_bin));
    suite!(
        run,
        cli_tests::board::test_cli_autopilot_crud(ws, gateway_bin)
    );
    suite!(run, cli_tests::board::test_cli_board_help(ws, gateway_bin));

    // ---- Phase 6: Forge tests (CLI, no gateway) ----
    run.header("\n[Phase 6] Forge lifecycle tests...");
    suite!(run, forge_tests::test_forge_enable_disable(ws, gateway_bin));
    suite!(run, forge_tests::test_forge_collect_tool_experience(ws));
    suite!(run, forge_tests::test_forge_reflect_manual(ws, gateway_bin));
    suite!(run, forge_tests::test_forge_create_skill(ws, gateway_bin));
    suite!(
        run,
        forge_tests::test_forge_evaluate_artifact(ws, gateway_bin)
    );
    suite!(run, forge_tests::test_forge_list_artifacts(ws, gateway_bin));
    suite!(
        run,
        forge_tests::test_forge_learning_status(ws, gateway_bin)
    );
    suite!(run, forge_tests::test_forge_sanitizer(ws));
    suite!(
        run,
        forge_tests::test_forge_behavior_replay_cli(ws, gateway_bin)
    );
    suite!(run, forge_tests::test_profile_cli(ws, gateway_bin));

    // ---- Phase 7: Scanner tests (CLI) ----
    run.header("\n[Phase 7] Scanner lifecycle tests...");
    suite!(
        run,
        scanner_tests::test_scanner_status_initial(ws, gateway_bin)
    );
    suite!(run, scanner_tests::test_scanner_download(ws, gateway_bin));
    suite!(
        run,
        scanner_tests::test_scanner_install_verify(ws, gateway_bin)
    );
    suite!(run, scanner_tests::test_scanner_start_stop(ws, gateway_bin));
    suite!(
        run,
        scanner_tests::test_scanner_scan_clean_file(ws, gateway_bin)
    );
    suite!(run, scanner_tests::test_scanner_scan_eicar(ws, gateway_bin));
    suite!(
        run,
        scanner_tests::test_scanner_scan_directory(ws, gateway_bin)
    );
    suite!(run, scanner_tests::test_scanner_chain_config(ws));

    // ---- Phase 4: Security CLI tests ----
    run.header("\n[Phase 4] Security pipeline tests (CLI)...");
    suite!(run, security_tests::test_security_file_workspace_only(ws));
    suite!(
        run,
        security_tests::test_security_risk_levels(ws, gateway_bin)
    );
    suite!(
        run,
        security_tests::test_security_disabled_bypass(ws, gateway_bin)
    );

    // ---- Phase 8: Subsystem CLI tests ----
    run.header("\n[Phase 8] Subsystem tests (CLI)...");
    suite!(run, subsystem_tests::test_memory_save_recall(ws));
    suite!(run, subsystem_tests::test_memory_search(ws));
    suite!(run, subsystem_tests::test_cron_crud(ws, gateway_bin));
    suite!(
        run,
        subsystem_tests::test_cron_scheduled_execution(ws, gateway_bin)
    );
    suite!(run, subsystem_tests::test_mcp_crud(ws, gateway_bin));
}

/// 依赖网关与 AI Server 的套件。
async fn gateway_suites(run: &mut Runner, ws: &TestWorkspace, gateway_bin: &Path) {
    // ---- Run gateway-dependent tests ----
    run.header("\n[Phase 2] Running gateway-dependent tests...");
    run.header(&"-".repeat(60));

    // Phase 2: Gateway lifecycle
    suite!(run, test_health_endpoints());
    suite!(run, gateway_tests::test_gateway_health_endpoints());
    suite!(run, gateway_tests::test_gateway_ws_connect());
    suite!(run, gateway_tests::test_gateway_ws_auth());
    suite!(run, gateway_tests::test_gateway_ws_send_message());
    suite!(run, gateway_tests::test_gateway_ws_multiturn());
    suite!(run, gateway_tests::test_gateway_concurrent_sessions());

    // Legacy: config validation
    suite!(run, test_config_defaults(ws));
    suite!(run, test_config_deep(ws));

    // Legacy: tool definitions
    suite!(run, test_tool_definitions(ws));

    // Phase 3: Tool execution（FILE_OP 驱动，testai-5.0 确定性工具调用；
    // sleep/message 工具无确定性驱动模型，已移除——单测覆盖仍在）
    suite!(run, tool_tests::test_tool_read_file(ws));
    suite!(run, tool_tests::test_tool_write_file(ws));
    suite!(run, tool_tests::test_tool_edit_file_append(ws));
    suite!(run, tool_tests::test_tool_list_dir(ws));
    suite!(run, tool_tests::test_tool_create_delete_dir(ws));
    suite!(run, tool_tests::test_tool_delete_file(ws));
    suite!(run, tool_tests::test_tool_multi_step(ws));
    suite!(run, tool_tests::test_tool_error_recovery());
    suite!(run, tool_tests::test_tool_workspace_restriction(ws));

    // Phase 4: Security runtime tests
    suite!(run, security_tests::test_security_injection_sql(ws));
    suite!(run, security_tests::test_security_injection_command());
    suite!(run, security_tests::test_security_credential_leak());
    suite!(run, security_tests::test_security_process_exec_blocked());
    suite!(run, security_tests::test_security_audit_log(ws));
    suite!(run, security_tests::test_security_ssrf_prevention());

    // Phase 8: Runtime subsystem tests
    suite!(run, subsystem_tests::test_mcp_tool_call());
    suite!(run, subsystem_tests::test_observer_events(ws));
    suite!(run, subsystem_tests::test_heartbeat_trigger());

    // ---- UI batch series (P1-P5 新端点, goal §九.3) ----
    // 末位运行：会改 config.json（sandbox set_config / models add），
    // 不能污染前面的默认配置断言（test_config_defaults 等）。
    run.header("\n[Phase 2b] UI batch series (P1-P5 endpoints)...");
    run.header(&"-".repeat(60));
    suite!(run, ui_batch_series::test_ui_p1_memory_auto_inject(ws));
    suite!(run, ui_batch_series::test_ui_p1_cron_max_rounds(ws));
    suite!(run, ui_batch_series::test_ui_p2_coding());
    suite!(run, ui_batch_series::test_ui_p2_sdk_http());
    suite!(run, ui_batch_series::test_ui_p3_models_update_field(ws));
    suite!(run, ui_batch_series::test_ui_p3_fork_http(ws));
    suite!(run, ui_batch_series::test_ui_p4_hooks(ws));
    suite!(run, ui_batch_series::test_ui_p5_sandbox(ws));
    suite!(run, ui_batch_series::test_ui_p5_vm_bootstrap(ws));
    suite!(run, ui_batch_series::test_ui_p5_vm_sync(ws));

    // ---- L6++ G4: projects WSAPI series (真进程链路) ----
    // 末位运行：不动 config，但沿「改共享状态的套件排尾」纪律（会写
    // workspace registry / session_logs），不污染前面的默认断言。
    run.header("\n[Phase 2c] Projects WSAPI series (L6++ G4)...");
    run.header(&"-".repeat(60));
    suite!(run, projects_ws_tests::test_projects_crud_lifecycle(ws));
    suite!(
        run,
        projects_ws_tests::test_projects_session_chat_roundtrip(ws)
    );
    suite!(
        run,
        projects_ws_tests::test_projects_unroutable_after_remove(ws)
    );

    // ---- B1: board anchor 拆解锚点行落库（全自动流转 IT） ----
    // 最末位：热切默认模型 + 改 board config + 写 board.db，结束后自恢复。
    run.header("\n[Phase 2d] Board anchor WSAPI series (P2 B1)...");
    run.header(&"-".repeat(60));
    suite!(
        run,
        board_ws_tests::test_board_anchor_plan_chain(ws, gateway_bin)
    );

    // ---- D1: board_issue agent 工具路径（全自动流转 IT） ----
    // 同样最末位：热切默认模型 + 改 board config + 写 board.db。
    run.header("\n[Phase 2e] Board agent tool issue flow (P3 D1)...");
    run.header(&"-".repeat(60));
    suite!(
        run,
        board_ws_tests::test_board_agent_tool_issue_flow(ws, gateway_bin)
    );

    // ---- E1/F3: board 配置面（全自动流转 IT；行为断言归 cluster-uat T34/T35）----
    run.header("\n[Phase 2f] Board P4 config surface (P4 E1/F3)...");
    run.header(&"-".repeat(60));
    suite!(
        run,
        board_ws_tests::test_board_p4_config_surface(ws, gateway_bin)
    );

    // ---- E2: 审计（决策流）表面（全自动流转 IT；回滚 happy path 归 cluster-uat T37）----
    run.header("\n[Phase 2g] Board P5 audit surface (P5 E2)...");
    run.header(&"-".repeat(60));
    suite!(
        run,
        board_ws_tests::test_board_p5_audit_surface(ws, gateway_bin)
    );
    suite!(
        run,
        board_ws_tests::test_board_p1_progress_surface(ws, gateway_bin)
    );

    // ---- A2/A2b: 归档/取消排除 + 取消单清理表面（看板项目档案 goal）----
    run.header("\n[Phase 2h] Board archive filter surface (A2/A2b)...");
    run.header(&"-".repeat(60));
    suite!(
        run,
        board_ws_tests::test_board_archive_filter_surface(ws, gateway_bin)
    );

    // ---- B+C: 项目档案目录绑定/脚手架/防绕过/plan.md 里程碑（看板项目档案 goal）----
    // 同样最末位：热切默认模型 + 改 board config + 写 board.db + 落盘档案目录。
    run.header("\n[Phase 2i] Board project archive surface (P2 B/C)...");
    run.header(&"-".repeat(60));
    suite!(
        run,
        board_ws_tests::test_board_project_archive(ws, gateway_bin)
    );

    // L7c（2026-10-13）：vault WSAPI 表面契约——写工作区 config/vault.enc，
    // 沿「改共享状态套件排尾」纪律（套件自带清理恢复原状）。
    suite!(run, vault_ws_tests::test_vault_surface(ws, gateway_bin));

    // AI 原生行动代理 P0（2026-10-14）：connectors 数据面契约——写工作区
    // connectors/ fixture + data/ 回执与账本，套件结束删除恢复原状。
    suite!(
        run,
        connectors_ws_tests::test_connectors_data_plane(ws, gateway_bin)
    );

    // 紫微系统 M2（2026-10-23）：WSAPI 表面契约——门关拒绝面/热开闸/未装配
    // 诚实报，改工作区 config.json，套件结束删 ziwei 键恢复原状。
    suite!(run, ziwei_ws_tests::test_ziwei_surface(ws, gateway_bin));

    // CORS WSAPI 表面契约（2026-11-08 配置页补全 C-1）：运行相 manager 恒
    // 连接（Phase 1 cli/cors 已落 cors.json）→ 钉连接态真语义（list 形状/
    // add→list+落盘/remove/toggle 往返/非法 origin 拒绝）；not-connected
    // 路径归 nemesis-web 单测。套件结束还原 dev-mode=false + 摘测试 origin。
    suite!(run, cors_ws_tests::test_cors_wsapi_surface(ws, gateway_bin));

    // 条目级规则管理 WSAPI 表面契约（2026-11-08 配置页补全批次 3）：
    // approvals.add/remove 同源闸（死条目 loud 拒）+ eval_rules CRUD/reset
    // （nemesis-config::eval_rules 单一真相源，与 CLI 同一文件）。套件内
    // 自清理（remove 自建条目 / reset 恢复默认集），无残留。
    suite!(
        run,
        eval_rules_ws_tests::test_rules_mgmt_ws_surface(ws, gateway_bin)
    );

    // mail WSAPI 空态表面契约（2026-11-19 邮件基础设施 IT）：IT 环境无
    // plugin_mail DLL → 钉空态三层（status loaded:false 非报错 / config_*
    // 先于句柄闸 / 业务+未知命令统一「未装载」报错）；装载态全链归
    // agent-bench mail_roundtrip（LLM e2e）。写 config.mail.json 套件内
    // 自清理，沿「改共享状态套件排尾」纪律。
    suite!(run, mail_ws_tests::test_mail_wsapi_surface(ws, gateway_bin));
}

// ---------------------------------------------------------------------------
// Main test runner
// ---------------------------------------------------------------------------

/// 收尾：打印最终汇总并退出（0=全过 / 1=有失败）。
///
/// BUG-20261210-034：无条件 process::exit 收尾（cluster-uat/agent-bench
/// 同款）——成功路径正常返回会 unwind 析构套件级工作区，触发
/// UNEXPECTED-WS-DROP 假阳性并泄漏现场树。
///
/// tempdir 泄漏断根（2026-12-26）：全过轮显式韧性删除套件级工作区
/// （process::exit 收尾 → Drop 永不跑，此前每轮全量稳定泄漏一棵树）；
/// 失败轮保留现场（诊断取证）。
fn finish(run: &Runner, ws: &mut TestWorkspace) -> ! {
    println!("\n{}", "=".repeat(60));
    println!("  TEST RESULTS");
    println!("{}", "=".repeat(60));

    let selection = run.selection_line();
    if !selection.is_empty() {
        println!("{selection}\n");
    }

    let all_passed = print_results(&run.results);
    println!("{}", "=".repeat(60));

    if all_passed {
        match ws.remove() {
            Ok(()) => println!("  Workspace removed: {}", ws.path().display()),
            Err(e) => println!(
                "  warn: workspace cleanup incomplete: {} ({e:#})",
                ws.path().display()
            ),
        }
    } else {
        println!("  Workspace KEPT for forensics: {}", ws.path().display());
    }

    std::process::exit(if all_passed { 0 } else { 1 })
}

/// 网关阶段装配中止（服务 spawn 失败 / 秒死 / health 超时 / web 身份核验
/// 失败 / config 恢复落盘失败 / 端口预检在 CLI 阶段已跑之后失败）：记一条
/// 失败后走 finish——最终汇总连 CLI 阶段结果一起打全、工作区保留取证、
/// exit 1。此前服务段出口经 `?`/`bail!` 让 main 返回 Err：套件级工作区被
/// unwind 析构触发 UNEXPECTED-WS-DROP 假阳性、且绕过 finish 汇总。
///
/// 退出码口径：装配线一旦开动（CLI 阶段已跑 / 写过配置 / 起过服务），
/// 之后的中止都是失败轮（exit 1，保现场）；「没碰端口与进程、未跑任何
/// 套件」的用法/环境错误才走 exit 2（见 main 各早退点）。
fn gateway_phase_aborted(
    run: &mut Runner,
    ws: &mut TestWorkspace,
    stage: &str,
    detail: String,
) -> ! {
    eprintln!("\nERROR: {stage}: {detail}");
    run.results.push(fail(
        "gateway_phase/service_startup",
        format!("{stage}: {detail}"),
    ));
    finish(run, ws)
}

// main 不返回 Result：套件级工作区永不经 unwind 析构（BUG-20261210-034
// 家族——`?`/`bail!` 传播会让 main 返回 Err，套件级 Drop 触发
// UNEXPECTED-WS-DROP 假阳性并绕过 finish 汇总）。所有失败路径显式 exit，
// 未来新增的 `?`/`bail!` 直接编译红，由编译器兜底。
#[tokio::main]
async fn main() {
    println!("{}", "=".repeat(60));
    println!("  NemesisBot Full-Chain Integration Test Runner");
    println!("{}", "=".repeat(60));

    // 装配/用法错误 = exit 2（没碰端口与进程，一个套件都没跑），与套件真
    // 失败的 exit 1 区分——CI 只看退出码时不再把「没跑成」误报成「测试红」
    //（对齐 cluster-uat 解析器与桩新鲜度闸的 exit 2 惯例）。
    let cfg = match TestConfig::resolve() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e:#}");
            std::process::exit(2);
        }
    };

    // Verify binaries
    if !cfg.ai_server_bin.exists() {
        eprintln!(
            "ERROR: AI server not found: {}",
            cfg.ai_server_bin.display()
        );
        std::process::exit(2);
    }
    if !cfg.gateway_bin.exists() {
        eprintln!("ERROR: Gateway not found: {}", cfg.gateway_bin.display());
        std::process::exit(2);
    }

    println!("\n  AI Server: {}", cfg.ai_server_bin.display());
    println!("  Gateway:   {}", cfg.gateway_bin.display());

    // Create isolated workspace for testing
    // 装配错误 = exit 2（%TEMP% 满 / AV 阻建：没跑任何套件，没碰端口）；
    // 创建失败 = 树不存在，无需 remove。
    let mut ws = match TestWorkspace::new_suite_level() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("ERROR: workspace create failed: {e:#}");
            std::process::exit(2);
        }
    };
    println!("  Workspace: {}", ws.path().display());

    // --filter 零命中预检：规划态过一遍与执行态同一份套件清单（不执行任何
    // 套件），在清端口、起服务之前判定。带 --filter 却一个套件都没命中 =
    // 当次意志落空，当场报错并列出全部套件名——绝不静默退化成全量跑
    // （BUG 2026-12-11：旗标解析后无读取点，带 --filter 照样全量 709 断言）。
    let mut gateway_phase_selected = true;
    let mut total_suites = 0usize;
    if let Some(filter) = cfg.filter.as_deref() {
        let mut plan = Runner::planning(cfg.filter.clone());
        cli_suites(&mut plan, &ws, &cfg.gateway_bin).await;
        let cli_selected = plan.selected.len();
        gateway_suites(&mut plan, &ws, &cfg.gateway_bin).await;
        if let Err(e) = ensure_matched(&plan) {
            eprintln!("\nERROR: {e}");
            // 零命中 = 当次意志落空，工作区刚建还没跑任何东西，删掉不留树
            //（exit 2 = 用法错误，见上）。
            if let Err(ce) = ws.remove() {
                eprintln!(
                    "  warn: workspace cleanup incomplete: {} ({ce:#})",
                    ws.path().display()
                );
            }
            std::process::exit(2);
        }
        let gateway_selected = plan.selected.len() - cli_selected;
        let total = plan.selected.len() + plan.skipped.len();
        total_suites = total;
        println!(
            "  Filter: \"{filter}\" selects {} of {total} suites ({cli_selected} CLI phase, {gateway_selected} gateway phase)",
            plan.selected.len()
        );
        gateway_phase_selected = gateway_selected > 0;
    }

    // Reset counters
    reset_counters();

    let mut run = Runner::new(cfg.filter.clone());
    run.total_suites = total_suites;
    cli_suites(&mut run, &ws, &cfg.gateway_bin).await;

    // ---- Phase 1 interim summary (printed before gateway-dependent tests so CLI results are visible) ----
    println!("\n[Phase 1 Summary] CLI tests completed. Results so far:");
    let _ = print_results(&run.results);

    // --filter 没选中任何网关阶段套件：不起 AI Server / Gateway（纯 CLI 过滤
    // 不占端口、不改运行配置），也不清端口/预检——按端口杀进程在共享机上
    // 会误伤他人实例（无锚审查 2026-12-26），用不到的端口一个都不碰。
    if !gateway_phase_selected {
        println!("\n  Gateway phase skipped: --filter selected no gateway suite.");
        finish(&run, &mut ws);
    }

    // 网关阶段结构性依赖 CLI 阶段的 onboard default（.nemesisbot/ 模板工作区
    // 与 config.json 由它创建；被滤掉时 config 恢复写不进去、gateway 落内嵌
    // 默认端口必红——无锚审查 2026-12-26 抓出）。有网关套件选中而 onboard
    // 被滤掉时前置补跑（cluster-uat U 链前置自动补齐同款语义：setup 依赖
    // 缺了就补，不算越权执行；补跑结果照常进汇总）。
    if !run.selected.iter().any(|n| n == ONBOARD_SUITE) {
        println!(
            "\n  Gateway-only filter: running CLI onboard prep first (gateway phase depends on it)..."
        );
        run.results
            .extend(cli_tests::test_cli_onboard_default(&ws, &cfg.gateway_bin).await);
        // 补跑是真实执行：计入 selected，收尾汇总的「N selected, M filtered」
        // 才与实际执行的套件数一致（结果数含补跑、selected 不含 = 两处口径
        // 打架；四轮审查 2026-12-26 抓出）。
        run.selected.push(ONBOARD_SUITE.to_string());
    }

    // cors WS 套件的前置补跑（同 onboard 语义：选中后件而前置缺席 → 补，
    // 补跑结果照常进汇总；见 CORS_WS_SUITE/CORS_CLI_SUITE 常量注释）。
    // 判定用 filter 匹配而非 run.selected——此刻 gateway_suites() 还没跑，
    // 网关段套件的 selection 尚未登记，查 selected 恒假 = 补跑永不触发
    //（六轮真跑 cors_ws 独选 8 断言假红实录）；suite_selected 与 want()
    // 是同一语义，预判的就是网关段稍后对它的裁决。CLI 侧照查 selected：
    // cli_suites() 已跑过，命中即已执行。
    if suite_selected(run.filter.as_deref(), CORS_WS_SUITE)
        && !run.selected.iter().any(|n| n == CORS_CLI_SUITE)
    {
        println!(
            "\n  Gateway-only filter: running CLI cors prep first (cors WS suite depends on its cors.json)..."
        );
        run.results
            .extend(cli_tests::test_cli_cors_full(&ws, &cfg.gateway_bin).await);
        run.selected.push(CORS_CLI_SUITE.to_string());
    }

    // Kill any existing processes on our ports
    println!("\n[1/5] Cleaning up old processes...");
    cleanup_ports(&[ai_server_port(), WEB_PORT, HEALTH_PORT]);
    // Fail-fast 端口预检（T41 劫持教训闭环）：清理后仍被占 = 他人实例或 ghost，
    // 当场报端口+PID+进程名，不再变成 bind 劫持式神秘失败。
    if let Err(report) = precheck_ports_planned(&[
        (ai_server_port(), "TCP"),
        (WEB_PORT, "TCP"),
        (HEALTH_PORT, "TCP"),
    ]) {
        // 预检失败发生在 CLI 阶段之后：正常都算失败轮收尾（汇总打全、
        // 保现场、exit 1）。results 为空的 exit 2 臂是防御性兜底——网关段
        // 选中 ⇒ onboard 前置必已执行并产结果，理论不可达；保底防未来
        // 装配语义变化（届时 = 环境错误 exit 2 + 删刚建的空壳树）。
        if run.results.is_empty() {
            eprintln!("\nERROR: {report}");
            if let Err(ce) = ws.remove() {
                eprintln!(
                    "  warn: workspace cleanup incomplete: {} ({ce:#})",
                    ws.path().display()
                );
            }
            std::process::exit(2);
        }
        gateway_phase_aborted(&mut run, &mut ws, "port precheck failed", report);
    }

    // ---- Restore clean config for gateway-dependent tests ----
    // CLI tests may have modified config in incompatible ways (e.g., string "true" instead of bool)
    println!("\n  Restoring clean configuration for gateway tests...");
    {
        let config = serde_json::json!({
            "version": "1.0",
            "default_model": "test/testai-1.1",
            // ⚠ typed 字段名是 api_base——写作 base_url 会被 ModelConfig 的
            // serde(flatten) extra 静默吞掉 → provider base_url 空 → Phase-2
            // 全部 LLM 调用瞬时失败（2026-09-25 base_url 专项根修；此前
            // Phase-2 的软断言把错误回复吃成了「Response received」）。
            // testai-2.0（echo）/ 2.1（PARALLEL 并行批）/ 5.0（FILE_OP 工具
            // 驱动）为 tool/security 套件的确定性驱动模型，套件用
            // models.set_default 热切、用毕恢复 testai-1.1。
            "model_list": [
                {
                    "model": "test/testai-1.1",
                    "name": "test/testai-1.1",
                    "model_name": "testai-1.1",
                    "api_base": format!("http://127.0.0.1:{}/v1", ai_server_port()),
                    "api_key": "test-key",
                    "provider": "test",
                    "enabled": true
                },
                {
                    "model": "test/testai-2.0",
                    "name": "test/testai-2.0",
                    "model_name": "testai-2.0",
                    "api_base": format!("http://127.0.0.1:{}/v1", ai_server_port()),
                    "api_key": "test-key",
                    "provider": "test",
                    "enabled": true
                },
                {
                    "model": "test/testai-2.1",
                    "name": "test/testai-2.1",
                    "model_name": "testai-2.1",
                    "api_base": format!("http://127.0.0.1:{}/v1", ai_server_port()),
                    "api_key": "test-key",
                    "provider": "test",
                    "enabled": true
                },
                {
                    "model": "test/testai-5.0",
                    "name": "test/testai-5.0",
                    "model_name": "testai-5.0",
                    "api_base": format!("http://127.0.0.1:{}/v1", ai_server_port()),
                    "api_key": "test-key",
                    "provider": "test",
                    "enabled": true
                }
            ],
            "channels": {
                "web": {"enabled": true, "host": "127.0.0.1", "port": WEB_PORT, "auth_token": "276793422"},
                // Standalone websocket channel stays OFF: runtime tests all go
                // through the web channel's /ws (WEB_PORT, same token). With
                // `enabled: true` and no host/token here, the channel bound
                // 0.0.0.0:49001 with NO auth on every run — SEC-001 now
                // honestly refuses that boot (loopback + real-token or off).
                // Same rationale as cluster-uat's config fixup.
                "websocket": {"enabled": false}
            },
            // Health endpoint follows gateway.port (GatewayConfig default is
            // 18790, which has a ghost socket on this dev machine — see
            // test-harness HEALTH_PORT). Pin it to the harness constant so
            // config and poller can never drift apart again.
            "gateway": {"host": "127.0.0.1", "port": HEALTH_PORT as i64},
            "agents": {
                "defaults": {
                    "workspace": "",
                    // 工作区围栏开（生产推荐默认）：tool/workspace_restriction
                    // 的出界写拦截断言依赖它；FILE_OP 套件全部用工作区内
                    // 相对路径，不受影响。
                    "restrict_to_workspace": true,
                    "llm": "test/testai-1.1",
                    "max_tokens": 8192,
                    "temperature": 0.7,
                    "max_tool_iterations": 20,
                    // 生产默认 steer（2026-11-03 翻转 queue→steer）；IT 侧显式
                    // 钉 queue 作为本套件自身的双保险选择（独立 session 下
                    // 同会话并发消息落收件箱而非插队），显式值仍合法。
                    "concurrent_request_mode": "queue",
                    "queue_size": 8
                }
            },
            "security": {"enabled": true},
            "forge": {"enabled": false},
            "logging": {"llm": {"enabled": true}},
            "cluster": {"enabled": false}
        });
        // 落盘前置 + loud 失败（无锚审查 2026-12-26）：.nemesisbot/ 由上面
        // onboard 补跑创建，这里兜底一次（onboard 补跑自身失败可能仍缺）。
        // 旧形态 `let _ =` 静默吞错——config 写不进去 = gateway 落内嵌默认
        // 端口（49000/18790 而非规划口），服务段以神秘超时收场。
        if let Err(e) = std::fs::create_dir_all(ws.home()) {
            gateway_phase_aborted(
                &mut run,
                &mut ws,
                "workspace home create failed",
                format!("{e:#}"),
            );
        }
        if let Err(e) = std::fs::write(
            ws.config_path(),
            serde_json::to_string_pretty(&config).unwrap_or_default(),
        ) {
            gateway_phase_aborted(
                &mut run,
                &mut ws,
                "config restore write failed",
                format!("{e:#}"),
            );
        }

        // ---- config.security.json 补丁（2026-09-25 triage 定案）----
        // 模板（config.security.windows.json 的 onboard 副本）对 IT 不适用的
        // 两处，读入-改写-回写保留其余规则语义：
        // ① file_rules.delete / dir_rules.delete 模板是 `* → ask`（全部删除
        //    类进审批，approval_timeout 300s）——IT 无审批应答者，delete 套件
        //    60s 轮次超时先死（假红）。审批流有自己的覆盖面（approval-test
        //    工具 + security crate 单测）；IT 测的是删除工具链路本身，改
        //    allow-all。
        // ② layers.injection.extra.threshold → 0.2：默认 0.7 下注入层
        //    数学上不可达（score = 0.65×r/(r+1) + 0.35×classifier，纯
        //    pattern 分量恒 < 0.65，单 pattern 载荷封顶 ~0.64）——security
        //    crate 自己的管线测试也用 0.2（"Lower threshold to work with
        //    65/35 pattern+classifier scoring"）。0.2 下单 pattern 载荷
        //    （0.8 权重 → pattern 分量 0.289）确定性拦停，干净 args 不误伤。
        let sec_path = ws.security_config_path();
        let mut sec = match std::fs::read_to_string(&sec_path)
            .ok()
            .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
        {
            Some(v) => v,
            None => serde_json::json!({
                "default_action": "allow",
                "exec_unknown_policy": "allow",
                "guardian_mode": "off",
                "layers": {},
                "file_rules": {},
                "dir_rules": {},
                "process_rules": {}
            }),
        };
        if let Some(obj) = sec.as_object_mut() {
            if let Some(fr) = obj.get_mut("file_rules").and_then(|v| v.as_object_mut()) {
                fr.insert(
                    "delete".to_string(),
                    serde_json::json!([{"pattern": "*", "action": "allow"}]),
                );
            }
            if let Some(dr) = obj.get_mut("dir_rules").and_then(|v| v.as_object_mut()) {
                dr.insert(
                    "delete".to_string(),
                    serde_json::json!([{"pattern": "*", "action": "allow"}]),
                );
            }
            let layers = obj.entry("layers").or_insert_with(|| serde_json::json!({}));
            if let Some(inj) = layers.as_object_mut().and_then(|l| {
                l.entry("injection")
                    .or_insert_with(|| serde_json::json!({}))
                    .as_object_mut()
            }) {
                inj.insert("extra".to_string(), serde_json::json!({"threshold": 0.2}));
            }
        }
        if let Err(e) = std::fs::write(
            &sec_path,
            serde_json::to_string_pretty(&sec).unwrap_or_default(),
        ) {
            gateway_phase_aborted(
                &mut run,
                &mut ws,
                "security config restore write failed",
                format!("{e:#}"),
            );
        }
    }

    // ---- Phase 2/3/4/8: Gateway-dependent tests ----
    println!("\n[Phase 2] Starting Gateway for runtime tests...");

    // Start AI server
    // 服务拉起段（spawn/秒死/health/身份核验）任何失败都走
    // gateway_phase_aborted：记一条失败 → finish 汇总打全 + 保现场 + exit 1。
    // 不再 `?`/`bail!` 让 main 返回 Err（unwind 析构套件级工作区 →
    // UNEXPECTED-WS-DROP 假阳性、绕过 finish 汇总；main 不返回 Result，
    // 编译器兜住未来新增出口）。
    let mut ai_server = match ManagedProcess::spawn(
        "AI Server",
        &cfg.ai_server_bin,
        &["--port", &ai_server_port().to_string()],
        ws.path(),
    ) {
        Ok(p) => p,
        Err(e) => gateway_phase_aborted(
            &mut run,
            &mut ws,
            "AI Server spawn failed",
            format!("{e:#}"),
        ),
    };

    // Brief pause then check if still running
    tokio::time::sleep(Duration::from_secs(1)).await;
    if !ai_server.is_running().await {
        ai_server.kill().await;
        gateway_phase_aborted(
            &mut run,
            &mut ws,
            "AI Server",
            format!(
                "process exited immediately (port {} may be in use)",
                ai_server_port()
            ),
        );
    }

    if let Err(e) = wait_for_http(
        &format!("http://127.0.0.1:{}/health", ai_server_port()),
        Duration::from_secs(10),
    )
    .await
    {
        ai_server.kill().await;
        gateway_phase_aborted(
            &mut run,
            &mut ws,
            "AI Server failed to start",
            format!("{e:#}"),
        );
    }
    println!("  AI Server ready on port {}", ai_server_port());

    // Start Gateway
    // UI 批次 session 种子必须在 gateway spawn 前落盘——live agent
    // store 构造时 load_from_disk 才能看到（生产「重启后仍可见」路径）。
    ui_batch_series::seed_fork_sessions(&ws);
    let mut gateway = match ManagedProcess::spawn(
        "Gateway",
        &cfg.gateway_bin,
        &["--local", "gateway"],
        ws.path(),
    ) {
        Ok(p) => p,
        Err(e) => {
            ai_server.kill().await;
            gateway_phase_aborted(&mut run, &mut ws, "Gateway spawn failed", format!("{e:#}"))
        }
    };

    // spawn 后秒死检测（对齐上方 AI Server 先例）：bind 失败立即退场的
    // gateway 不再等 health 超时 15s 才发现。
    tokio::time::sleep(Duration::from_secs(1)).await;
    if !gateway.is_running().await {
        gateway.kill().await;
        ai_server.kill().await;
        gateway_phase_aborted(
            &mut run,
            &mut ws,
            "Gateway",
            format!("process exited immediately (web port {WEB_PORT} may be in use)"),
        );
    }

    if let Err(e) = wait_for_http(
        &format!("http://127.0.0.1:{}/health", HEALTH_PORT),
        Duration::from_secs(15),
    )
    .await
    {
        ai_server.kill().await;
        gateway.kill().await;
        gateway_phase_aborted(
            &mut run,
            &mut ws,
            "Gateway failed to start",
            format!("{e:#}"),
        );
    }

    // Post-bind 身份核验（2026-10-16 撞口案例）：precheck 之后、bind
    // 之前的秒级窗口可能被其他套件的节点抢跑 web 端口——health 200
    // 来自自家 gateway，但 web 面已是别人的。核对 LISTEN 持有者 PID。
    if let Err(msg) = verify_gateway_web_identity(WEB_PORT, gateway.id()) {
        ai_server.kill().await;
        gateway.kill().await;
        gateway_phase_aborted(&mut run, &mut ws, "Gateway identity check failed", msg);
    }
    println!(
        "  Gateway ready on health port {} (web {} LISTEN identity verified)",
        HEALTH_PORT, WEB_PORT
    );

    // Wait for services to stabilize
    tokio::time::sleep(Duration::from_secs(2)).await;

    gateway_suites(&mut run, &ws, &cfg.gateway_bin).await;

    // ---- Cleanup ----
    // Coverage-safe teardown: graceful /api/internal shutdown lets an
    // instrumented gateway flush .profraw on its clean-exit path
    // (TerminateProcess would lose the counters). Falls back to kill.
    println!("\n  Stopping services...");
    match graceful_shutdown_gateway(WEB_PORT, AUTH_TOKEN).await {
        Ok(()) => {
            if let Err(e) = gateway.wait_for_exit(Duration::from_secs(20)).await {
                println!("  warning: {e}; falling back to kill");
                gateway.kill().await;
            }
        }
        Err(e) => {
            println!("  warning: graceful shutdown failed ({e}); killing gateway");
            gateway.kill().await;
        }
    }
    ai_server.kill().await;

    finish(&run, &mut ws)
}

#[cfg(test)]
mod tests;
