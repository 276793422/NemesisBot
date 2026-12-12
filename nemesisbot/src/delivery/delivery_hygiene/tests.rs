//! 交付面卫生闸回归锁（BUG 2026-12-01 #3）。
//!
//! - `quarantine_target_for` 纯函数矩阵：目录特征归类 / 文件特征单件 /
//!   SKIP_DIRS 跳过 / 末段不做目录匹配 / 大小写不敏感。
//! - `sweep_changed_bot_state` 真仓夹具：基线后导入的 bot 状态件整树
//!   （逐 delta 文件隔离）+
//!   单件隔离（相对结构保留 + 原件移走 + 合法新增保留）；基线里已存在
//!   的同名内容零 delta 永不隔离（防误杀核心保证）；系统投影件
//!   （project.json/timeline.jsonl）不在特征表自然安全；非 git 目录诚实
//!   空 report。

use super::*;
use std::path::Path;

/// git 仓 + 基线提交（指定文件集进基线），返回 HEAD sha。
fn repo_with_baseline(dir: &Path, files: &[(&str, &str)]) -> String {
    let repo = git2::Repository::init(dir).unwrap();
    for (p, c) in files {
        let full = dir.join(p);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, c).unwrap();
    }
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("t", "t@t").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "baseline", &tree, &[])
        .unwrap()
        .to_string()
}

// ---------------------------------------------------------------------------
// quarantine_target_for（纯函数矩阵）
// ---------------------------------------------------------------------------

#[test]
fn target_dir_signature_whole_subtree_wins() {
    // 整树语义压过单文件语义：product/board/board.db → 整树 product/board。
    let t = quarantine_target_for(Path::new("product/board/board.db")).unwrap();
    assert_eq!(t, Path::new("product/board"));
    // 深层路径取最浅命中组件。
    let t = quarantine_target_for(Path::new("product/agents/n1/home/s.json")).unwrap();
    assert_eq!(t, Path::new("product/agents"));
    // 根级目录特征。
    assert_eq!(
        quarantine_target_for(Path::new("handoffs/h1.json")).unwrap(),
        Path::new("handoffs")
    );
}

#[test]
fn target_file_signature_single_file() {
    assert_eq!(
        quarantine_target_for(Path::new("config/asset_secret.key")).unwrap(),
        Path::new("config/asset_secret.key"),
        "config/ 非目录特征，文件级精确命中"
    );
    assert_eq!(
        quarantine_target_for(Path::new("identity.json")).unwrap(),
        Path::new("identity.json")
    );
    assert_eq!(
        quarantine_target_for(Path::new("deep/nested/SOUL.md")).unwrap(),
        Path::new("deep/nested/SOUL.md")
    );
    // 大小写不敏感（Windows 文件系统语义）。
    assert_eq!(
        quarantine_target_for(Path::new("x/Identity.JSON")).unwrap(),
        Path::new("x/Identity.JSON")
    );
}

#[test]
fn target_none_for_legit_content() {
    assert_eq!(quarantine_target_for(Path::new("src/main.rs")), None);
    assert_eq!(quarantine_target_for(Path::new("docs/prd.md")), None);
    // board.db 的前缀不是 board/ 目录特征（精确段匹配，非 starts_with）。
    assert_eq!(
        quarantine_target_for(Path::new("kanban_boards/v2.json")),
        None
    );
    // 系统投影件不在特征表。
    assert_eq!(quarantine_target_for(Path::new("project.json")), None);
    assert_eq!(quarantine_target_for(Path::new("timeline.jsonl")), None);
}

#[test]
fn target_skip_dirs_pass_through() {
    // SKIP_DIRS 任意层命中 = 整条跳过（构建垃圾归 .gitignore 管辖）。
    assert_eq!(
        quarantine_target_for(Path::new("product/target/release/x.exe")),
        None
    );
    assert_eq!(
        quarantine_target_for(Path::new("node_modules/pkg/y.js")),
        None
    );
    // worker 在 .git 内的残留不进扫描面（仓库完整性优先）。
    assert_eq!(
        quarantine_target_for(Path::new(".git/SOUL.md")),
        None,
        ".git 跳过——历史残留不做改写"
    );
}

#[test]
fn target_last_component_not_dir_matched() {
    // 末段不做目录匹配（git delta 恒指向 blob）：名为 board 的**文件**
    // 不会被整树语义误吞。
    assert_eq!(quarantine_target_for(Path::new("notes")), None);
}

// ---------------------------------------------------------------------------
// sweep_changed_bot_state（真仓夹具）
// ---------------------------------------------------------------------------

