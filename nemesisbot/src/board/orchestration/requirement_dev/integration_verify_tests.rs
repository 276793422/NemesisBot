//! `requirement_dev::integration_verify` 独立单元测试（批 3 步骤 7/8 集成验证节点）。
//!
//! 覆盖：
//! - `enter_integration_verify` 建可见验证单（`req_verify` + `test-blackbox` + 携带
//!   冻结 AC 与打包清单/封存 SHA）+ `phase → Integrating`；
//! - 幂等闸：已有活跃验证单时不重复建单；
//! - 任务描述契约：`<TEST_VERDICT>` 契约段与冻结 AC 逐字内嵌；
//! - `handle_verify_failure`：过期验证单取消 + `phase` 退回 `Implementing` + 派生
//!   `req_fix` 修复单（职能 dev、诊断随单）；与出包共享 `MAX_FIX_ROUNDS` 封顶。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nemesis_board::models::{IssueFilter, ProjectPhase};
use nemesis_board::{
    BoardStore, IssueStatus, PROJECT_TYPE_REQUIREMENT_DEV, REQ_FIX_ORIGIN_TYPE,
    REQ_VERIFY_ORIGIN_TYPE,
};
use nemesis_cluster::cluster::Cluster;

use super::*;
use crate::board::orchestration::requirement_dev::draft::PLAN_DOC_REL_PATH;
use crate::board::orchestration::requirement_dev::package::{
    CommandRunOutput, PACKAGE_MANIFEST_REL_PATH, PACKAGE_SCRIPT_TIMEOUT_SECS,
    run_package_stage_with_runner,
};
use crate::board::review::{
    BoardReviewDeps, ClusterNodeIdentity, PlaytestRegistry, SelfcheckRegistry,
};

