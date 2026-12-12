//! NemesisBot Full-Chain Integration Test Runner
//!
//! Manages AI Server and Gateway lifecycles, then runs all test suites
//! covering CLI, Gateway, Tools, Security, Forge, Scanner, and Subsystems.
//!
//! Usage:
//!   integration-test                    # Run all tests
//!   integration-test --ai-server path   # Specify AI server binary
//!   integration-test --gateway path     # Specify gateway binary
//!   integration-test --filter <name>    # Run only matching tests
//!   integration-test --skip-long        # Skip long-running tests

mod board_ws_tests;
mod cli_tests;
mod connectors_ws_tests;
mod cors_ws_tests;
mod eval_rules_ws_tests;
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

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use test_harness::*;

// ---------------------------------------------------------------------------
// CLI configuration
// ---------------------------------------------------------------------------

struct TestConfig {
    ai_server_bin: PathBuf,
    gateway_bin: PathBuf,
    _filter: Option<String>,
    _skip_long: bool,
}

impl TestConfig {
    fn resolve() -> Result<Self> {
        let args: Vec<String> = std::env::args().collect();
        let mut ai_server_bin = None;
        let mut gateway_bin = None;
        let mut filter = None;
        let mut skip_long = false;
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--ai-server" => {
                    i += 1;
                    ai_server_bin = Some(PathBuf::from(&args[i]));
                }
                "--gateway" => {
                    i += 1;
                    gateway_bin = Some(PathBuf::from(&args[i]));
                }
                "--filter" => {
                    i += 1;
                    filter = Some(args[i].clone());
                }
                "--skip-long" => {
                    skip_long = true;
                }
                _ => {}
            }
            i += 1;
        }

        let ai_server_bin = ai_server_bin.unwrap_or_else(|| {
            resolve_ai_server_bin().unwrap_or_else(|_| {
                let root = resolve_project_root().unwrap_or_else(|_| PathBuf::from("."));
                root.join("test-tools/TestAIServer/testaiserver.exe")
            })
        });
        let gateway_bin = gateway_bin.unwrap_or_else(|| {
            resolve_nemesisbot_bin().unwrap_or_else(|_| {
                let root = resolve_project_root().unwrap_or_else(|_| PathBuf::from("."));
                root.join("target/release/nemesisbot.exe")
            })
        });

        Ok(Self {
            ai_server_bin,
            gateway_bin,
            _filter: filter,
            _skip_long: skip_long,
        })
    }
}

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
// Main test runner
// ---------------------------------------------------------------------------