#[test]
fn sweep_quarantines_bot_state_imported_since_baseline() {
    let proj = tempfile::tempdir().unwrap();
    // 基线 = 用户自有合法项目内容（不含任何特征件）。
    let baseline = repo_with_baseline(proj.path(), &[("src/main.rs", "fn main() {}\n")]);
    // worker 干活（合法新增）+ 整树导入 bot 状态（事故复刻形态）。
    std::fs::write(proj.path().join("src/lib.rs"), "pub fn add() {}\n").unwrap();
    std::fs::write(proj.path().join("identity.json"), "{}").unwrap();
    std::fs::create_dir_all(proj.path().join("product/board/handoffs")).unwrap();
    std::fs::write(proj.path().join("product/board/board.db"), "stale-fork").unwrap();
    std::fs::write(proj.path().join("product/board/fail_streaks.json"), "{}").unwrap();
    std::fs::write(proj.path().join("product/board/handoffs/h1.json"), "{}").unwrap();
    std::fs::create_dir_all(proj.path().join("product/agents/n1/home")).unwrap();
    std::fs::write(proj.path().join("product/agents/n1/home/s.json"), "{}").unwrap();
    std::fs::write(proj.path().join("product/SOUL.md"), "persona").unwrap();
    std::fs::create_dir_all(proj.path().join("product/cluster")).unwrap();
    std::fs::write(proj.path().join("product/cluster/peers.toml"), "[node]\n").unwrap();
    std::fs::create_dir_all(proj.path().join("config")).unwrap();
    std::fs::write(proj.path().join("config/asset_secret.key"), "secret").unwrap();
    std::fs::write(proj.path().join("config/config.security.json"), "{}").unwrap();
    std::fs::write(proj.path().join("MCP.md"), "mcp doc").unwrap();

    let q = tempfile::tempdir().unwrap();
    let report = sweep_changed_bot_state(proj.path(), &baseline, q.path());
    assert!(report.failed.is_empty(), "隔离零失败: {:?}", report.failed);
    // 整树导入形态 = 每个 blob 都是 delta，逐 delta 文件隔离（10 件）。
    for expect in [
        "identity.json",
        "product/board/board.db",
        "product/board/fail_streaks.json",
        "product/board/handoffs/h1.json",
        "product/agents/n1/home/s.json",
        "product/SOUL.md",
        "config/asset_secret.key",
        "config/config.security.json",
        "product/cluster/peers.toml",
        "MCP.md",
    ] {
        assert!(
            report.moved.iter().any(|m| m == expect),
            "moved 应含 {expect}: {:?}",
            report.moved
        );
    }
    // 原件已移走（逐件断言文件，不断言目录存在性——空目录残壳是良性的）。
    assert!(!proj.path().join("identity.json").exists());
    assert!(!proj.path().join("product/board/board.db").exists());
    assert!(!proj.path().join("product/board/handoffs/h1.json").exists());
    assert!(!proj.path().join("product/agents/n1/home/s.json").exists());
    assert!(!proj.path().join("config/asset_secret.key").exists());
    // 合法内容保留。
    assert!(proj.path().join("src/lib.rs").exists());
    assert!(proj.path().join("src/main.rs").exists());
    // 隔离区相对结构保留（不删字节、可回溯）。
    assert_eq!(
        std::fs::read_to_string(q.path().join("product/board/board.db")).unwrap(),
        "stale-fork"
    );
    assert_eq!(
        std::fs::read_to_string(q.path().join("config/asset_secret.key")).unwrap(),
        "secret"
    );
    assert_eq!(
        std::fs::read_to_string(q.path().join("product/agents/n1/home/s.json")).unwrap(),
        "{}"
    );
}

#[test]
fn sweep_never_touches_baseline_content() {
    // 防误杀核心保证：用户项目基线里就有同名内容（自有 board/board.db、
    // 自有 SOUL.md）——基线以来零 delta → 永不隔离。
    let proj = tempfile::tempdir().unwrap();
    let baseline = repo_with_baseline(
        proj.path(),
        &[
            ("board/board.db", "user's own kanban store"),
            ("SOUL.md", "user's own design doc"),
        ],
    );
    std::fs::write(proj.path().join("app.rs"), "fn main() {}\n").unwrap();
    let q = tempfile::tempdir().unwrap();
    let report = sweep_changed_bot_state(proj.path(), &baseline, q.path());
    assert!(
        report.moved.is_empty(),
        "基线内容零 delta 不隔离: {:?}",
        report.moved
    );
    assert!(report.failed.is_empty());
    assert!(proj.path().join("board/board.db").exists());
    assert!(proj.path().join("SOUL.md").exists());
    assert!(proj.path().join("app.rs").exists());
}