fn make_test_deps() -> (tempfile::TempDir, BoardReviewDeps) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(BoardStore::open(&dir.path().join("board.db"), "NB").expect("open board"));
    let cluster = Arc::new(Cluster::new(nemesis_cluster::types::ClusterConfig {
        node_id: "iv-master".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: "IvMaster".to_string(),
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
    let proj_dir = root.join("proj-iv");
    std::fs::create_dir_all(&proj_dir).expect("mkdir proj");
    let proj = deps
        .store
        .create_project(
            "集成验证示例",
            "验证单测试",
            None,
            "",
            "验收标准甲：输入 1+1 输出 2\n验收标准乙：除零给出错误提示",
            Some(proj_dir.to_string_lossy().as_ref()),
            None,
            PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .expect("create project");
    (proj, proj_dir)
}

/// 先走一遍成功出包，让项目带上 manifest 与封存产物（步骤 7/8 前置态）。
fn run_successful_package_stage(deps: &BoardReviewDeps, project_id: i64, proj_dir: &Path) {
    let plan_path = proj_dir.join(PLAN_DOC_REL_PATH);
    std::fs::create_dir_all(plan_path.parent().unwrap()).expect("mkdir docs");
    std::fs::write(&plan_path, "## 打包脚本\n```sh\npack-cmd\n```\n").expect("write plan");

    let outcome = run_package_stage_with_runner(deps, project_id, None, |wd, _cmd| {
        std::fs::create_dir_all(wd.join("dist")).expect("mkdir dist");
        std::fs::write(wd.join("dist/app.bin"), b"payload").expect("artifact");
        Ok(CommandRunOutput {
            exit_code: 0,
            stdout: "ARTIFACT: dist/app.bin\n".to_string(),
            stderr: String::new(),
            timed_out: false,
        })
    })
    .expect("package ok");
    assert!(
        matches!(
            outcome,
            crate::board::orchestration::requirement_dev::package::PackageOutcome::Succeeded(_)
        ),
        "前置出包必须成功"
    );
}

#[test]
fn enter_integration_verify_creates_visible_blackbox_issue_with_contract() {
    let (dir, deps) = make_test_deps();
    let (proj, proj_dir) = create_req_project(&deps, dir.path());
    run_successful_package_stage(&deps, proj.id, &proj_dir);

    let verify = enter_integration_verify(&deps, proj.id, None)
        .expect("enter verify")
        .expect("new verify issue");

    assert_eq!(
        verify.origin.as_ref().map(|o| o.origin_type.as_str()),
        Some(REQ_VERIFY_ORIGIN_TYPE),
        "验证单必须是可见 req_verify 单"
    );
    assert_eq!(verify.required_profession.as_deref(), Some("test-blackbox"));
    assert!(verify.title.contains("集成验证"));
    assert!(verify.parent_issue_id.is_some());

    // 任务描述携带冻结 AC（逐字）+ 打包清单 + TEST_VERDICT 契约。
    assert!(verify.description.contains("验收标准甲：输入 1+1 输出 2"));
    assert!(verify.description.contains("验收标准乙：除零给出错误提示"));
    assert!(
        verify.description.contains("<TEST_VERDICT"),
        "任务描述必须内嵌结构化结论契约"
    );
    assert!(verify.description.contains(PACKAGE_MANIFEST_REL_PATH));

    // phase 推进 Integrating。
    let p_after = deps.store.get_project(proj.id).expect("proj");
    assert_eq!(p_after.phase, ProjectPhase::Integrating.as_str());

    // 幂等：再次进入不建第二张。
    let again = enter_integration_verify(&deps, proj.id, None).expect("idempotent");
    assert!(again.is_none(), "已有活跃验证单时幂等命中返回 None");
    let verifies: Vec<_> = deps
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
                .is_some_and(|o| o.origin_type == REQ_VERIFY_ORIGIN_TYPE)
        })
        .collect();
    assert_eq!(verifies.len(), 1, "幂等闸防重复建单");
}

#[test]
fn verify_description_includes_commit_sha_when_present() {
    let (dir, deps) = make_test_deps();
    let (proj, proj_dir) = create_req_project(&deps, dir.path());

    // 直接手写一份带 commit_sha 的清单（不依赖封存提交在测试环境成功）。
    let docs = proj_dir.join("docs");
    std::fs::create_dir_all(&docs).expect("mkdir docs");
    std::fs::write(
        proj_dir.join(PACKAGE_MANIFEST_REL_PATH),
        r#"{"project_id":1,"skipped":false,"commit_sha":"deadbeefcafe0123456789","artifacts":[]}"#,
    )
    .expect("manifest");

    let verify = enter_integration_verify(&deps, proj.id, None)
        .expect("enter verify")
        .expect("verify issue");
    assert!(
        verify.description.contains("deadbeef"),
        "封存 SHA 应内嵌进验证单任务描述"
    );
}

#[test]
fn handle_verify_failure_cancels_verify_and_routes_dev_fix_with_shared_budget() {
    let (dir, deps) = make_test_deps();
    let (proj, _proj_dir) = create_req_project(&deps, dir.path());
    let system = Actor::system("board");
    let verify = enter_integration_verify(&deps, proj.id, None)
        .expect("enter verify")
        .expect("verify issue");

    // 验证单 FAIL（列出失败项）→ 取消验证单 + 派生 req_fix。
    handle_verify_failure(
        &deps,
        &verify,
        &["验收标准乙".to_string()],
        "除零时程序 panic，输出含 stack overflow",
    )
    .expect("handle fail");

    let v_after = deps.store.get_issue(verify.id).expect("verify after");
    assert_eq!(v_after.status, IssueStatus::Cancelled, "过期验证单应取消");

    let p_after = deps.store.get_project(proj.id).expect("proj");
    assert_eq!(p_after.phase, ProjectPhase::Implementing.as_str());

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
    assert_eq!(fixes.len(), 1, "FAIL 回流应派生 1 张 dev 修复单");
    assert_eq!(fixes[0].required_profession.as_deref(), Some("dev"));
    assert!(
        fixes[0].description.contains("验收标准乙"),
        "失败项随单下发"
    );
    assert!(
        fixes[0].description.contains("步骤 7/8（集成验证）"),
        "诊断注明来源环节"
    );
    assert!(
        fixes[0].description.contains("除零时程序 panic"),
        "报告证据摘录随单下发"
    );

    // 与出包共享封顶：累计 3 轮 req_fix 后，再 FAIL 回流不再新建（停车转人工语义）。
    deps.store
        .transition_issue(fixes[0].id, IssueStatus::Done, &system)
        .expect("close fix 1");
    // 伪造已用 2 轮（再建 2 张并关闭）。
    for _ in 0..(MAX_FIX_ROUNDS - 1) {
        let v2 = enter_integration_verify(&deps, proj.id, None)
            .expect("re-enter")
            .expect("new verify");
        handle_verify_failure(&deps, &v2, &["仍未过".to_string()], "复测未过").expect("fail 2");
        let cur_fixes: Vec<_> = deps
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
                    && i.status == IssueStatus::Backlog
            })
            .collect();
        let last = cur_fixes.last().expect("cur fix").clone();
        deps.store
            .transition_issue(last.id, IssueStatus::Done, &system)
            .expect("close fix");
    }

    // 第 4 轮 FAIL：重开验证单 → 回流超预算 → 不再新建 req_fix。
    let v3 = enter_integration_verify(&deps, proj.id, None)
        .expect("re-enter 3")
        .expect("new verify 3");
    handle_verify_failure(&deps, &v3, &["仍未过".to_string()], "依旧失败").expect("fail 3");

    let total_fixes: usize = deps
        .store
        .list_issues(&IssueFilter {
            project_id: Some(proj.id),
            ..Default::default()
        })
        .expect("list")
        .iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == REQ_FIX_ORIGIN_TYPE)
        })
        .count();
    assert_eq!(
        total_fixes, MAX_FIX_ROUNDS,
        "第 4 轮回流超共享封顶，不得再新建 req_fix"
    );
}

/// 超时纪律：打包执行器常量（步骤 6/7 共享）保持显式声明。
#[test]
fn package_timeout_constant_pinned() {
    assert_eq!(PACKAGE_SCRIPT_TIMEOUT_SECS, 600);
}
