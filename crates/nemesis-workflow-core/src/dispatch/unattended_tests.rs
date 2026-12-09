//! 无人值守自动放行旗标解析单测（BUG 2026-12-03：无人值守看板 worker 会话
//! 不自动挂审批放行）。覆盖 [`super::resolve_board_unattended_with`] 可注入
//! 内核：配置闸 ∩ 三态优先级（单据 > 项目 > 全局 mode）+ lenient 回落
//! （项目行查表失败 / 非法 mode = 按 attended 处理，宁多弹卡不静默放行）。
//!
//! 纯函数驱动（注入 attendance config + 真实临时库 BoardStore），不读 live
//! config——`resolve_board_unattended`（live 包装）只有 2 行委托，环境语义
//! 由「缺省 = 全默认 = 无人值守」在 nemesis-config 侧钉死。

use std::sync::Arc;

use nemesis_board::models::{NewIssue, Project};
use nemesis_board::store::BoardStore;

use super::resolve_board_unattended_with;

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-unattest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn new_issue(store: &Arc<BoardStore>) -> nemesis_board::models::Issue {
    store
        .create_issue(NewIssue {
            title: "无人值守旗标解析夹具".into(),
            ..Default::default()
        })
        .expect("create issue")
}

fn new_project(store: &Arc<BoardStore>, unattended: Option<bool>) -> Project {
    store
        .create_project(
            "旗标解析夹具项目",
            "",
            None,
            "📊",
            "",
            None,
            unattended,
            "project-dev",
        )
        .expect("create project")
}

#[test]
fn 默认无人值守_无旗标_放行真() {
    let store = open_store("default-true");
    let issue = new_issue(&store);
    let cfg = nemesis_config::BoardAttendanceConfig::default();
    assert!(resolve_board_unattended_with(&cfg, &store, &issue));
}

#[test]
fn 配置闸关_恒假_即使无人值守() {
    let store = open_store("gate-off");
    let issue = new_issue(&store);
    let cfg = nemesis_config::BoardAttendanceConfig {
        unattended_auto_approve: false,
        ..Default::default()
    };
    assert!(
        !resolve_board_unattended_with(&cfg, &store, &issue),
        "闸关 = 旧行为（逐张审批卡），单据旗标也不放行"
    );
}

#[test]
fn 单据旗标压全局_checkpoint模式下单据真旗标仍放行() {
    let store = open_store("issue-flag");
    let issue = new_issue(&store);
    let checkpoint = nemesis_config::BoardAttendanceConfig {
        mode: "checkpoint".into(),
        ..Default::default()
    };
    assert!(!resolve_board_unattended_with(&checkpoint, &store, &issue));
    // 单据显式 true 旗标压过 checkpoint 全局态。
    let flagged = nemesis_board::models::Issue {
        unattended: Some(true),
        ..issue
    };
    assert!(resolve_board_unattended_with(&checkpoint, &store, &flagged));
}

#[test]
fn 项目旗标压全局_单据缺席时生效() {
    let store = open_store("project-flag");
    let project = new_project(&store, Some(false));
    let mut issue = new_issue(&store);
    issue.project_id = Some(project.id);
    let cfg = nemesis_config::BoardAttendanceConfig::default();
    assert!(
        !resolve_board_unattended_with(&cfg, &store, &issue),
        "项目显式 false 压默认全局无人值守"
    );
}

#[test]
fn 项目行缺席_lenient回落全局() {
    let store = open_store("project-missing");
    let mut issue = new_issue(&store);
    issue.project_id = Some(999_999); // 不存在的项目行
    let cfg = nemesis_config::BoardAttendanceConfig::default();
    assert!(
        resolve_board_unattended_with(&cfg, &store, &issue),
        "查表失败不为派发停车：lenient 回落全局 mode（默认 = 无人值守）"
    );
}

#[test]
fn 非法mode_lenient按attended处理() {
    let store = open_store("bad-mode");
    let issue = new_issue(&store);
    let bad = nemesis_config::BoardAttendanceConfig {
        mode: "strict".into(),
        ..Default::default()
    };
    assert!(
        !resolve_board_unattended_with(&bad, &store, &issue),
        "非法 mode = Err → false（宁多弹审批卡，不静默放行）"
    );
}
