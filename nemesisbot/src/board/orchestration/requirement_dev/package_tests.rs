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
