//! `requirement_dev::package` 独立单元测试（批 3 阶段 6 出包节点）。
//!
//! 覆盖：
//! - 三层打包脚本解析优先级（用户配置 > `docs/plan.md` > 技术栈自动兜底 > 诚实跳过）；
//! - 机器产物证据核验：退出码 0 但声明产物不存在/为空 → 硬 FAIL；真实存在 → 登记 SHA-256 与 asset 索引；
//! - 瞬时失败自动重试 1 次成功；
//! - 连续失败回退 `phase = Implementing` 并创建可见 `req_fix` 修复单（职能 `dev`）；
//! - 修复轮数达到 `MAX_FIX_ROUNDS`（3 轮）后停止回流并落 🛑 人工介入评论。

use std::path::Path;
use std::sync::{Arc, Mutex};

use nemesis_board::models::{IssueFilter, ProjectPhase};
use nemesis_board::{BoardStore, IssueStatus, PROJECT_TYPE_REQUIREMENT_DEV, REQ_FIX_ORIGIN_TYPE};
use nemesis_cluster::cluster::Cluster;

use super::*;
use crate::board::orchestration::requirement_dev::draft::PLAN_DOC_REL_PATH;
use crate::board::review::{
    BoardReviewDeps, ClusterNodeIdentity, PlaytestRegistry, SelfcheckRegistry,
};

fn make_test_deps() -> (tempfile::TempDir, BoardReviewDeps) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(BoardStore::open(&dir.path().join("board.db"), "NB").expect("open board"));
    let cluster = Arc::new(Cluster::new(nemesis_cluster::types::ClusterConfig {
        node_id: "pkg-master".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: "PkgMaster".to_string(),
    }));
    let deps = BoardReviewDeps {
        store,
        identity: Arc::new(ClusterNodeIdentity(cluster.clone())),
        workspace: dir.path().to_path_buf(),
        home: dir.path().to_path_buf(),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(Mutex::new(Vec::new())),
        selfcheck: SelfcheckRegistry::new(),
        playtest: PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };
    (dir, deps)
}