#[test]
fn sweep_leaves_system_projections_in_place() {
    // 系统投影件（project.json/timeline.jsonl/records/）不在特征表——
    // worker 导入形态下也只隔离真正的特征件，投影件照常留存。
    let proj = tempfile::tempdir().unwrap();
    let baseline = repo_with_baseline(proj.path(), &[]);
    std::fs::write(proj.path().join("project.json"), "{}").unwrap();
    std::fs::write(proj.path().join("timeline.jsonl"), "").unwrap();
    std::fs::create_dir_all(proj.path().join("records")).unwrap();
    std::fs::write(proj.path().join("records/NB-2.md"), "dispatch").unwrap();
    std::fs::write(proj.path().join("identity.json"), "{}").unwrap();
    let q = tempfile::tempdir().unwrap();
    let report = sweep_changed_bot_state(proj.path(), &baseline, q.path());
    assert_eq!(report.moved, vec!["identity.json".to_string()]);
    assert!(proj.path().join("project.json").exists());
    assert!(proj.path().join("timeline.jsonl").exists());
    assert!(proj.path().join("records/NB-2.md").exists());
}

#[test]
fn sweep_on_non_git_dir_is_honest_noop() {
    // 非 git 目录 = 空 report（兜底闸不阻断捕获主链路；捕获侧 WARN 已有）。
    let proj = tempfile::tempdir().unwrap();
    std::fs::write(proj.path().join("identity.json"), "{}").unwrap();
    let q = tempfile::tempdir().unwrap();
    let report = sweep_changed_bot_state(proj.path(), &"0".repeat(40), q.path());
    assert!(report.is_empty());
    assert!(
        proj.path().join("identity.json").exists(),
        "无仓可依 = 不动交付树（诚实降级）"
    );
}

#[test]
fn sweep_preserves_zero_delta_baseline_files_inside_signature_dir() {
    // 混合目录（BUG-20261203-013）：签名目录里同时有基线自有内容（零
    // delta）与 worker 新增件——防误杀核心保证：基线内容永不被隔离连带。
    let proj = tempfile::tempdir().unwrap();
    let baseline = repo_with_baseline(
        proj.path(),
        &[
            ("src/board/Card.tsx", "export const Card = () => null;\n"),
            ("src/board/index.ts", "export * from './Card';\n"),
        ],
    );
    std::fs::write(
        proj.path().join("src/board/List.tsx"),
        "export const List = () => null;\n",
    )
    .unwrap();
    let q = tempfile::tempdir().unwrap();
    let report = sweep_changed_bot_state(proj.path(), &baseline, q.path());
    assert!(report.failed.is_empty(), "隔离零失败: {:?}", report.failed);
    assert_eq!(
        report.moved,
        vec!["src/board/List.tsx".to_string()],
        "只隔离 delta 面上的新增件: {:?}",
        report.moved
    );
    assert!(
        proj.path().join("src/board/Card.tsx").exists(),
        "基线自有件零 delta 不得被隔离删除"
    );
    assert!(proj.path().join("src/board/index.ts").exists());
    assert_eq!(
        std::fs::read_to_string(proj.path().join("src/board/Card.tsx")).unwrap(),
        "export const Card = () => null;\n"
    );
    assert!(!proj.path().join("src/board/List.tsx").exists());
    assert_eq!(
        std::fs::read_to_string(q.path().join("src/board/List.tsx")).unwrap(),
        "export const List = () => null;\n"
    );
}

#[test]
fn sweep_skips_deleted_deltas_without_failed_noise() {
    // worker 删除基线特征件（Deleted delta）：workdir 已无此内容 = 无可
    // 隔离物，不产生 failed 噪声（BUG-20261203-013 同族）。
    let proj = tempfile::tempdir().unwrap();
    let baseline = repo_with_baseline(proj.path(), &[("identity.json", "old")]);
    std::fs::remove_file(proj.path().join("identity.json")).unwrap();
    let q = tempfile::tempdir().unwrap();
    let report = sweep_changed_bot_state(proj.path(), &baseline, q.path());
    assert!(
        report.is_empty(),
        "moved={:?} failed={:?}",
        report.moved,
        report.failed
    );
}

#[test]
fn sweep_handles_modified_bot_state_file() {
    // 基线里已有特征件、worker 修改它（Modified delta）→ 特征规则获胜
    // （隔离副本可回溯——机密/状态库泄漏风险压过项目内容假设）。
    let proj = tempfile::tempdir().unwrap();
    let baseline = repo_with_baseline(proj.path(), &[("identity.json", "old")]);
    std::fs::write(proj.path().join("identity.json"), "worker-touched").unwrap();
    let q = tempfile::tempdir().unwrap();
    let report = sweep_changed_bot_state(proj.path(), &baseline, q.path());
    assert_eq!(report.moved, vec!["identity.json".to_string()]);
    assert_eq!(
        std::fs::read_to_string(q.path().join("identity.json")).unwrap(),
        "worker-touched",
        "隔离区保留的是 worker 修改后的版本（可回溯）"
    );
    assert!(!proj.path().join("identity.json").exists());
}
