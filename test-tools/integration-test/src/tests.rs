//! runner 自身单测：命令行解析 / `--filter` 闸门 / 套件名派生 / 套件清单完备性。
//! 不起任何进程——规划态只走清单不执行套件。

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use test_harness::TestWorkspace;

use super::*;

fn args<const N: usize>(list: [&str; N]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn ok_result(name: &str) -> TestResult {
    TestResult {
        name: name.to_string(),
        passed: true,
        message: "ok".to_string(),
    }
}

// --- parse_cli ---

#[test]
fn cli_no_args_is_all_default() {
    assert_eq!(parse_cli(&[]).unwrap(), CliArgs::default());
}

#[test]
fn cli_flags_take_values() {
    let cli = parse_cli(&args([
        "--filter",
        "board",
        "--gateway",
        "C:/bin/nemesisbot.exe",
        "--ai-server",
        "C:/bin/testaiserver.exe",
    ]))
    .unwrap();
    assert_eq!(cli.filter.as_deref(), Some("board"));
    assert_eq!(
        cli.gateway_bin.as_deref(),
        Some(Path::new("C:/bin/nemesisbot.exe"))
    );
    assert_eq!(
        cli.ai_server_bin.as_deref(),
        Some(Path::new("C:/bin/testaiserver.exe"))
    );
}

#[test]
fn cli_flag_without_value_is_error_not_panic() {
    // 旧解析器对末位旗标直接读 args[i+1]——索引越界 panic（回归锁）。
    for flag in ["--filter", "--ai-server", "--gateway"] {
        let err = parse_cli(&args([flag])).unwrap_err().to_string();
        assert!(err.contains(flag), "{flag}: {err}");
    }
}

#[test]
fn cli_value_slot_occupied_by_next_flag_is_error() {
    // `--filter --gateway x`：取值位是下一个旗标 = 缺值，不能把旗标名当
    // filter 串（否则变成「零命中」，更糟的形态是静默吞掉下一个旗标）。
    assert!(parse_cli(&args(["--filter", "--gateway", "x"])).is_err());
    assert!(parse_cli(&args(["--gateway", "--filter", "board"])).is_err());
    assert!(parse_cli(&args(["--filter", ""])).is_err());
}

#[test]
fn cli_unknown_flag_is_error_not_silent_full_run() {
    // 旧解析器 `_ => {}` 静默忽略：拼错的旗标 = 静默全量跑（回归锁）。
    let err = parse_cli(&args(["--fitler", "board"]))
        .unwrap_err()
        .to_string();
    assert!(err.contains("--fitler"), "{err}");
    // 已移除的死旗标同样报错（解析后从无读取点，带与不带行为无异）。
    let err = parse_cli(&args(["--skip-long"])).unwrap_err().to_string();
    assert!(err.contains("--skip-long"), "{err}");
}

// --- 套件名 / 匹配 ---

#[test]
fn suite_name_is_module_path_over_function() {
    assert_eq!(
        suite_name_of("cli_tests::test_cli_version(ws, gateway_bin)"),
        "cli_tests/test_cli_version"
    );
    assert_eq!(
        suite_name_of("cli_tests :: board :: test_cli_issue_crud (ws, bin)"),
        "cli_tests/board/test_cli_issue_crud"
    );
    // 无参套件 = 裸函数名。
    assert_eq!(
        suite_name_of("test_health_endpoints()"),
        "test_health_endpoints"
    );
}

#[test]
fn filter_is_case_insensitive_substring() {
    assert!(suite_selected(None, "anything"));
    assert!(suite_selected(
        Some("board"),
        "cli_tests/board/test_cli_issue_crud"
    ));
    assert!(suite_selected(
        Some("BOARD"),
        "board_ws_tests/test_board_p5_audit_surface"
    ));
    assert!(!suite_selected(Some("nope"), "cli_tests/test_cli_version"));
}

// --- 闸门语义（宏 + Runner） ---

static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);
/// 三条闸门测试共享同一计数器，cargo 并行调度下会互相污染读数——整段
/// 串行（仓库 background_registry TEST_LOCK 同款纪律）。
static GATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn probe_a() -> Vec<TestResult> {
    PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
    vec![ok_result("probe_a/ok")]
}

async fn probe_b() -> Vec<TestResult> {
    PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
    vec![ok_result("probe_b/ok")]
}