fn create_req_project(deps: &BoardReviewDeps, root: &Path) -> (nemesis_board::Project, PathBuf) {
    let proj_dir = root.join("proj-pkg");
    std::fs::create_dir_all(&proj_dir).expect("mkdir proj");
    let proj = deps
        .store
        .create_project(
            "打包示例项目",
            "构建产物测试",
            None,
            "",
            "产物可运行且无错误",
            Some(proj_dir.to_string_lossy().as_ref()),
            None,
            PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .expect("create project");
    (proj, proj_dir)
}

#[test]
fn resolve_package_script_respects_three_tier_priority() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proj = dir.path();

    // 层级 0：空目录 → None（诚实跳过）。
    assert!(resolve_package_script(proj, None).is_none());

    // 层级 3：Cargo.toml 存在 → 技术栈自动兜底。
    std::fs::write(proj.join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("cargo toml");
    let r3 = resolve_package_script(proj, None).expect("tier 3");
    assert_eq!(r3.command, "cargo build --release");
    assert!(matches!(r3.source, PackageScriptSource::TechStackAuto(_)));

    // 层级 2：docs/plan.md 有打包脚本 → 压过技术栈兜底。
    let plan_path = proj.join(PLAN_DOC_REL_PATH);
    std::fs::create_dir_all(plan_path.parent().unwrap()).expect("mkdir docs");
    std::fs::write(
        &plan_path,
        "# 方案\n\n## 打包脚本\n\n```sh\ncargo build --release --locked\n```\n",
    )
    .expect("write plan.md");
    let r2 = resolve_package_script(proj, None).expect("tier 2");
    assert_eq!(r2.source, PackageScriptSource::PlanDoc);
    assert_eq!(r2.command, "cargo build --release --locked");

    // 层级 1：显式用户脚本 → 压过 plan.md。
    let r1 = resolve_package_script(proj, Some("./scripts/pack.sh")).expect("tier 1");
    assert_eq!(r1.source, PackageScriptSource::UserConfig);
    assert_eq!(r1.command, "./scripts/pack.sh");
}

#[test]
fn package_stage_honestly_skips_when_no_script_or_manifest() {
    let (dir, deps) = make_test_deps();
    let (proj, proj_dir) = create_req_project(&deps, dir.path());

    let outcome = run_package_stage_with_runner(&deps, proj.id, None, |_wd, _cmd| {
        panic!("无脚本时不应调用命令执行器");
    })
    .expect("skip ok");

    match outcome {
        PackageOutcome::Skipped(m) => {
            assert!(m.skipped);
            assert!(m.artifacts.is_empty());
        }
        other => panic!("期望 Skipped，实际: {other:?}"),
    }
    assert!(
        proj_dir.join(PACKAGE_MANIFEST_REL_PATH).is_file(),
        "跳过也应落盘清单供后续环节自省"
    );
}

#[test]
fn package_stage_verifies_declared_artifact_exists_and_registers_asset() {
    let (dir, deps) = make_test_deps();
    let (proj, proj_dir) = create_req_project(&deps, dir.path());

    // 写入明确打包脚本到 docs/plan.md。
    let plan_path = proj_dir.join(PLAN_DOC_REL_PATH);
    std::fs::create_dir_all(plan_path.parent().unwrap()).expect("mkdir docs");
    std::fs::write(&plan_path, "## 打包脚本\n```sh\nbuild-release\n```\n").expect("plan");

    let mut calls = 0usize;
    let outcome = run_package_stage_with_runner(&deps, proj.id, None, |wd, _cmd| {
        calls += 1;
        let dist = wd.join("dist");
        std::fs::create_dir_all(&dist).expect("mkdir dist");
        std::fs::write(dist.join("app.bin"), b"binary-payload-v1").expect("write artifact");
        Ok(CommandRunOutput {
            exit_code: 0,
            stdout: "Build OK\nARTIFACT: dist/app.bin\n".to_string(),
            stderr: String::new(),
            timed_out: false,
        })
    })
    .expect("package ok");

    assert_eq!(calls, 1, "首次成功不应重试");
    match outcome {
        PackageOutcome::Succeeded(m) => {
            assert!(!m.skipped);
            assert_eq!(m.artifacts.len(), 1);
            assert_eq!(m.artifacts[0].rel_path, "dist/app.bin");
            assert_eq!(m.artifacts[0].size, b"binary-payload-v1".len() as u64);
            assert_eq!(m.artifacts[0].sha256.len(), 64);
            assert!(
                m.artifacts[0].asset_ref.is_some(),
                "已核验制品应同步登记进 board asset 索引"
            );
        }
        other => panic!("期望 Succeeded，实际: {other:?}"),
    }
    // 盘上清单 serde 反序列化往返（落盘字节可解析回类型化清单）。
    let manifest_path = proj_dir.join(PACKAGE_MANIFEST_REL_PATH);
    let raw = std::fs::read_to_string(&manifest_path).expect("read manifest");
    let loaded: PackageManifest = serde_json::from_str(&raw).expect("manifest round-trip");
    assert_eq!(loaded.artifacts.len(), 1);
}

#[test]
fn package_stage_fails_when_declared_artifact_is_missing_even_with_exit_zero() {
    let (dir, deps) = make_test_deps();
    let (proj, _proj_dir) = create_req_project(&deps, dir.path());

    let mut calls = 0usize;
    let outcome = run_package_stage_with_runner(&deps, proj.id, Some("fake-pack"), |_wd, _cmd| {
        calls += 1;
        Ok(CommandRunOutput {
            exit_code: 0,
            stdout: "ARTIFACT: dist/ghost-not-created.bin\n".to_string(),
            stderr: String::new(),
            timed_out: false,
        })
    })
    .expect("handled failure");

    assert_eq!(
        calls,
        1 + PACKAGE_MAX_TRANSIENT_RETRIES,
        "机器证据核验失败也应走 1 次重试后再回流开发"
    );
    match outcome {
        PackageOutcome::RoutedToFix { fix_issue, reason } => {
            assert_eq!(fix_issue.required_profession.as_deref(), Some("dev"));
            assert_eq!(
                fix_issue.origin.as_ref().map(|o| o.origin_type.as_str()),
                Some(REQ_FIX_ORIGIN_TYPE)
            );
            assert!(reason.contains("不存在于磁盘"));
        }
        other => panic!("期望 RoutedToFix，实际: {other:?}"),
    }
    let p_after = deps.store.get_project(proj.id).expect("project");
    assert_eq!(p_after.phase, ProjectPhase::Implementing.as_str());
}

#[test]
fn package_stage_retries_once_on_transient_failure_then_succeeds() {
    let (dir, deps) = make_test_deps();
    let (proj, _proj_dir) = create_req_project(&deps, dir.path());

    let mut calls = 0usize;
    let outcome = run_package_stage_with_runner(&deps, proj.id, Some("flaky-pack"), |wd, _cmd| {
        calls += 1;
        if calls == 1 {
            return Ok(CommandRunOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: "transient network glitch".to_string(),
                timed_out: false,
            });
        }
        std::fs::create_dir_all(wd.join("out")).expect("mkdir out");
        std::fs::write(wd.join("out/pkg.tar"), b"ok-bytes").expect("write pkg");
        Ok(CommandRunOutput {
            exit_code: 0,
            stdout: "ARTIFACT: out/pkg.tar\n".to_string(),
            stderr: String::new(),
            timed_out: false,
        })
    })
    .expect("retry ok");

    assert_eq!(calls, 2);
    assert!(matches!(outcome, PackageOutcome::Succeeded(_)));
}

