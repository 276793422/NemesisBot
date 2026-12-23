//! （BUG-20261204-038）围栏返回已解析形态——S24 同款收编到活路径。
//!
//! 根因：S24 TOCTOU 收窄（eeb1b3cba「文件工具围栏返回已解析路径」）只改了
//! `nemesis-tools::filesystem::resolve_workspace_path`（零生产消费，唯一
//! 消费者是测试），生产主路径 `loop_tools::fs::validate_workspace_path`
//! 的 restrict 分支仍返回原始 join 形态（含字面 `..` / 符号链接拼写 /
//! 8.3 短名），「校验形态 ≠ IO 打开形态」表示漂移在活路径上保留。
//! 本文件钉死 restrict 下返回值 = `canonicalize_for_compare` 输出。
//!
//! 覆盖：
//! - 最长存在祖先臂：`sub/../sub2/file.txt`（sub 存在、sub2 不存在）→
//!   Ok = `<ws>/sub2/file.txt`（`..` 已出栈），不再含字面 `..`。
//! - 整体存在臂：已存在文件的绝对路径 → Ok = 真实拼写（canonicalize）。
//! - 界外路径仍拒绝（回归不破）；restrict=false 恒等原始 join（语义保持）。

use super::fs::{FenceOpFamily, WorkspaceBoundary, validate_workspace_path};
use nemesis_path::paths::canonicalize_for_compare;
use std::fs;
use std::path::PathBuf;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis_lt_bndret_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn boundary(root: PathBuf, restrict: bool) -> WorkspaceBoundary {
    WorkspaceBoundary {
        root,
        restrict,
        extra_roots: Vec::new(),
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    }
}

#[test]
fn restrict_ancestor_arm_returns_resolved_form() {
    let root = temp_root("resolved");
    fs::create_dir_all(root.join("sub")).unwrap();
    let b = boundary(root.clone(), true);
    // sub 存在、sub2 不存在 → 整体 canonicalize 失败走「最长存在祖先 +
    // 词法尾巴」臂；旧实现返回 root/sub/../sub2/file.txt（含字面 ..）。
    let ok = validate_workspace_path("sub/../sub2/file.txt", &b, FenceOpFamily::WriteDelete)
        .expect("界内新文件必须放行");
    assert_eq!(
        ok,
        canonicalize_for_compare(&root)
            .join("sub2")
            .join("file.txt"),
        "restrict 返回必须是已解析形态（.. 出栈），不是原始 join"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn restrict_existing_arm_returns_real_spelling() {
    let root = temp_root("existing");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::write(root.join("dir").join("a.txt"), "x").unwrap();
    let b = boundary(root.clone(), true);
    let ok = validate_workspace_path(
        root.join("dir").join("a.txt").to_str().unwrap(),
        &b,
        FenceOpFamily::WriteDelete,
    )
    .expect("界内已存在文件必须放行");
    assert_eq!(
        ok,
        canonicalize_for_compare(&root).join("dir").join("a.txt"),
        "restrict 返回必须是真实拼写（canonicalize），不是入参原样"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn outside_denied_and_unrestricted_identity_kept() {
    let root = temp_root("mix");
    fs::create_dir_all(root.join("sub")).unwrap();
    let b = boundary(root.clone(), true);
    assert!(
        validate_workspace_path("../outside.txt", &b, FenceOpFamily::WriteDelete).is_err(),
        "界外路径拒绝语义不破"
    );
    let ub = boundary(root, false);
    let ok = validate_workspace_path("x/../y.txt", &ub, FenceOpFamily::WriteDelete).unwrap();
    // restrict=false 恒等原始 join（nemesis-tools resolve_workspace_path 同款语义）。
    assert_eq!(
        ok,
        ub.root.join("x").join("..").join("y.txt"),
        "restrict=false 保持原始 join 形态"
    );
    fs::remove_dir_all(&ub.root).ok();
}