#[tokio::test]
async fn gate_executes_only_selected_suites() {
    let _serial = GATE_LOCK.lock().await;
    PROBE_CALLS.store(0, Ordering::SeqCst);
    let mut run = Runner::new(Some("probe_a".to_string()));
    suite!(run, probe_a());
    suite!(run, probe_b());
    // 未命中的套件在执行前就被跳过（闭包体不进入）。
    assert_eq!(PROBE_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(run.results.len(), 1);
    assert_eq!(run.results[0].name, "probe_a/ok");
    assert_eq!(run.selected, vec!["probe_a".to_string()]);
    assert_eq!(run.skipped, vec!["probe_b".to_string()]);
    assert_eq!(
        run.selection_line(),
        "  Suites: 1 selected, 1 filtered out (--filter \"probe_a\")"
    );
}

#[tokio::test]
async fn no_filter_executes_everything() {
    let _serial = GATE_LOCK.lock().await;
    PROBE_CALLS.store(0, Ordering::SeqCst);
    let mut run = Runner::new(None);
    suite!(run, probe_a());
    suite!(run, probe_b());
    assert_eq!(PROBE_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(run.results.len(), 2);
    assert!(run.skipped.is_empty());
    assert_eq!(run.selection_line(), "");
}

#[test]
fn selection_line_aligns_total_with_preflight() {
    // 带 filter 且网关阶段整段跳过时，执行态没遍历那 54 个套件——收尾
    // 汇总的「滤掉数」必须按预检回填的全量总数算，不能只数本 runner 见过的。
    let mut run = Runner::new(Some("cli_version".to_string()));
    run.total_suites = 168;
    run.selected.push("cli_tests/test_cli_version".to_string());
    assert_eq!(
        run.selection_line(),
        "  Suites: 1 selected, 167 filtered out of 168 total (--filter \"cli_version\")"
    );
}

#[tokio::test]
async fn planning_registers_without_executing() {
    let _serial = GATE_LOCK.lock().await;
    PROBE_CALLS.store(0, Ordering::SeqCst);
    let mut plan = Runner::planning(Some("probe".to_string()));
    suite!(plan, probe_a());
    suite!(plan, probe_b());
    plan.header("planning stays silent");
    assert_eq!(PROBE_CALLS.load(Ordering::SeqCst), 0);
    assert!(plan.results.is_empty());
    assert_eq!(plan.selected.len(), 2);
    assert!(plan.skipped.is_empty());
}

#[test]
fn ensure_matched_passes_when_something_selected() {
    let mut plan = Runner::planning(Some("probe".to_string()));
    plan.selected.push("x/probe".to_string());
    plan.skipped.push("x/other".to_string());
    assert!(ensure_matched(&plan).is_ok());
}

// --- 真实套件清单（规划态，不执行） ---

/// 规划态过一遍真实套件清单：返回 (CLI 阶段命中数, 网关阶段命中数,
/// 全部命中名, 全部滤掉名)。`bin` 指向不存在的路径——规划态一旦执行了
/// 任何套件，这里就会以最刺眼的方式失败。
async fn plan_roster(filter: &str) -> (usize, usize, Vec<String>, Vec<String>) {
    let ws = TestWorkspace::new().expect("scratch workspace");
    let bin = Path::new("nemesisbot-must-never-be-executed-in-planning");
    let mut plan = Runner::planning(Some(filter.to_string()));
    cli_suites(&mut plan, &ws, bin).await;
    let cli_selected = plan.selected.len();
    gateway_suites(&mut plan, &ws, bin).await;
    (
        cli_selected,
        plan.selected.len() - cli_selected,
        plan.selected.clone(),
        plan.skipped.clone(),
    )
}

const NEVER_MATCHES: &str = "zzz_no_such_suite";

#[tokio::test]
async fn roster_names_are_unique_and_well_formed() {
    let (cli, gw, selected, skipped) = plan_roster(NEVER_MATCHES).await;
    assert!(selected.is_empty());
    assert_eq!((cli, gw), (0, 0));
    let mut names = skipped;
    // 清单规模下限：两个阶段函数都在（远大于任一单阶段的套件数）。
    assert!(names.len() > 150, "roster looks truncated: {}", names.len());
    let total = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), total, "duplicate suite names");
    for n in &names {
        assert!(
            !n.is_empty()
                && !n.contains("::")
                && !n.contains(' ')
                && !n.contains('(')
                && !n.contains("..")
                && !n.starts_with('/')
                && !n.ends_with('/'),
            "malformed suite name: {n:?}"
        );
    }
}