#[test]
fn package_stage_exhausts_fix_budget_after_three_rounds_and_stops_for_human() {
    let (dir, deps) = make_test_deps();
    let (proj, _proj_dir) = create_req_project(&deps, dir.path());
    let system = Actor::system("board");

    // 连续 3 轮失败，各自派生 1 张 req_fix 修复单并模拟完成。
    for round in 1..=MAX_FIX_ROUNDS {
        let out =
            run_package_stage_with_runner(&deps, proj.id, Some("broken-pack"), |_wd, _cmd| {
                Ok(CommandRunOutput {
                    exit_code: 2,
                    stdout: String::new(),
                    stderr: format!("compile error round {round}"),
                    timed_out: false,
                })
            })
            .expect("routed");
        let PackageOutcome::RoutedToFix { fix_issue, .. } = out else {
            panic!("第 {round} 轮在预算内应派生修复单");
        };
        deps.store
            .transition_issue(fix_issue.id, IssueStatus::Done, &system)
            .expect("close fix");
    }

    // 第 4 轮失败 → 超过 MAX_FIX_ROUNDS，必须停车交人，不再建第 4 张 req_fix。
    let out4 = run_package_stage_with_runner(&deps, proj.id, Some("broken-pack"), |_wd, _cmd| {
        Ok(CommandRunOutput {
            exit_code: 2,
            stdout: String::new(),
            stderr: "still broken".to_string(),
            timed_out: false,
        })
    })
    .expect("exhausted");

    assert!(
        matches!(out4, PackageOutcome::ExhaustedHuman { .. }),
        "超 3 轮修复上限必须停车转人工，实际: {out4:?}"
    );
    let fixes: Vec<_> = deps
        .store
        .list_issues(&IssueFilter {
            project_id: Some(proj.id),
            ..Default::default()
        })
        .expect("list")
        .into_iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == REQ_FIX_ORIGIN_TYPE)
        })
        .collect();
    assert_eq!(fixes.len(), MAX_FIX_ROUNDS, "超预算后不得再新建 req_fix 单");
}