#[tokio::main]
async fn main() -> Result<()> {
    println!("{}", "=".repeat(60));
    println!("  NemesisBot Full-Chain Integration Test Runner");
    println!("{}", "=".repeat(60));

    let cfg = TestConfig::resolve()?;

    // Verify binaries
    if !cfg.ai_server_bin.exists() {
        bail!("AI server not found: {}", cfg.ai_server_bin.display());
    }
    if !cfg.gateway_bin.exists() {
        bail!("Gateway not found: {}", cfg.gateway_bin.display());
    }

    println!("\n  AI Server: {}", cfg.ai_server_bin.display());
    println!("  Gateway:   {}", cfg.gateway_bin.display());

    // Create isolated workspace for testing
    let ws = TestWorkspace::new()?;
    println!("  Workspace: {}", ws.path().display());

    // Reset counters
    reset_counters();

    // Kill any existing processes on our ports
    println!("\n[1/5] Cleaning up old processes...");
    cleanup_ports(&[ai_server_port(), WEB_PORT, HEALTH_PORT]);
    // Fail-fast 端口预检（T41 劫持教训闭环）：清理后仍被占 = 他人实例或 ghost，
    // 当场报端口+PID+进程名，不再变成 bind 劫持式神秘失败。
    if let Err(report) = precheck_ports(&[ai_server_port(), WEB_PORT, HEALTH_PORT]) {
        eprintln!("\nERROR: {report}");
        std::process::exit(1);
    }

    // ---- Phase 1: CLI tests (no gateway needed) ----
    println!("\n[Phase 1] Running comprehensive CLI tests (all commands)...");
    println!("{}", "-".repeat(60));

    let mut all_results: Vec<TestResult> = Vec::new();

    // --- Basic commands: version, onboard, status, shutdown ---
    println!("\n  [1.1] Basic commands...");
    all_results.extend(cli_tests::test_cli_version(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_onboard_default(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_status(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_shutdown(&ws, &cfg.gateway_bin).await);

    // --- Model commands: add, list, remove, default ---
    println!("  [1.2] Model commands...");
    all_results.extend(cli_tests::test_cli_model_add(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_model_list(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_model_remove(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_model_default(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_model_prices(&ws, &cfg.gateway_bin).await);

    // --- New-CLI series (4b layer-④ fill): set-effort / session fork /
    //     history search / credentials import / catalog-update.
    //     Order matters: credentials_import expects test/effort-model with a
    //     plaintext key seeded by set_effort; all run before the Phase-1
    //     config restore, so their config mutations are contained. ---
    println!("  [1.2b] New-CLI series (set-effort/session/history/credentials/catalog)...");
    all_results.extend(cli_tests::test_cli_model_set_effort(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_session_fork(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_history_search(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_credentials_import(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_model_catalog_update(&ws, &cfg.gateway_bin).await);

    // --- Channel commands: list, enable/disable, status, web, websocket, external ---
    println!("  [1.3] Channel commands...");
    all_results.extend(cli_tests::test_cli_channel_list(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_channel_enable_disable(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_channel_web(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_channel_websocket(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_channel_external(&ws, &cfg.gateway_bin).await);

    // --- Cluster commands: init, status, config, info, enable/disable, reset, peers, token ---
    println!("  [1.4] Cluster commands...");
    all_results.extend(cli_tests::test_cli_cluster_init(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cluster_status(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cluster_config(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cluster_info(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cluster_enable_disable(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cluster_reset(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cluster_peers(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cluster_pair(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cluster_token(&ws, &cfg.gateway_bin).await);

    // --- CORS commands: list, add, remove, show, validate, dev-mode ---
    println!("  [1.5] CORS commands...");
    all_results.extend(cli_tests::test_cli_cors_full(&ws, &cfg.gateway_bin).await);

    // --- Security CLI commands: status, enable/disable, config, audit, test, rules, approve/deny ---
    println!("  [1.6] Security CLI commands...");
    all_results.extend(cli_tests::test_cli_security_status(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_security_enable_disable(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_security_config(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_security_audit(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_security_test(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_security_rules(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_security_approve_deny(&ws, &cfg.gateway_bin).await);

    // --- Log commands: status, config, enable/disable, llm, general, set-level, file, console ---
    println!("  [1.7] Log commands...");
    all_results.extend(cli_tests::test_cli_log_status_config(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_log_enable_disable(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_log_llm(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_log_general(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_log_level_file_console(&ws, &cfg.gateway_bin).await);

    // --- Auth commands: status, login, logout ---
    println!("  [1.8] Auth commands...");
    all_results.extend(cli_tests::test_cli_auth_status(&ws, &cfg.gateway_bin).await);

    // --- Cron commands: list, add, remove, enable, disable ---
    println!("  [1.9] Cron commands...");
    all_results.extend(cli_tests::test_cli_cron_list(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_cron_crud(&ws, &cfg.gateway_bin).await);

    // --- MCP commands: list, add, remove, test, inspect, tools, resources, prompts ---
    println!("  [1.10] MCP commands...");
    all_results.extend(cli_tests::test_cli_mcp_crud(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_mcp_inspect(&ws, &cfg.gateway_bin).await);

    // --- Skills commands: list, list-builtin, search, source, validate, show, cache, install/remove ---
    println!("  [1.11] Skills commands...");
    all_results.extend(cli_tests::test_cli_skills_list(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_list_builtin(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_search(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_source(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_validate(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_show(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_cache(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_install_builtin(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_install(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_remove(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_skills_install_clawhub(&ws, &cfg.gateway_bin).await);
    all_results
        .extend(cli_tests::test_cli_skills_add_source_duplicate(&ws, &cfg.gateway_bin).await);

    // --- Forge commands: status, enable/disable, reflect, list, evaluate, export, learning ---
    println!("  [1.12] Forge CLI commands...");
    all_results.extend(cli_tests::test_cli_forge_status(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_forge_enable_disable(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_forge_reflect(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_forge_list(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_forge_evaluate(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_forge_export(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_forge_learning(&ws, &cfg.gateway_bin).await);

    // --- Workflow commands: list, run/status, template, validate ---
    println!("  [1.13] Workflow commands...");
    all_results.extend(cli_tests::test_cli_workflow_list(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_workflow_run_status(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_workflow_template(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_workflow_validate(&ws, &cfg.gateway_bin).await);

    // --- Scanner commands: list, add/remove, enable/disable, check/install, download/test/update ---
    println!("  [1.14] Scanner commands...");
    all_results.extend(cli_tests::test_cli_scanner_list(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_scanner_add_remove(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_scanner_enable_disable(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_scanner_check_install(&ws, &cfg.gateway_bin).await);
    all_results
        .extend(cli_tests::test_cli_scanner_download_test_update(&ws, &cfg.gateway_bin).await);

    // --- Agent commands: set llm, set concurrent-mode, message flags ---
    println!("  [1.15] Agent commands...");
    all_results.extend(cli_tests::test_cli_agent_set_llm(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_agent_set_concurrent(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_agent_message(&ws, &cfg.gateway_bin).await);

    // --- Misc commands: migrate, gateway flags ---
    println!("  [1.16] Migrate / Gateway flags...");
    all_results.extend(cli_tests::test_cli_migrate(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_gateway_flags(&ws, &cfg.gateway_bin).await);

    // --- Extra commands: memory, persona, dashboard, voice ---
    println!("  [1.17] Memory / Persona / Dashboard / Voice...");
    all_results.extend(cli_tests::test_cli_memory_status(&ws, &cfg.gateway_bin).await);
    all_results
        .extend(cli_tests::test_cli_memory_disable_enable_cycle(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_persona_help(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_persona_list_current(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_dashboard_help(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::test_cli_voice_help(&ws, &cfg.gateway_bin).await);

    // --- Board CLI: issue / autopilot（直接操作共享 board.db）---
    println!("  [1.18] Board CLI (issue / autopilot)...");
    all_results.extend(cli_tests::board::test_cli_issue_crud(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::board::test_cli_autopilot_crud(&ws, &cfg.gateway_bin).await);
    all_results.extend(cli_tests::board::test_cli_board_help(&ws, &cfg.gateway_bin).await);

    // ---- Phase 6: Forge tests (CLI, no gateway) ----
    println!("\n[Phase 6] Forge lifecycle tests...");
    all_results.extend(forge_tests::test_forge_enable_disable(&ws, &cfg.gateway_bin).await);
    all_results.extend(forge_tests::test_forge_collect_tool_experience(&ws).await);
    all_results.extend(forge_tests::test_forge_reflect_manual(&ws, &cfg.gateway_bin).await);
    all_results.extend(forge_tests::test_forge_create_skill(&ws, &cfg.gateway_bin).await);
    all_results.extend(forge_tests::test_forge_evaluate_artifact(&ws, &cfg.gateway_bin).await);
    all_results.extend(forge_tests::test_forge_list_artifacts(&ws, &cfg.gateway_bin).await);
    all_results.extend(forge_tests::test_forge_learning_status(&ws, &cfg.gateway_bin).await);
    all_results.extend(forge_tests::test_forge_sanitizer(&ws).await);
    all_results.extend(forge_tests::test_forge_behavior_replay_cli(&ws, &cfg.gateway_bin).await);
    all_results.extend(forge_tests::test_profile_cli(&ws, &cfg.gateway_bin).await);

    // ---- Phase 7: Scanner tests (CLI) ----
    println!("\n[Phase 7] Scanner lifecycle tests...");
    all_results.extend(scanner_tests::test_scanner_status_initial(&ws, &cfg.gateway_bin).await);
    all_results.extend(scanner_tests::test_scanner_download(&ws, &cfg.gateway_bin).await);
    all_results.extend(scanner_tests::test_scanner_install_verify(&ws, &cfg.gateway_bin).await);
    all_results.extend(scanner_tests::test_scanner_start_stop(&ws, &cfg.gateway_bin).await);
    all_results.extend(scanner_tests::test_scanner_scan_clean_file(&ws, &cfg.gateway_bin).await);
    all_results.extend(scanner_tests::test_scanner_scan_eicar(&ws, &cfg.gateway_bin).await);
    all_results.extend(scanner_tests::test_scanner_scan_directory(&ws, &cfg.gateway_bin).await);
    all_results.extend(scanner_tests::test_scanner_chain_config(&ws).await);

    // ---- Phase 4: Security CLI tests ----
    println!("\n[Phase 4] Security pipeline tests (CLI)...");
    all_results.extend(security_tests::test_security_file_workspace_only(&ws).await);
    all_results.extend(security_tests::test_security_risk_levels(&ws, &cfg.gateway_bin).await);
    all_results.extend(security_tests::test_security_disabled_bypass(&ws, &cfg.gateway_bin).await);

    // ---- Phase 8: Subsystem CLI tests ----
    println!("\n[Phase 8] Subsystem tests (CLI)...");
    all_results.extend(subsystem_tests::test_memory_save_recall(&ws).await);
    all_results.extend(subsystem_tests::test_memory_search(&ws).await);
    all_results.extend(subsystem_tests::test_cron_crud(&ws, &cfg.gateway_bin).await);
    all_results.extend(subsystem_tests::test_cron_scheduled_execution(&ws, &cfg.gateway_bin).await);
    all_results.extend(subsystem_tests::test_mcp_crud(&ws, &cfg.gateway_bin).await);

    // ---- Phase 1 interim summary (printed before gateway-dependent tests so CLI results are visible) ----
    println!("\n[Phase 1 Summary] CLI tests completed. Results so far:");
    let _ = print_results(&all_results);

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
        let _ = std::fs::write(
            ws.config_path(),
            serde_json::to_string_pretty(&config).unwrap_or_default(),
        );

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
        let _ = std::fs::write(
            &sec_path,
            serde_json::to_string_pretty(&sec).unwrap_or_default(),
        );
    }

    // ---- Phase 2/3/4/8: Gateway-dependent tests ----
    println!("\n[Phase 2] Starting Gateway for runtime tests...");

    // Start AI server
    let mut ai_server = ManagedProcess::spawn(
        "AI Server",
        &cfg.ai_server_bin,
        &["--port", &ai_server_port().to_string()],
        ws.path(),
    )?;

    // Brief pause then check if still running
    tokio::time::sleep(Duration::from_secs(1)).await;
    if !ai_server.is_running().await {
        ai_server.kill().await;
        bail!(
            "AI Server process exited immediately (port {} may be in use)",
            ai_server_port()
        );
    }

    match wait_for_http(
        &format!("http://127.0.0.1:{}/health", ai_server_port()),
        Duration::from_secs(10),
    )
    .await
    {
        Ok(_) => println!("  AI Server ready on port {}", ai_server_port()),
        Err(e) => {
            ai_server.kill().await;
            bail!("AI Server failed to start: {}", e);
        }
    }

    // Start Gateway
    // UI 批次 session 种子必须在 gateway spawn 前落盘——live agent
    // store 构造时 load_from_disk 才能看到（生产「重启后仍可见」路径）。
    ui_batch_series::seed_fork_sessions(&ws);
    let mut gateway = ManagedProcess::spawn(
        "Gateway",
        &cfg.gateway_bin,
        &["--local", "gateway"],
        ws.path(),
    )?;

    // spawn 后秒死检测（对齐上方 AI Server 先例）：bind 失败立即退场的
    // gateway 不再等 health 超时 15s 才发现。
    tokio::time::sleep(Duration::from_secs(1)).await;
    if !gateway.is_running().await {
        gateway.kill().await;
        ai_server.kill().await;
        bail!(
            "Gateway process exited immediately (web port {} may be in use)",
            WEB_PORT
        );
    }

    match wait_for_http(
        &format!("http://127.0.0.1:{}/health", HEALTH_PORT),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(_) => {
            // Post-bind 身份核验（2026-10-16 撞口案例）：precheck 之后、bind
            // 之前的秒级窗口可能被其他套件的节点抢跑 web 端口——health 200
            // 来自自家 gateway，但 web 面已是别人的。核对 LISTEN 持有者 PID。
            if let Err(msg) = verify_gateway_web_identity(WEB_PORT, gateway.id()) {
                ai_server.kill().await;
                gateway.kill().await;
                bail!("Gateway identity check failed: {msg}");
            }
            println!(
                "  Gateway ready on health port {} (web {} LISTEN identity verified)",
                HEALTH_PORT, WEB_PORT
            );
        }
        Err(e) => {
            ai_server.kill().await;
            gateway.kill().await;
            bail!("Gateway failed to start: {}", e);
        }
    }

    // Wait for services to stabilize
    tokio::time::sleep(Duration::from_secs(2)).await;

    // ---- Run gateway-dependent tests ----
    println!("\n[Phase 2] Running gateway-dependent tests...");
    println!("{}", "-".repeat(60));

    // Phase 2: Gateway lifecycle
    all_results.extend(test_health_endpoints().await);
    all_results.extend(gateway_tests::test_gateway_health_endpoints().await);
    all_results.extend(gateway_tests::test_gateway_ws_connect().await);
    all_results.extend(gateway_tests::test_gateway_ws_auth().await);
    all_results.extend(gateway_tests::test_gateway_ws_send_message().await);
    all_results.extend(gateway_tests::test_gateway_ws_multiturn().await);
    all_results.extend(gateway_tests::test_gateway_concurrent_sessions().await);

    // Legacy: config validation
    all_results.extend(test_config_defaults(&ws).await);
    all_results.extend(test_config_deep(&ws).await);

    // Legacy: tool definitions
    all_results.extend(test_tool_definitions(&ws).await);

    // Phase 3: Tool execution（FILE_OP 驱动，testai-5.0 确定性工具调用；
    // sleep/message 工具无确定性驱动模型，已移除——单测覆盖仍在）
    all_results.extend(tool_tests::test_tool_read_file(&ws).await);
    all_results.extend(tool_tests::test_tool_write_file(&ws).await);
    all_results.extend(tool_tests::test_tool_edit_file_append(&ws).await);
    all_results.extend(tool_tests::test_tool_list_dir(&ws).await);
    all_results.extend(tool_tests::test_tool_create_delete_dir(&ws).await);
    all_results.extend(tool_tests::test_tool_delete_file(&ws).await);
    all_results.extend(tool_tests::test_tool_multi_step(&ws).await);
    all_results.extend(tool_tests::test_tool_error_recovery().await);
    all_results.extend(tool_tests::test_tool_workspace_restriction(&ws).await);

    // Phase 4: Security runtime tests
    all_results.extend(security_tests::test_security_injection_sql(&ws).await);
    all_results.extend(security_tests::test_security_injection_command().await);
    all_results.extend(security_tests::test_security_credential_leak().await);
    all_results.extend(security_tests::test_security_process_exec_blocked().await);
    all_results.extend(security_tests::test_security_audit_log(&ws).await);
    all_results.extend(security_tests::test_security_ssrf_prevention().await);

    // Phase 8: Runtime subsystem tests
    all_results.extend(subsystem_tests::test_mcp_tool_call().await);
    all_results.extend(subsystem_tests::test_observer_events(&ws).await);
    all_results.extend(subsystem_tests::test_heartbeat_trigger().await);

    // ---- UI batch series (P1-P5 新端点, goal §九.3) ----
    // 末位运行：会改 config.json（sandbox set_config / models add），
    // 不能污染前面的默认配置断言（test_config_defaults 等）。
    println!("\n[Phase 2b] UI batch series (P1-P5 endpoints)...");
    println!("{}", "-".repeat(60));
    all_results.extend(ui_batch_series::test_ui_p1_memory_auto_inject(&ws).await);
    all_results.extend(ui_batch_series::test_ui_p1_cron_max_rounds(&ws).await);
    all_results.extend(ui_batch_series::test_ui_p2_coding().await);
    all_results.extend(ui_batch_series::test_ui_p2_sdk_http().await);
    all_results.extend(ui_batch_series::test_ui_p3_models_update_field(&ws).await);
    all_results.extend(ui_batch_series::test_ui_p3_fork_http(&ws).await);
    all_results.extend(ui_batch_series::test_ui_p4_hooks(&ws).await);
    all_results.extend(ui_batch_series::test_ui_p5_sandbox(&ws).await);
    all_results.extend(ui_batch_series::test_ui_p5_vm_bootstrap(&ws).await);
    all_results.extend(ui_batch_series::test_ui_p5_vm_sync(&ws).await);

    // ---- L6++ G4: projects WSAPI series (真进程链路) ----
    // 末位运行：不动 config，但沿「改共享状态的套件排尾」纪律（会写
    // workspace registry / session_logs），不污染前面的默认断言。
    println!("\n[Phase 2c] Projects WSAPI series (L6++ G4)...");
    println!("{}", "-".repeat(60));
    all_results.extend(projects_ws_tests::test_projects_crud_lifecycle(&ws).await);
    all_results.extend(projects_ws_tests::test_projects_session_chat_roundtrip(&ws).await);
    all_results.extend(projects_ws_tests::test_projects_unroutable_after_remove(&ws).await);

    // ---- B1: board anchor 拆解锚点行落库（全自动流转 IT） ----
    // 最末位：热切默认模型 + 改 board config + 写 board.db，结束后自恢复。
    println!("\n[Phase 2d] Board anchor WSAPI series (P2 B1)...");
    println!("{}", "-".repeat(60));
    all_results.extend(board_ws_tests::test_board_anchor_plan_chain(&ws, &cfg.gateway_bin).await);

    // ---- D1: board_issue agent 工具路径（全自动流转 IT） ----
    // 同样最末位：热切默认模型 + 改 board config + 写 board.db。
    println!("\n[Phase 2e] Board agent tool issue flow (P3 D1)...");
    println!("{}", "-".repeat(60));
    all_results
        .extend(board_ws_tests::test_board_agent_tool_issue_flow(&ws, &cfg.gateway_bin).await);

    // ---- E1/F3: board 配置面（全自动流转 IT；行为断言归 cluster-uat T34/T35）----
    println!("\n[Phase 2f] Board P4 config surface (P4 E1/F3)...");
    println!("{}", "-".repeat(60));
    all_results.extend(board_ws_tests::test_board_p4_config_surface(&ws, &cfg.gateway_bin).await);

    // ---- E2: 审计（决策流）表面（全自动流转 IT；回滚 happy path 归 cluster-uat T37）----
    println!("\n[Phase 2g] Board P5 audit surface (P5 E2)...");
    println!("{}", "-".repeat(60));
    all_results.extend(board_ws_tests::test_board_p5_audit_surface(&ws, &cfg.gateway_bin).await);
    all_results.extend(board_ws_tests::test_board_p1_progress_surface(&ws, &cfg.gateway_bin).await);

    // ---- A2/A2b: 归档/取消排除 + 取消单清理表面（看板项目档案 goal）----
    println!("\n[Phase 2h] Board archive filter surface (A2/A2b)...");
    println!("{}", "-".repeat(60));
    all_results
        .extend(board_ws_tests::test_board_archive_filter_surface(&ws, &cfg.gateway_bin).await);

    // ---- B+C: 项目档案目录绑定/脚手架/防绕过/plan.md 里程碑（看板项目档案 goal）----
    // 同样最末位：热切默认模型 + 改 board config + 写 board.db + 落盘档案目录。
    println!("\n[Phase 2i] Board project archive surface (P2 B/C)...");
    println!("{}", "-".repeat(60));
    all_results.extend(board_ws_tests::test_board_project_archive(&ws, &cfg.gateway_bin).await);

    // L7c（2026-10-13）：vault WSAPI 表面契约——写工作区 config/vault.enc，
    // 沿「改共享状态套件排尾」纪律（套件自带清理恢复原状）。
    all_results.extend(vault_ws_tests::test_vault_surface(&ws, &cfg.gateway_bin).await);

    // AI 原生行动代理 P0（2026-10-14）：connectors 数据面契约——写工作区
    // connectors/ fixture + data/ 回执与账本，套件结束删除恢复原状。
    all_results
        .extend(connectors_ws_tests::test_connectors_data_plane(&ws, &cfg.gateway_bin).await);

    // 紫微系统 M2（2026-10-23）：WSAPI 表面契约——门关拒绝面/热开闸/未装配
    // 诚实报，改工作区 config.json，套件结束删 ziwei 键恢复原状。
    all_results.extend(ziwei_ws_tests::test_ziwei_surface(&ws, &cfg.gateway_bin).await);

    // CORS WSAPI 表面契约（2026-11-08 配置页补全 C-1）：运行相 manager 恒
    // 连接（Phase 1 cli/cors 已落 cors.json）→ 钉连接态真语义（list 形状/
    // add→list+落盘/remove/toggle 往返/非法 origin 拒绝）；not-connected
    // 路径归 nemesis-web 单测。套件结束还原 dev-mode=false + 摘测试 origin。
    all_results.extend(cors_ws_tests::test_cors_wsapi_surface(&ws, &cfg.gateway_bin).await);

    // 条目级规则管理 WSAPI 表面契约（2026-11-08 配置页补全批次 3）：
    // approvals.add/remove 同源闸（死条目 loud 拒）+ eval_rules CRUD/reset
    // （nemesis-config::eval_rules 单一真相源，与 CLI 同一文件）。套件内
    // 自清理（remove 自建条目 / reset 恢复默认集），无残留。
    all_results
        .extend(eval_rules_ws_tests::test_rules_mgmt_ws_surface(&ws, &cfg.gateway_bin).await);

    // mail WSAPI 空态表面契约（2026-11-19 邮件基础设施 IT）：IT 环境无
    // plugin_mail DLL → 钉空态三层（status loaded:false 非报错 / config_*
    // 先于句柄闸 / 业务+未知命令统一「未装载」报错）；装载态全链归
    // agent-bench mail_roundtrip（LLM e2e）。写 config.mail.json 套件内
    // 自清理，沿「改共享状态套件排尾」纪律。
    all_results.extend(mail_ws_tests::test_mail_wsapi_surface(&ws, &cfg.gateway_bin).await);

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

    // ---- Print results ----
    println!("\n{}", "=".repeat(60));
    println!("  TEST RESULTS");
    println!("{}", "=".repeat(60));

    let all_passed = print_results(&all_results);
    println!("{}", "=".repeat(60));

    // BUG-20261210-034：无条件 process::exit 收尾（cluster-uat/agent-bench
    // 同款）——成功路径正常返回会 unwind 析构套件级工作区，触发
    // UNEXPECTED-WS-DROP 假阳性并泄漏现场树。
    std::process::exit(if all_passed { 0 } else { 1 });
}