#[tokio::test]
async fn module_filter_keeps_whole_phase_groups() {
    // 按模块名过滤 = 整组保留（套件间有先后依赖时用这个粒度）。
    let (cli, gw, selected, _) = plan_roster("cli_tests/").await;
    assert!(cli > 0, "cli_tests group must exist");
    assert_eq!(gw, 0, "no gateway-phase suite lives under cli_tests");
    assert!(selected.iter().all(|n| n.starts_with("cli_tests/")));

    // 不分大小写；网关阶段独占的模块。
    let (cli, gw, selected, _) = plan_roster("BOARD_WS_TESTS").await;
    assert_eq!(cli, 0);
    assert!(gw > 0);
    assert!(selected.iter().all(|n| n.starts_with("board_ws_tests/")));

    // 子串横跨两个阶段：`board` 同时命中 CLI 的 board 子模块与 WSAPI 的 board 套件。
    let (cli, gw, _, _) = plan_roster("board").await;
    assert!(cli > 0 && gw > 0);
}

#[tokio::test]
async fn zero_hit_report_lists_every_suite() {
    let (_, _, _, skipped) = plan_roster(NEVER_MATCHES).await;
    let total = skipped.len();
    let mut plan = Runner::planning(Some(NEVER_MATCHES.to_string()));
    plan.skipped = skipped;
    let err = ensure_matched(&plan).unwrap_err().to_string();
    let mut lines = err.lines();
    let head = lines.next().unwrap();
    assert!(
        head.contains(&format!(
            "--filter \"{NEVER_MATCHES}\" matched 0 of {total} suites"
        )),
        "{head}"
    );
    // 首行之后一行一个套件名、按序、全量列出。
    let listed: Vec<&str> = lines.map(|l| l.trim_start()).collect();
    assert_eq!(listed.len(), total, "{err}");
    let mut sorted = listed.to_vec();
    sorted.sort_unstable();
    assert_eq!(listed, sorted, "listing must be sorted");
}

#[test]
fn every_suite_call_goes_through_the_gate() {
    // 清单完备性闸：两个阶段函数体内不得有绕过 `suite!` 的裸结果累积
    // （漏包一个 = --filter 对该套件失效、零命中预检也看不见它）。
    let src = include_str!("main.rs");
    let (_, phases) = src
        .split_once("async fn cli_suites(")
        .expect("cli_suites exists");
    let (phases, _) = phases
        .split_once("fn finish(")
        .expect("finish follows phases");
    assert!(
        !phases.contains(".extend("),
        "raw result accumulation outside the suite! gate"
    );
    // 四个 legacy 套件（定义在阶段函数之外）同样必须经闸门调用。
    for legacy in [
        "test_config_defaults",
        "test_config_deep",
        "test_health_endpoints",
        "test_tool_definitions",
    ] {
        assert!(
            phases.contains(&format!("suite!(run, {legacy}(")),
            "{legacy} not gated"
        );
    }
    // onboard 套件名常量与闸门调用点同源（网关阶段前置补跑用 ONBOARD_SUITE
    // 判定是否需要补跑；漂移 = 补跑永不触发，网关段独选过滤必红回归）。
    assert_eq!(
        crate::suite_name_of("cli_tests::test_cli_onboard_default(ws, gateway_bin)"),
        crate::ONBOARD_SUITE
    );
    assert!(
        phases.contains("suite!(run, cli_tests::test_cli_onboard_default(ws, gateway_bin))"),
        "onboard suite call must stay gated"
    );
    // cors 前置对同源 + 补跑接线在场（六轮复查 2026-12-26）：常量漂移或
    // 补跑块被删 = cors WS 独选过滤假红回归。
    assert_eq!(
        crate::suite_name_of("cors_ws_tests::test_cors_wsapi_surface(ws, gateway_bin)"),
        crate::CORS_WS_SUITE
    );
    assert_eq!(
        crate::suite_name_of("cli_tests::test_cli_cors_full(ws, gateway_bin)"),
        crate::CORS_CLI_SUITE
    );
    assert!(
        phases.contains("suite!(run, cors_ws_tests::test_cors_wsapi_surface(ws, gateway_bin))"),
        "cors ws suite call must stay gated"
    );
    assert!(
        phases.contains("suite!(run, cli_tests::test_cli_cors_full(ws, gateway_bin))"),
        "cors cli suite call must stay gated"
    );
    let main_src = include_str!("main.rs");
    assert!(
        main_src.contains("suite_selected(run.filter.as_deref(), CORS_WS_SUITE)")
            && main_src.contains("n == CORS_CLI_SUITE"),
        "cors precondition rerun wiring missing from main"
    );
}
