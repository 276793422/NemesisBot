//! [READ] 输入在场性闸单测（NB-43：拆解单引用派发时不存在的输入文件，
//! worker 三轮因同一不可修复差距 FAIL 烧满重派预算）。覆盖
//! [`super::read_input_gate`]：项目单 [READ] 声明的输入路径在项目目录
//! 缺席 = 拒派 fail-closed（重做无法修复缺失输入）。
//!
//! 覆盖面：无声明直通 / 非项目单跳过 / 项目目录在场放行 / 缺席拒派 /
//! 项目记录不可达拒派 / 目录未绑定拒派 / 形态非法（绝对路径、`..`）拒派。
//!
//! 夹具纪律：store 目录名与项目目录名**必须错开**——`unique_dir` 先删
//! 后返，同名互删会把刚冻结的项目输入文件清掉（「在场放行」假红的
//! 根因）。

use std::sync::Arc;

use nemesis_board::models::{NewIssue, Project};
use nemesis_board::store::BoardStore;

use super::read_input_gate;

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-readgate-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn new_issue_with_ac(
    store: &Arc<BoardStore>,
    project_id: Option<i64>,
    ac: &str,
) -> nemesis_board::models::Issue {
    store
        .create_issue(NewIssue {
            title: "输入在场性闸夹具".into(),
            acceptance_criteria: Some(ac.into()),
            project_id,
            ..Default::default()
        })
        .expect("create issue")
}

fn new_project_with_dir(store: &Arc<BoardStore>, directory: Option<&str>) -> Project {
    store
        .create_project(
            "输入闸夹具项目",
            "",
            None,
            "📊",
            "",
            directory,
            None,
            "project-dev",
        )
        .expect("create project")
}

fn freeze_project_input(project_dir: &std::path::Path, rel: &str, body: &str) {
    let full = project_dir.join(rel);
    std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
    std::fs::write(full, body).expect("write input");
}

#[test]
fn 无声明_直通放行() {
    let store = open_store("no-decl");
    let issue = new_issue_with_ac(&store, None, "交付物存在且测试全绿");
    assert!(
        read_input_gate(&store, &issue).is_ok(),
        "无 [READ] 声明零 IO 直通"
    );
}

#[test]
fn 非项目单_声明也跳过() {
    let store = open_store("non-project");
    let issue = new_issue_with_ac(&store, None, "[READ] docs/plan.md\n交付物存在");
    assert!(
        read_input_gate(&store, &issue).is_ok(),
        "非项目单无基线机制，跳过（本地 worker 主工作区天然可达）"
    );
}

#[test]
fn 项目单_输入在场_放行() {
    // 项目目录与 store 目录错名（互删纪律见模块头）。
    let project_dir = unique_dir("present-proj");
    freeze_project_input(&project_dir, "docs/plan.md", "# plan");
    let store = open_store("present-store");
    let project = new_project_with_dir(&store, Some(project_dir.to_str().unwrap()));
    let issue = new_issue_with_ac(&store, Some(project.id), "[READ] docs/plan.md\n交付物存在");
    assert!(read_input_gate(&store, &issue).is_ok());
}

#[test]
fn 项目单_输入缺席_拒派() {
    let project_dir = unique_dir("absent-proj");
    std::fs::create_dir_all(&project_dir).expect("mkdir");
    let store = open_store("absent-store");
    let project = new_project_with_dir(&store, Some(project_dir.to_str().unwrap()));
    let issue = new_issue_with_ac(&store, Some(project.id), "[READ] docs/plan.md\n交付物存在");
    let err = read_input_gate(&store, &issue).expect_err("输入缺席必须拒派（fail-closed）");
    assert!(
        err.contains("docs/plan.md"),
        "拒派信息须点名缺失路径: {err}"
    );
    assert!(err.contains("派发"), "拒派信息须说明处置指引: {err}");
}

#[test]
fn 项目单_项目记录不可达_拒派() {
    // issue 实体来自另一个库：project_id 在 gate 收到的 store 中无记录
    // （create_issue 有外键校验，孤儿 id 只能这样真实构造）。
    let store_a = open_store("orphan-a");
    let store_b = open_store("orphan-b");
    let _ = new_project_with_dir(&store_b, None);
    let issue = new_issue_with_ac(&store_b, Some(1), "[READ] docs/plan.md\n交付");
    let err =
        read_input_gate(&store_a, &issue).expect_err("项目记录查询失败必须拒派（fail-closed）");
    assert!(
        err.contains("fail-closed") || err.contains("拒绝派发"),
        "拒派语义: {err}"
    );
}

#[test]
fn 项目单_目录未绑定_拒派() {
    let store = open_store("no-dir");
    let project = new_project_with_dir(&store, None);
    let issue = new_issue_with_ac(&store, Some(project.id), "[READ] docs/plan.md\n交付");
    let err = read_input_gate(&store, &issue).expect_err("目录未绑定 = 无根可核，fail-closed");
    assert!(err.contains("档案目录"), "拒派信息须点明目录未绑定: {err}");
}

#[test]
fn 项目单_路径形态非法_拒派() {
    let project_dir = unique_dir("badform-proj");
    freeze_project_input(&project_dir, "docs/plan.md", "# plan");
    let store = open_store("badform-store");
    let project = new_project_with_dir(&store, Some(project_dir.to_str().unwrap()));

    let abs = new_issue_with_ac(
        &store,
        Some(project.id),
        &format!(
            "[READ] {}\n交付",
            project_dir.join("docs/plan.md").display()
        ),
    );
    assert!(
        read_input_gate(&store, &abs).is_err(),
        "绝对路径 [READ] 形态非法（须项目根相对），拒派"
    );

    let parent = new_issue_with_ac(&store, Some(project.id), "[READ] ../escape.md\n交付");
    assert!(
        read_input_gate(&store, &parent).is_err(),
        "`..` 越界形态拒派"
    );
}