/// BUG-20261220-016 回归锁：超时臂必须树杀——打包命令经 cmd /C / sh -c
/// 包装，孙进程（powershell/sleep）只杀直接子进程会留孤儿。孙进程自报
/// PID 落盘（免镜像名扫描歧义），超时后轮询判死（cov_more_tests 同款
/// 技法）。测试时长 ≈ 8s 预算 + 传播轮询。
#[test]
fn run_package_command_timeout_kills_grandchild_tree() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("gc.pid");
    let pidfile_str = pidfile.to_string_lossy().to_string();
    let cmd = if cfg!(windows) {
        // 孙进程 = powershell：Set-Content 直接绑定 -Value $PID 落盘再长眠。
        // 命令形态三约束（V1 探针实证形态）：免双引号/管道（run_package_command
        // 经 args() 传串，Rust 转义把 `"` 变 `\"`，cmd 不认——anchor.rs
        // raw_arg 注释同因；外层引号由 cmd 按两引号无特殊字符规则剥离）；
        // Set-Content **必须带 -Value**（缺省等 pipeline 输入——独立语句
        // `;` 不进管道，零报错零落盘）；PS 单引号路径由 PS 自行解析。
        format!(
            "powershell -NoProfile -Command Set-Content -LiteralPath '{}' -Value $PID ; Start-Sleep -Seconds 300",
            pidfile_str
        )
    } else {
        // 孙进程 = 后台 sleep；$! 即其 PID。
        format!("sleep 300 & echo $! > '{}'; wait", pidfile_str)
    };
    let out = run_package_command(dir.path(), &cmd, 8).expect("打包命令执行不应返回 Err");
    assert!(out.timed_out, "长眠孙进程必须在 8s 预算内被判超时");
    assert_eq!(out.exit_code, -1, "超时退出码 = -1");

    // 等孙进程把 PID 落盘（powershell 冷启动可到秒级；拿不到 = 环境问题，
    // 诚实报错不做假绿）。
    let mut pid: Option<u32> = None;
    for _ in 0..30 {
        if let Ok(s) = std::fs::read_to_string(&pidfile) {
            pid = s.trim().parse().ok();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let gc_pid = pid.unwrap_or_else(|| {
        panic!(
            "孙进程 PID 未落盘（{:?} 不存在）——解释器未在预算内启动，环境不具备该测试前提",
            pidfile
        )
    });

    // 树杀后孙进程必须死（轮询给 taskkill/kill 一点传播时间）。
    let mut dead = false;
    for _ in 0..50 {
        if !process_alive(gc_pid) {
            dead = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(dead, "超时后孙进程 pid={} 仍存活——树杀未落地", gc_pid);
}

/// BUG-20261220-017 回归锁：正常退出臂排水必须有界——后台化孙进程
/// （`start /B` / `&`）持住管道写端、主 shell 立即退出时，裸 join()
/// 会无限阻塞（超时契约被正常退出路径绕过；实机定罪探针：cmd 100ms
/// 退出后读线程 10s 仍阻塞）。修复后 2s×2 宽限内诚实放弃 + stderr
/// 注记。放弃排水 = 不杀，孙进程 ~15s 后自然退出（瞬态孤儿可接受）。
#[test]
fn run_package_command_normal_exit_drain_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = if cfg!(windows) {
        // 免双引号/管道形态（args() 转义约束同 BUG-016 锁）。
        "start /B powershell -NoProfile -Command Start-Sleep -Seconds 15".to_string()
    } else {
        "sleep 15 & echo started".to_string()
    };
    let t0 = std::time::Instant::now();
    let out = run_package_command(dir.path(), &cmd, 8).expect("打包命令执行不应返回 Err");
    let elapsed = t0.elapsed();
    assert!(!out.timed_out, "cmd/sh 正常退出，不应误判超时");
    assert_eq!(out.exit_code, 0, "start /B 形态 cmd 立即退出 code 0");
    // 有界性：修复前裸 join 会等满孙进程 15s 才返回；修复后宽限上限
    // 2s×2（+启动开销）必须 <10s——10s 与孙进程 15s 之间留判别带。
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "正常退出应在排水宽限上限内返回（实际 {:?}）——排水护栏失效",
        elapsed
    );
    assert!(
        out.stderr.contains("排水超宽限"),
        "放弃排水时必须诚实注记输出不完整，实际 stderr: {:?}",
        out.stderr
    );
}

/// 平台进程存活检查（locale 无关；cov_more_tests / background_registry
/// tests 同款模式）。
#[cfg(target_os = "windows")]
fn process_alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/FO", "CSV", "/NH", "/FI", &format!("PID eq {}", pid)])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{}\"", pid))
}

#[cfg(not(target_os = "windows"))]
fn process_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

/// BUG-20261221-024 回归锁（引号实证，anchor `exec_anchor_quoted_command_runs`
/// 同型）：带内嵌引号的打包命令经 raw_arg 原样到达 cmd——旧 args() 转义把
/// `"` 变 `\"`，cmd 不认，`findstr /C:"..."` 形态假 FAIL。
#[test]
fn run_package_command_quoted_command_runs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("RESULT.md"), "E2E4-EXEC-OK\n2026-12-21\n").unwrap();
    let command = if cfg!(windows) {
        "findstr /C:\"E2E4-EXEC-OK\" RESULT.md"
    } else {
        "grep \"E2E4-EXEC-OK\" RESULT.md"
    };
    let out = run_package_command(dir.path(), command, 30).expect("打包命令执行不应返回 Err");
    assert_eq!(
        out.exit_code, 0,
        "带引号打包命令应原样到达 shell 并通过（stdout: {:?} stderr: {:?}）",
        out.stdout, out.stderr
    );
}

