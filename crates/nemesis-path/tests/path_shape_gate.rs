//! 路径形状门禁（品路径防线，2026-11-30 方案③「词表 + 门禁」）。
//!
//! workspace 树形状知识——`agents/` 根、实体段 `agent/`、home 段、uploads
//! 叶——的单一真相源是本 crate（[`nemesis_path::AGENTS_ROOT_SEGMENT`] /
//! [`nemesis_path::ENTITY_SEGMENT`] / [`nemesis_path::HOME_SEGMENT`] /
//! [`nemesis_path::UPLOADS_SEGMENT`] 词表 + `resolve_agents_root_in_workspace`
//! / `resolve_agent_entities_root_in_workspace` / `resolve_agent_home_in_workspace`
//! / `resolve_typed_agent_home_in_workspace` / `resolve_uploads_dir_in_workspace`
//! / `resolve_uploads_dir_in_home` 公式函数）。本测试扫全仓生产源码，任何在
//! nemesis-path 之外手拼这些形状段（`.join("…")` 字面量）即红——形状演进只
//! 改真相源一处、消费方全部自动跟随，纪律不靠自觉靠门禁。
//!
//! 豁免（合法字面量）：
//! - `crates/nemesis-path/src/**`：真相源本体（公式函数就在这里拼）；
//! - 测试文件（文件名 `tests.rs` / `*_tests.rs`，或位于 `tests/` 目录）：
//!   测试断言/夹具里的字面路径是**形状回归锁**——形状变了它们就该红，正是
//!   门禁想要的信号，不该被绕（改形状先改真相源公式，再修红了的锁）。
//!
//! 不禁的形态（刻意）：`== "agent"` 等值比较（board Actor.kind 是合法领域
//! 词表，与树形状无关）；自有格式文件内的本地 const（chat_trash 条目格式、
//! 迁移包格式——格式知识本地承载，不借 nemesis-path 词表表达）。

use std::path::{Path, PathBuf};

/// 门禁禁拼的形状段（全部取自真相源词表常量——词表本身有 src/paths/tests.rs
/// 的形状回归锁钉住字面值，两边天然同步）。
const GATED_SEGMENTS: [&str; 4] = [
    nemesis_path::AGENTS_ROOT_SEGMENT,
    nemesis_path::ENTITY_SEGMENT,
    nemesis_path::HOME_SEGMENT,
    nemesis_path::UPLOADS_SEGMENT,
];

/// 仓库根（`CARGO_MANIFEST_DIR` = `<root>/crates/nemesis-path`）。
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .expect("CARGO_MANIFEST_DIR 应为 <root>/crates/nemesis-path 两层布局")
}

/// 测试文件豁免：文件名 `tests.rs` / `*_tests.rs`，或位于 `tests/` 目录内
/// （仓库惯例两形态：`<mod>/tests.rs` 文件与 `<mod>/xxx_tests.rs` 文件）。
fn is_test_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name == "tests.rs" || name.ends_with("_tests.rs") {
        return true;
    }
    path.ancestors()
        .skip(1)
        .any(|a| a.file_name().and_then(|n| n.to_str()) == Some("tests"))
}

/// 扫描根：`crates/*/src` + `nemesisbot/src`（plugins/ 独立 workspace、
/// test-tools/ 本就是测试工程，不在生产面射程）。
fn scan_roots(root: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let crates = root.join("crates");
    let Ok(entries) = std::fs::read_dir(&crates) else {
        return roots;
    };
    for e in entries.flatten() {
        let src = e.path().join("src");
        if src.is_dir() {
            roots.push(src);
        }
    }
    let bot = root.join("nemesisbot/src");
    if bot.is_dir() {
        roots.push(bot);
    }
    roots
}

/// 递归收集根下全部 `.rs` 文件（read_dir 顺序无关——结果按路径排序，
/// 报告稳定可 diff）。
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_shape_segment_literals_outside_truth_source() {
    let root = workspace_root();
    let truth_src = root.join("crates/nemesis-path/src");

    let mut files = Vec::new();
    for r in scan_roots(&root) {
        collect_rs_files(&r, &mut files);
    }
    files.sort();

    assert!(
        files.len() > 100,
        "扫描面异常收窄（{} 个文件）——仓库布局变了，修本测试的 scan_roots",
        files.len()
    );

    let mut violations: Vec<String> = Vec::new();
    let mut scanned = 0usize;
    for file in &files {
        // 真相源本体豁免（公式函数就在这里拼）。
        if file.starts_with(&truth_src) {
            continue;
        }
        // 测试文件豁免（字面路径 = 形状回归锁）。
        if is_test_file(file) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(file) else {
            violations.push(format!(
                "{}: 读盘失败（非 UTF-8 或 IO 错误）——门禁无法验证，按违规处理",
                file.display()
            ));
            continue;
        };
        scanned += 1;
        for (line_no, line) in content.lines().enumerate() {
            for seg in GATED_SEGMENTS {
                let needle = format!(".join(\"{seg}\")");
                if line.contains(&needle) {
                    violations.push(format!(
                        "{}:{}: {}",
                        file.display(),
                        line_no + 1,
                        line.trim()
                    ));
                }
            }
        }
    }

    assert!(
        scanned > 100,
        "豁免后扫描面异常（{scanned} 个生产文件）——仓库布局变了，复核豁免规则"
    );

    assert!(
        violations.is_empty(),
        "\n=== 路径形状门禁命中 {} 处（品路径禁止） ===\n\
         树形状知识（agents 根 / 实体段 agent / home 段 / uploads 叶）的\n\
         单一真相源是 nemesis-path：\n\
         - 点函数消费者：resolve_agent_home_in_workspace / \
         resolve_typed_agent_home_in_workspace / resolve_uploads_dir_in_workspace / \
         resolve_uploads_dir_in_home 等；\n\
         - 枚举器（walk/sweep/audit/全景清单）：resolve_agents_root_in_workspace / \
         resolve_agent_entities_root_in_workspace + AGENTS_ROOT_SEGMENT / \
         ENTITY_SEGMENT / HOME_SEGMENT / UPLOADS_SEGMENT 词表；\n\
         - 自有格式（回收站条目 / 迁移包）：本地 const 承载，不借词表。\n\
         命中清单：\n{}\n",
        violations.len(),
        violations.join("\n")
    );
}