/// BUG-20261221-024 回归锁（env 凭据剥离，anchor
/// `exec_anchor_env_sanitized_secret_namespace_stripped` 同型差分设计）：
/// 打包命令是 LLM 起草产物，`%VAR%`/`$VAR` 展开可经 stdout 摘要进评论
/// 外泄凭据；剥离后敏感命名空间拿不到值，非敏感名照常展开（管线对照）。
#[test]
fn run_package_command_env_sanitized_secret_namespace_stripped() {
    let dir = tempfile::tempdir().unwrap();
    const SECRET_VAR: &str = "NEMESISBOT_TEST_SECRET_R6457";
    const SECRET_VAL: &str = "SUP3RSECRET6457";
    const PLAIN_VAR: &str = "PKG_PLAIN_R6457";
    const PLAIN_VAL: &str = "PLAINOK6457";
    // SAFETY: 进程内唯一名变量，其他测试不读这两个名字；用后即移。
    unsafe {
        std::env::set_var(SECRET_VAR, SECRET_VAL);
        std::env::set_var(PLAIN_VAR, PLAIN_VAL);
    }
    let (command, secret_literal) = if cfg!(windows) {
        // cmd：设置变量展开为值；剥离后未设置变量按字面回显。
        (
            format!("echo {PLAIN_VAR}-%{PLAIN_VAR}%-%{SECRET_VAR}%"),
            format!("%{SECRET_VAR}%"),
        )
    } else {
        // sh：未设置变量展开为空串（引号防 set -u 环境炸场）。
        (
            format!("echo {PLAIN_VAR}-\"${PLAIN_VAR}\"-\"${SECRET_VAR}\""),
            String::new(),
        )
    };
    let out = run_package_command(dir.path(), &command, 30).expect("打包命令执行不应返回 Err");
    unsafe {
        std::env::remove_var(SECRET_VAR);
        std::env::remove_var(PLAIN_VAR);
    }
    assert!(
        out.stdout.contains(PLAIN_VAL),
        "非敏感名变量应照常展开（管线健康对照）：{:?}",
        out.stdout
    );
    assert!(
        !out.stdout.contains(SECRET_VAL),
        "敏感命名空间值经剥离闸不得进打包输出：{:?}",
        out.stdout
    );
    if cfg!(windows) {
        assert!(
            out.stdout.contains(&secret_literal),
            "剥离后未设置变量应按字面回显（证明 cmd 展开真发生了但拿不到值）：{:?}",
            out.stdout
        );
    }
}

/// BUG-20261221-025 回归锁：persist_manifest 写盘失败必须如实返回 false——
/// 旧形态 `let _ = std::fs::write` 静默吞错，出包评论无条件宣称「清单已落盘」。
/// 失败注入：项目路径本身是普通文件 → helper 的 docs/ 子目录 mkdir 必败。
#[test]
fn persist_manifest_write_failure_returns_false() {
    let (dir, deps) = make_test_deps();
    let fake_proj = dir.path().join("not-a-dir");
    std::fs::write(&fake_proj, b"plain file blocks subdirectory mkdir").expect("blocker file");
    let manifest = PackageManifest {
        project_id: 991,
        skipped: true,
        skip_reason: Some("test".to_string()),
        script_source: None,
        command: None,
        working_dir: Some(fake_proj.to_string_lossy().to_string()),
        exit_code: 0,
        artifacts: Vec::new(),
        commit_sha: None,
        created_at_ms: 0,
    };
    let ok = persist_manifest(&deps, &fake_proj, 1, &manifest);
    assert!(!ok, "写盘失败必须返回 false，不得静默吞错");
}

/// BUG-20261221-025 回归锁（成功臂契约）：出包成功时清单原子在盘可解析，
/// 且步骤 6 载体单（缺席回落伞单）评论如实携带「清单已落盘」断言——
/// 评论断言与盘上真相绑定（写失败臂为 ⚠ 注记，失败分支由
/// persist_manifest_write_failure_returns_false 锁定）。
#[test]
fn package_stage_success_comment_claims_manifest_on_disk() {
    let (dir, deps) = make_test_deps();
    let (proj, proj_dir) = create_req_project(&deps, dir.path());

    let plan_path = proj_dir.join(PLAN_DOC_REL_PATH);
    std::fs::create_dir_all(plan_path.parent().unwrap()).expect("mkdir docs");
    std::fs::write(&plan_path, "## 打包脚本\n```sh\necho pkg-r6458\n```\n").expect("plan");

    let outcome = run_package_stage_with_runner(&deps, proj.id, None, |wd, _cmd| {
        let dist = wd.join("dist");
        std::fs::create_dir_all(&dist).expect("mkdir dist");
        std::fs::write(dist.join("app.bin"), b"payload-r6458").expect("write artifact");
        Ok(CommandRunOutput {
            exit_code: 0,
            stdout: "ARTIFACT: dist/app.bin\n".to_string(),
            stderr: String::new(),
            timed_out: false,
        })
    })
    .expect("package ok");
    assert!(matches!(outcome, PackageOutcome::Succeeded(_)));

    // 清单在盘且 serde 往返可解析（原子写落盘字节完整）。
    let raw = std::fs::read_to_string(proj_dir.join(PACKAGE_MANIFEST_REL_PATH))
        .expect("manifest on disk");
    serde_json::from_str::<PackageManifest>(&raw).expect("manifest parses");

    // 项目内全部载体单评论扫描：必须有一条如实断言「清单已落盘」。
    let issues = deps
        .store
        .list_issues(&IssueFilter {
            project_id: Some(proj.id),
            ..Default::default()
        })
        .expect("list issues");
    assert!(
        issues.iter().any(|i| deps
            .store
            .list_comments(i.id)
            .unwrap_or_default()
            .iter()
            .any(|c| c.content.contains("清单已落盘"))),
        "成功臂评论必须如实断言清单已落盘"
    );
}

/// BUG-20261223-026 回归锁（anchor `kill_tree_guard_outlasts_slow_tree_kill`
/// 同型）：树杀护栏必须容得下「先枚举整棵树、收尾才下杀」的 taskkill /T
/// 在高负载下的运行时长。慢替身 = 延迟 ~3s 后才执行真 taskkill：护栏过短
/// → 替身被中止 → 调用方紧随的直杀只杀包装 shell → 孙进程存活（修复前
/// 红实证）；护栏放宽 → 替身跑完 → 整棵树死亡。
#[cfg(windows)]
#[test]
fn kill_tree_guard_outlasts_slow_tree_kill() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    // 与 run_package_command 同型：cmd /C 包装，真实工作进程是孙进程。
    let mut cmd = std::process::Command::new("cmd");
    cmd.arg("/C").arg(
        "powershell -NoProfile -Command Set-Content -LiteralPath 'gc.pid' -Value $PID ; Start-Sleep -Seconds 300",
    );
    cmd.current_dir(ws)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    let mut root = cmd.spawn().expect("spawn root wrapper");
    let root_pid = root.id();

    // 等孙进程落盘 PID（拿不到 = 环境不具备前提，诚实 panic 不假绿）。
    let pidfile = ws.join("gc.pid");
    let mut gc_pid: Option<u32> = None;
    for _ in 0..100 {
        if let Ok(s) = std::fs::read_to_string(&pidfile)
            && let Ok(p) = s.trim().parse::<u32>()
        {
            gc_pid = Some(p);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let Some(gc_pid) = gc_pid else {
        super::kill_tree_bounded(root_pid, super::tree_kill_command);
        let _ = root.kill();
        let _ = root.wait();
        panic!("孙进程 PID 未落盘（{pidfile:?}）——环境不具备该测试前提");
    };

    // 慢替身：~3s 延迟后才执行真 taskkill /T（目标 = root 的子树，替身自身
    // 不在其中）。替身被中止时其 ping 延迟子进程 ≤3s 自行退出。
    let stand_in = |pid: u32| {
        let line = format!(
            "%SystemRoot%\\System32\\ping.exe -n 4 127.0.0.1 > NUL & %SystemRoot%\\System32\\taskkill.exe /T /F /PID {pid}"
        );
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").raw_arg(line).creation_flags(CREATE_NO_WINDOW);
        c
    };
    let started = std::time::Instant::now();
    super::kill_tree_bounded(root_pid, stand_in);
    let waited = started.elapsed();
    // 调用方紧随的兜底直杀（run_package_command 超时臂同序）。
    let _ = root.kill();
    let _ = root.wait();

    // 树杀后孙进程必须死（轮询给 taskkill 传播时间）。
    let mut dead = false;
    for _ in 0..50 {
        if !process_alive(gc_pid) {
            dead = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !dead {
        // 清理孤儿再断言（失败不得遗留 300s 睡眠进程）。
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &gc_pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    assert!(
        dead,
        "树杀指令在护栏内被中止（等待 {waited:?}）→ 孙进程 pid={gc_pid} 仍存活：护栏须容得下慢树杀指令"
    );
}
