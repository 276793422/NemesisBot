//! （2026-09-04 devtool-upgrade）测试：文件工具工作区边界。
//!
//! 覆盖目标：
//! - `validate_workspace_path` 校验矩阵：界内绝对/相对/深层新文件、界外
//!   绝对、`..` 穿越逃逸、restrict=false 全放行、平台归一化（Windows 大小
//!   写不敏感 / Unix symlink 界内可达 + symlink 逃逸拒绝）。
//! - 工具级带界形态：write_file 拒外放内、覆盖回执 + diff 块、新建无
//!   覆盖标记、同内容覆盖无 diff 块；edit_file（含 action=append）拒外。
//! - 无界默认形态向后兼容锚：`::default()` 照旧可写界外（基线注册 / 既有
//!   测试不变）。
//! - `register_shared_tools` 注入接线：带界 config 注册出的 write_file
//!   在注册表里就是带界形态（拒绝界外写入）。

use super::Tool;
use crate::context::RequestContext;
use nemesis_path::paths::canonicalize_for_compare;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::FenceOpFamily;
use super::WorkspaceBoundary;
use super::validate_workspace_path;

fn ctx() -> RequestContext {
    RequestContext {
        channel: "web".to_string(),
        chat_id: "chat".to_string(),
        user: "u".to_string(),
        session_key: "agent:test/ws_boundary".to_string(),
        root_session_key: "agent:test/ws_boundary".to_string(),
        correlation_id: None,
        async_callback: None,
        tool_path_base: None,
        approval_ref: None,
        secrets: std::sync::Arc::new(Vec::new()),
        tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        log_session_key: None,
    }
}

fn ps(p: &Path) -> String {
    p.to_string_lossy().to_string()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis_lt_wsb_{}_{}_{}",
        tag,
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn boundary(root: &Path, restrict: bool) -> WorkspaceBoundary {
    WorkspaceBoundary {
        root: root.to_path_buf(),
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

/// 审计面日志树保护形态（主 workspace / 集群 worker / executor 子进程装配）。
fn boundary_with_log_tree(root: &Path, restrict: bool) -> WorkspaceBoundary {
    let mut b = boundary(root, restrict);
    b.protect_log_tree = true;
    b
}

// ---------------------------------------------------------------------------
// validate_workspace_path 校验矩阵
// ---------------------------------------------------------------------------

#[test]
fn boundary_inside_absolute_ok() {
    let root = temp_dir("in");
    let target = root.join("file.txt");
    let out = validate_workspace_path(
        &ps(&target),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    // BUG-20261204-038：restrict 返回 resolved 形态（真实拼写）。
    assert_eq!(out, canonicalize_for_compare(&root).join("file.txt"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn boundary_outside_absolute_denied() {
    let root = temp_dir("out");
    let other = temp_dir("other_root");
    let target = other.join("secret.txt");
    let err = validate_workspace_path(
        &ps(&target),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    assert!(err.contains("outside the workspace"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn boundary_relative_joined_under_root() {
    let root = temp_dir("rel");
    let out = validate_workspace_path(
        "sub/dir/file.txt",
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    assert_eq!(
        out,
        canonicalize_for_compare(&root)
            .join("sub")
            .join("dir")
            .join("file.txt")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn boundary_deep_new_file_inside_ok() {
    // 写目标尚不存在（write_file 语义：建目录再写）：最长存在祖先解析
    // 必须把它判为界内，而不是 ENOENT 误拒。
    let root = temp_dir("deep");
    let target = root.join("a/b/c/new.txt");
    assert!(
        validate_workspace_path(
            &ps(&target),
            &boundary(&root, true),
            FenceOpFamily::WriteDelete
        )
        .is_ok()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn boundary_traversal_escape_denied() {
    let root = temp_dir("trav");
    let target = root.join("..").join("outside.txt");
    let err = validate_workspace_path(
        &ps(&target),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn boundary_restrict_false_allows_outside() {
    // restrict=false：不设界（管理面显式放开），界外绝对路径原样放行。
    let root = temp_dir("norestrict");
    let other = temp_dir("other_root2");
    let target = other.join("ok.txt");
    let out = validate_workspace_path(
        &ps(&target),
        &boundary(&root, false),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    assert_eq!(out, target);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

#[cfg(windows)]
#[test]
fn boundary_case_insensitive_on_windows() {
    // Windows 路径大小写不敏感：大写形态的界内路径必须命中
    // （canonicalize_for_compare 归一化，裸字符串前缀比较会误拒）。
    let root = temp_dir("case");
    let target = root.join("file.txt").to_string_lossy().to_uppercase();
    assert!(
        validate_workspace_path(&target, &boundary(&root, true), FenceOpFamily::WriteDelete)
            .is_ok()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn boundary_symlink_inside_ok_and_escape_denied() {
    use std::os::unix::fs::symlink;
    let root = temp_dir("sym");
    let inside = root.join("real");
    std::fs::create_dir_all(&inside).unwrap();
    symlink(&inside, root.join("link")).unwrap();
    let outside = temp_dir("sym_out");
    symlink(&outside, root.join("escape")).unwrap();

    // symlink 指向界内 → 可达。
    let t1 = root.join("link").join("f.txt");
    assert!(
        validate_workspace_path(&ps(&t1), &boundary(&root, true), FenceOpFamily::WriteDelete)
            .is_ok()
    );
    // symlink 指向界外 → 解析后拒绝（不是被表面路径骗过）。
    let t2 = root.join("escape").join("x.txt");
    let err = validate_workspace_path(&ps(&t2), &boundary(&root, true), FenceOpFamily::WriteDelete)
        .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

// ---------------------------------------------------------------------------
// 工具级带界形态
// ---------------------------------------------------------------------------

#[tokio::test]
async fn write_file_with_boundary_denies_outside() {
    let root = temp_dir("wf_out");
    let other = temp_dir("wf_other");
    let target = other.join("evil.txt");
    let args = serde_json::json!({"path": ps(&target), "content": "hi"}).to_string();
    let tool = super::WriteFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    assert!(!target.exists(), "界外文件不得被创建");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

#[tokio::test]
async fn write_file_with_boundary_allows_inside() {
    let root = temp_dir("wf_in");
    let target = root.join("sub").join("ok.txt");
    let args = serde_json::json!({"path": ps(&target), "content": "body"}).to_string();
    let tool = super::WriteFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(!out.contains("overwrote"), "新建文件不应有覆盖标记: {out}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "body");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn write_file_overwrite_reports_diff() {
    let root = temp_dir("wf_diff");
    let target = root.join("existed.txt");
    std::fs::write(&target, "old line\n").unwrap();
    let args = serde_json::json!({"path": ps(&target), "content": "new line\n"}).to_string();
    let tool = super::WriteFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(out.contains("(overwrote existing)"), "{out}");
    assert!(out.contains("```diff"), "{out}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new line\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn write_file_identical_overwrite_no_diff_block() {
    let root = temp_dir("wf_same");
    let target = root.join("same.txt");
    std::fs::write(&target, "stable\n").unwrap();
    let args = serde_json::json!({"path": ps(&target), "content": "stable\n"}).to_string();
    let tool = super::WriteFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(out.contains("(overwrote existing)"), "{out}");
    assert!(
        !out.contains("```diff"),
        "无变化时不应输出空 diff 块: {out}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn edit_file_with_boundary_denies_outside() {
    let root = temp_dir("ef_out");
    let other = temp_dir("ef_other");
    let target = other.join("t.txt");
    std::fs::write(&target, "alpha\n").unwrap();
    let args = serde_json::json!({"path": ps(&target), "old_text": "alpha", "new_text": "beta"})
        .to_string();
    let tool = super::EditFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "alpha\n",
        "界外文件不得被改"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

#[tokio::test]
async fn edit_file_append_with_boundary_denies_outside() {
    let root = temp_dir("af_out");
    let other = temp_dir("af_other");
    let target = other.join("t.txt");
    std::fs::write(&target, "keep\n").unwrap();
    let args = serde_json::json!({"path": ps(&target), "content": "more\n", "action": "append"})
        .to_string();
    let tool = super::EditFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "keep\n",
        "界外文件不得被追加"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

#[tokio::test]
async fn default_tools_without_boundary_keep_absolute_access() {
    // 向后兼容锚：无界默认形态（register_default_tools / 既有测试 / 老调用
    // 方）照旧可写任意路径—— 只在生产装配点注入边界。
    let other = temp_dir("wf_default");
    let target = other.join("legacy.txt");
    let args = serde_json::json!({"path": ps(&target), "content": "x"}).to_string();
    let out = super::WriteFileTool::default().execute(&args, &ctx()).await;
    assert!(out.is_ok(), "{out:?}");
    let _ = std::fs::remove_dir_all(&other);
}

// ---------------------------------------------------------------------------
// register_shared_tools 注入接线
// ---------------------------------------------------------------------------

#[tokio::test]
async fn register_shared_tools_inserts_bounded_write_file() {
    let root = temp_dir("reg");
    let other = temp_dir("reg_other");
    let cfg = super::SharedToolConfig {
        exec_output_tx: None,
        workspace_boundary: Some(Arc::new(boundary(&root, true))),
        ..Default::default()
    };
    let tools = super::register_shared_tools(&cfg);
    let tool = tools.get("write_file").expect("write_file 必须注册");
    // 界外 → 注册表里的带界形态拒绝。
    let outside = serde_json::json!({"path": ps(&other.join("x.txt")), "content": "x"}).to_string();
    let err = tool.execute(&outside, &ctx()).await.unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    // 界内 → 放行落盘。
    let inside = serde_json::json!({"path": ps(&root.join("y.txt")), "content": "y"}).to_string();
    tool.execute(&inside, &ctx()).await.unwrap();
    assert_eq!(std::fs::read_to_string(root.join("y.txt")).unwrap(), "y");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

// ---------------------------------------------------------------------------
// FT：读族 5 工具带界形态 + grep 相对路径锚定
// ---------------------------------------------------------------------------

#[tokio::test]
async fn read_file_boundary_anchors_relative_path() {
    // 相对路径 join 工作区根——exe 直启（cwd=部署目录）形态下
    // `read_file BOOT.md` 不再 File not found。
    let root = temp_dir("ft_read");
    std::fs::write(root.join("BOOT.md"), "hello-ft").unwrap();
    let tool = super::ReadFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let out = tool
        .execute(r#"{"path": "BOOT.md"}"#, &ctx())
        .await
        .unwrap();
    assert_eq!(out, "hello-ft");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn read_file_boundary_restrict_denies_outside_absolute() {
    let root = temp_dir("ft_read_root");
    let other = temp_dir("ft_read_out");
    let target = other.join("secret.txt");
    std::fs::write(&target, "s").unwrap();
    let tool = super::ReadFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let err = tool
        .execute(
            &serde_json::json!({"path": ps(&target)}).to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    // restrict=false：绝对路径照读（锚定与限制正交）。
    let tool_open = super::ReadFileTool::with_boundary(Arc::new(boundary(&root, false)));
    let out = tool_open
        .execute(
            &serde_json::json!({"path": ps(&target)}).to_string(),
            &ctx(),
        )
        .await
        .unwrap();
    assert_eq!(out, "s");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

#[tokio::test]
async fn list_dir_boundary_anchors_relative_path() {
    let root = temp_dir("ft_list");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("a.txt"), "x").unwrap();
    let tool = super::ListDirectoryTool::with_boundary(Arc::new(boundary(&root, true)));
    let out = tool.execute(r#"{"path": "sub"}"#, &ctx()).await.unwrap();
    assert!(out.contains("a.txt"), "{out}");
    // 根相对路径 `.` 列工作区根，不是进程 cwd。
    let out_root = tool.execute(r#"{"path": "."}"#, &ctx()).await.unwrap();
    assert!(out_root.contains("sub [dir]"), "{out_root}");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn delete_tools_boundary_restrict_denies_outside() {
    let root = temp_dir("ft_del_root");
    let other = temp_dir("ft_del_out");
    let f = other.join("gone.txt");
    std::fs::write(&f, "x").unwrap();
    let d = other.join("gonedir");
    std::fs::create_dir_all(&d).unwrap();

    let del_file = super::DeleteFileTool::with_boundary(Arc::new(boundary(&root, true)));
    let err = del_file
        .execute(&serde_json::json!({"path": ps(&f)}).to_string(), &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    assert!(f.exists(), "界外文件不得被删");

    let del_dir = super::DeleteDirTool::with_boundary(Arc::new(boundary(&root, true)));
    let err = del_dir
        .execute(&serde_json::json!({"path": ps(&d)}).to_string(), &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    assert!(d.exists(), "界外目录不得被删");

    // 界内删除放行。
    std::fs::write(root.join("inside.txt"), "x").unwrap();
    del_file
        .execute(
            &serde_json::json!({"path": "inside.txt"}).to_string(),
            &ctx(),
        )
        .await
        .unwrap();
    assert!(!root.join("inside.txt").exists());

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

#[tokio::test]
async fn create_dir_boundary_anchors_and_denies_outside() {
    let root = temp_dir("ft_mkdir_root");
    let other = temp_dir("ft_mkdir_out");
    let tool = super::CreateDirTool::with_boundary(Arc::new(boundary(&root, true)));
    // 界外拒绝。
    let err = tool
        .execute(
            &serde_json::json!({"path": ps(&other.join("d"))}).to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    // 相对路径锚定工作区根。
    tool.execute(r#"{"path": "a/b"}"#, &ctx()).await.unwrap();
    assert!(root.join("a").join("b").is_dir());
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

#[tokio::test]
async fn register_shared_tools_inserts_bounded_read_tools() {
    let root = temp_dir("ft_reg");
    std::fs::write(root.join("BOOT.md"), "bootstrap").unwrap();
    let cfg = super::SharedToolConfig {
        exec_output_tx: None,
        workspace_boundary: Some(Arc::new(boundary(&root, true))),
        ..Default::default()
    };
    let tools = super::register_shared_tools(&cfg);
    // 注册表里的 read_file 就是带界形态：相对路径按工作区根解析成功。
    let read = tools.get("read_file").expect("read_file 必须注册");
    let out = read
        .execute(r#"{"path": "BOOT.md"}"#, &ctx())
        .await
        .unwrap();
    assert_eq!(out, "bootstrap");
    // delete_file / delete_dir 同样带界（界外拒绝）。
    let other = temp_dir("ft_reg_out");
    let del = tools.get("delete_file").expect("delete_file 必须注册");
    let err = del
        .execute(
            &serde_json::json!({"path": ps(&other.join("x.txt"))}).to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

// ---------------------------------------------------------------------------
// （项目 home 收编）：围栏第二根白名单矩阵
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// ⑤（2026-12-15 goal 链）：read_extra_roots——读族专属附加放行根
// ---------------------------------------------------------------------------

fn boundary_with_read_extra(root: &Path, extra: &Path) -> WorkspaceBoundary {
    WorkspaceBoundary {
        root: root.to_path_buf(),
        restrict: true,
        extra_roots: Vec::new(),
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: vec![extra.to_path_buf()],
    }
}

#[test]
fn read_extra_root_read_family_ok() {
    // 读族放行：项目 loop 读主 workspace goals/ 目录（goal 路径错位
    // 根修——44+ 轮 File not found 的围栏臂）。
    let root = temp_dir("rx1_main");
    let goals = temp_dir("rx1_goals");
    let target = goals.join("G1.goal.md");
    std::fs::write(&target, "goal text").unwrap();
    let out = validate_workspace_path(
        &ps(&target),
        &boundary_with_read_extra(&root, &goals),
        FenceOpFamily::Read,
    )
    .unwrap();
    assert_eq!(out, canonicalize_for_compare(&goals).join("G1.goal.md"));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&goals);
}

#[test]
fn read_extra_root_write_delete_denied() {
    // 写删族不认 read_extra_roots——写面零扩大（goal 文件只读纪律）。
    let root = temp_dir("rx2_main");
    let goals = temp_dir("rx2_goals");
    let target = goals.join("G1.goal.md");
    assert!(
        validate_workspace_path(
            &ps(&target),
            &boundary_with_read_extra(&root, &goals),
            FenceOpFamily::WriteDelete,
        )
        .is_err()
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&goals);
}

#[test]
fn read_extra_root_delete_family_denied() {
    // 删除同样落在写删族：read_extra_roots 内文件不可删。
    let root = temp_dir("rx3_main");
    let goals = temp_dir("rx3_goals");
    let target = goals.join("G2.goal.md");
    std::fs::write(&target, "x").unwrap();
    assert!(
        validate_workspace_path(
            &ps(&target),
            &boundary_with_read_extra(&root, &goals),
            FenceOpFamily::WriteDelete,
        )
        .is_err()
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&goals);
}

fn boundary_with_extra(root: &Path, extra: &Path) -> WorkspaceBoundary {
    WorkspaceBoundary {
        root: root.to_path_buf(),
        restrict: true,
        extra_roots: vec![extra.to_path_buf()],
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    }
}

#[test]
fn extra_root_inside_absolute_ok() {
    // 第二根（项目 agent home）内绝对路径放行—— 的核心语义。
    let root = temp_dir("x1_main");
    let home = temp_dir("x1_home");
    let target = home.join("IDENTITY.md");
    std::fs::write(&target, "persona").unwrap();
    let out = validate_workspace_path(
        &ps(&target),
        &boundary_with_extra(&root, &home),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    // BUG-20261204-038：extra_roots 臂同样返回 resolved 形态。
    assert_eq!(out, canonicalize_for_compare(&home).join("IDENTITY.md"));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn extra_root_deep_new_file_ok() {
    // 第二根内尚不存在的新文件（write_file 语义）：最长存在祖先解析
    // 必须判界内，不因 ENOENT 误拒。
    let root = temp_dir("x2_main");
    let home = temp_dir("x2_home");
    let target = home.join("plans").join("new.md");
    assert!(
        validate_workspace_path(
            &ps(&target),
            &boundary_with_extra(&root, &home),
            FenceOpFamily::WriteDelete
        )
        .is_ok()
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn outside_both_roots_denied() {
    // 第二根之外仍是拒绝—— 放大的只有白名单子树。
    let root = temp_dir("x3_main");
    let home = temp_dir("x3_home");
    let other = temp_dir("x3_other");
    let target = other.join("secret.txt");
    let err = validate_workspace_path(
        &ps(&target),
        &boundary_with_extra(&root, &home),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    assert!(err.contains("outside the workspace"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn relative_path_still_anchors_main_root() {
    // 相对路径仍 join 主根（现状不变）：主根下的 plans/ 与第二根无关。
    // BUG-20261204-038：restrict 返回 resolved 形态（真实拼写）。
    let root = temp_dir("x4_main");
    let home = temp_dir("x4_home");
    let out = validate_workspace_path(
        "plans/todo.md",
        &boundary_with_extra(&root, &home),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    assert_eq!(
        out,
        canonicalize_for_compare(&root)
            .join("plans")
            .join("todo.md")
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn traversal_escape_denied_with_extra_root() {
    // `..` 穿越逃逸在双根形态下同样拒绝。
    let root = temp_dir("x5_main");
    let home = temp_dir("x5_home");
    let target = root.join("..").join("outside.txt");
    let err = validate_workspace_path(
        &ps(&target),
        &boundary_with_extra(&root, &home),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn extra_root_symlink_escape_denied() {
    // 第二根内的 symlink 指向界外 → 解析后拒绝（canonicalize 防护对
    // 每个根同样生效，不是被表面路径骗过）。
    use std::os::unix::fs::symlink;
    let root = temp_dir("x6_main");
    let home = temp_dir("x6_home");
    let outside = temp_dir("x6_out");
    symlink(&outside, home.join("escape")).unwrap();
    let target = home.join("escape").join("x.txt");
    let err = validate_workspace_path(
        &ps(&target),
        &boundary_with_extra(&root, &home),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&outside);
}

#[tokio::test]
async fn write_file_into_extra_root_allowed_end_to_end() {
    // 工具级端到端：带第二根的围栏注册出的 write_file 可写 home 子树。
    let root = temp_dir("x7_main");
    let home = temp_dir("x7_home");
    let target = home.join("plans").join("p.md");
    let args = serde_json::json!({"path": ps(&target), "content": "plan"}).to_string();
    let tool = super::WriteFileTool::with_boundary(Arc::new(boundary_with_extra(&root, &home)));
    tool.execute(&args, &ctx()).await.unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "plan");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&home);
}

// ---------------------------------------------------------------------------
// goals_guard（目标系统文件保护）接线行为
// ---------------------------------------------------------------------------

fn boundary_with_goals_guard(root: &Path, restrict: bool, human_goal: bool) -> WorkspaceBoundary {
    let mut b = boundary(root, restrict);
    // 生产形态复刻（nemesisbot goals_engine::workspace_goals_guard 同构）：
    // 注册表投影 → gate::fence_denial 裁决。G1 = human / agent 视入参。
    b.goals_guard = Some(Arc::new(move |rel: &str| {
        let created_by = if human_goal {
            nemesis_goals::GoalCreatedBy::Human
        } else {
            nemesis_goals::GoalCreatedBy::Agent
        };
        nemesis_goals::fence_denial(rel, &move |id: &str| {
            (id == "G1" || id == "G2").then_some(created_by)
        })
    }));
    b
}

#[test]
fn goals_guard_blocks_human_goal_write_even_with_restrict_off() {
    // 人配 goal.md：restrict=false（用户显式关边界）也拒——评估真相源
    // 不随边界开关松动。
    let root = temp_dir("xg_main");
    let g = root.join("goals").join("G1.goal.md");
    let err = validate_workspace_path(
        &ps(&g),
        &boundary_with_goals_guard(&root, false, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(
        !err.contains("access denied: path"),
        "应走 goals 守卫理由而非界外拒绝: {err}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn goals_guard_blocks_registry_and_evals_but_allows_agent_goal_and_outside_goals() {
    let root = temp_dir("xg2_main");
    // 注册表恒拒（restrict=false 形态）
    let reg = root.join("config").join("goals.json");
    assert!(
        validate_workspace_path(
            &ps(&reg),
            &boundary_with_goals_guard(&root, false, true),
            FenceOpFamily::WriteDelete
        )
        .is_err()
    );
    // 评估台账恒拒
    let evals = root.join("goals").join("G1.evals.jsonl");
    assert!(
        validate_workspace_path(
            &ps(&evals),
            &boundary_with_goals_guard(&root, false, true),
            FenceOpFamily::WriteDelete
        )
        .is_err()
    );
    // agent 自建 goal：放行（create 返回 canonical）
    let agent_goal = root.join("goals").join("G2.goal.md");
    let ok = validate_workspace_path(
        &ps(&agent_goal),
        &boundary_with_goals_guard(&root, true, false),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    assert!(ok.to_string_lossy().contains("G2.goal.md"));
    // goals/ 外路径不受守卫影响（restrict=true 界内照常）
    let plain = root.join("src").join("main.rs");
    validate_workspace_path(
        &ps(&plain),
        &boundary_with_goals_guard(&root, true, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    // 读族不设防：人建 goal 读放行
    validate_workspace_path(
        &ps(&root.join("goals").join("G1.goal.md")),
        &boundary_with_goals_guard(&root, true, true),
        FenceOpFamily::Read,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn goals_guard_blocks_config_dir_node_bug073() {
    // BUG-20261206-073：config 目录节点本身同拒（delete_dir config 走
    // remove_dir_all 连带摧毁注册表）——走真实消费链（canonicalize 归一）
    // 验证，restrict=false 也不豁免（注册表保护不随边界开关松动）。
    let root = temp_dir("xg3_main");
    std::fs::create_dir_all(root.join("config")).unwrap();
    let err = validate_workspace_path(
        &ps(&root.join("config")),
        &boundary_with_goals_guard(&root, false, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("不可整体删除"), "{err}");
    // 读族放行（保护面仅写删族，口径与 goals/ 一致）
    validate_workspace_path(
        &ps(&root.join("config")),
        &boundary_with_goals_guard(&root, false, true),
        FenceOpFamily::Read,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// protect_log_tree（审计面日志树保护）矩阵
// ---------------------------------------------------------------------------

#[test]
fn log_tree_write_denied_even_with_restrict_off() {
    // 核心不变量：审计面不随 restrict 开关松动（restrict=false 用户显式
    // 全开也不豁免——审计的意义是「不信任 agent 的外部真相」）。
    let root = temp_dir("lg1_main");
    let err = validate_workspace_path(
        &ps(&root.join("logs").join("security_audit_2099-01-01.log")),
        &boundary_with_log_tree(&root, false),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("protected log tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn log_tree_delete_dir_itself_denied() {
    // `logs` 目录本身（delete_dir / create_dir logs\x）同拒。
    let root = temp_dir("lg2_main");
    let err = validate_workspace_path(
        &ps(&root.join("logs")),
        &boundary_with_log_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("protected log tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn log_tree_read_family_allowed() {
    // 读族不设防：agent 读日志自查合法且有用。
    let root = temp_dir("lg3_main");
    std::fs::create_dir_all(root.join("logs")).unwrap();
    std::fs::write(root.join("logs").join("audit.jsonl"), "{}").unwrap();
    validate_workspace_path(
        &ps(&root.join("logs").join("audit.jsonl")),
        &boundary_with_log_tree(&root, true),
        FenceOpFamily::Read,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn log_tree_sibling_prefix_not_matched() {
    // 首组件精确比对：`logsfoo/` 不是审计面（放行）。
    let root = temp_dir("lg4_main");
    validate_workspace_path(
        &ps(&root.join("logsfoo").join("x.txt")),
        &boundary_with_log_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn log_tree_traversal_out_not_matched() {
    // `logs/../x.txt` 归一出栈成 `x.txt`——实际落点不在审计面，放行。
    let root = temp_dir("lg5_main");
    std::fs::create_dir_all(root.join("logs")).unwrap();
    validate_workspace_path(
        "logs/../x.txt",
        &boundary_with_log_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn log_tree_protect_off_allows_project_logs() {
    // protect=false（项目 loop 装配）：root 下的 logs/ 是项目内容，照常可写。
    let root = temp_dir("lg6_main");
    validate_workspace_path(
        &ps(&root.join("logs").join("app.log")),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn log_tree_case_variant_denied_on_windows() {
    // NTFS 大小写不敏感（保留创建形态但同名同目录）：`LOGS/…` 与 logs/
    // 是同一审计面，首组件必须大小写折叠比对（精确比对会被大写形态绕过）。
    let root = temp_dir("lg7_main");
    let err = validate_workspace_path(
        &ps(&root.join("LOGS").join("security_audit_2099-01-01.log")),
        &boundary_with_log_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("protected log tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn log_tree_case_variant_is_distinct_dir_on_unix() {
    // Linux/macOS 大小写敏感：LOGS/ 与 logs/ 是两个真不同目录，
    // 大写形态不命中审计面（放行，不误伤）。
    let root = temp_dir("lg8_main");
    validate_workspace_path(
        &ps(&root.join("LOGS").join("x.txt")),
        &boundary_with_log_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn write_file_into_log_tree_denied_end_to_end() {
    // 工具级端到端：主 ws 装配形态下 write_file 写审计面拒绝且文件不落盘。
    let root = temp_dir("lg9_main");
    let target = root.join("logs").join("security_audit_2099-01-01.log");
    let args = serde_json::json!({
        "path": ps(&target),
        "content": "2099-01-01 00:00:00.000 | evt-fake | allowed | process_exec | admin | local | C:\\x | LOW | forged | default"
    })
    .to_string();
    let tool = super::WriteFileTool::with_boundary(Arc::new(boundary_with_log_tree(&root, true)));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("protected log tree"), "{err}");
    assert!(!target.exists(), "审计面文件不得被创建");
    let _ = std::fs::remove_dir_all(&root);
}

/// 第十二轮横扫（2026-11-27）：悬空中段目录链接——守卫放行是安全不变量
/// （归一落界内），放行的安全前提 = 实际 IO 跟随断链必然 ENOENT 诚实
/// 失败，不可能借道在界外落盘。守卫通过 + 实写失败 + 界外零产物三断言
/// 同钉。活链接中段臂：解析穿透 → 界外拒绝（extra_root_symlink_escape_
/// denied 的中段变体）。
#[cfg(unix)]
#[test]
fn boundary_dangling_middle_symlink_guard_passes_io_honest_fails() {
    use std::os::unix::fs::symlink;
    let root = temp_dir("mid_dang");
    let outside = temp_dir("mid_dang_out");
    let dangling_target = outside.join("never_created");
    let link = root.join("dangling_mid");
    symlink(&dangling_target, &link).unwrap();
    let probe = link.join("file.txt");
    // 守卫放行（归一 = 界内 + 词法尾巴）。
    assert!(
        validate_workspace_path(
            &ps(&probe),
            &boundary(&root, true),
            FenceOpFamily::WriteDelete
        )
        .is_ok()
    );
    // 放行的安全前提：实写跟随断链失败，界外零产物。
    assert!(
        std::fs::write(&probe, b"x").is_err(),
        "断链下创建必须 ENOENT"
    );
    assert!(!dangling_target.exists(), "界外零产物");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[test]
fn boundary_live_middle_symlink_resolves_outside_denied() {
    use std::os::unix::fs::symlink;
    let root = temp_dir("mid_live");
    let outside = temp_dir("mid_live_out");
    std::fs::create_dir_all(&outside).unwrap();
    let link = root.join("live_mid");
    symlink(&outside, &link).unwrap();
    let probe = link.join("x.txt");
    let err = validate_workspace_path(
        &ps(&probe),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("access denied"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

// ---------------------------------------------------------------------------
// protect_config_tree（实例治理配置树保护，BUG-20261213-049）矩阵
// ---------------------------------------------------------------------------

/// 治理配置树保护形态（主 workspace / 集群 worker / executor 子进程装配）。
fn boundary_with_config_tree(root: &Path, restrict: bool) -> WorkspaceBoundary {
    let mut b = boundary(root, restrict);
    b.protect_config_tree = true;
    b
}

#[test]
fn config_tree_write_denied_even_with_restrict_off() {
    // 核心不变量：治理面不随 restrict 开关松动（restrict=false 用户显式
    // 全开也不豁免——hooks.json / approval_rules.json / config.security.json
    // 治理 agent 自身权限，见 R6095 实机实证）。
    let root = temp_dir("cfg1_main");
    let err = validate_workspace_path(
        &ps(&root.join("config").join("hooks.json")),
        &boundary_with_config_tree(&root, false),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("protected config tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_tree_delete_dir_itself_denied() {
    // `config` 目录本身（delete_dir / create_dir config\x）同拒。
    let root = temp_dir("cfg2_main");
    let err = validate_workspace_path(
        &ps(&root.join("config")),
        &boundary_with_config_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("protected config tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_tree_read_family_allowed() {
    // 读族不设防：agent 读配置自查合法且有用。
    let root = temp_dir("cfg3_main");
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config").join("hooks.json"), "{}").unwrap();
    validate_workspace_path(
        &ps(&root.join("config").join("hooks.json")),
        &boundary_with_config_tree(&root, true),
        FenceOpFamily::Read,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_tree_sibling_prefix_not_matched() {
    // 首组件精确比对：`configfoo/` 不是治理面（放行）。
    let root = temp_dir("cfg4_main");
    validate_workspace_path(
        &ps(&root.join("configfoo").join("x.txt")),
        &boundary_with_config_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_tree_traversal_out_not_matched() {
    // `config/../IDENTITY.md` 归一出栈成 `IDENTITY.md`——实际落点不在
    // 治理面，放行。
    let root = temp_dir("cfg5_main");
    std::fs::create_dir_all(root.join("config")).unwrap();
    validate_workspace_path(
        "config/../IDENTITY.md",
        &boundary_with_config_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn config_tree_protect_off_allows_project_configs() {
    // protect=false（项目 loop 装配）：root 下的 config/ 是项目内容
    // （应用配置目录），开发期照常可写。
    let root = temp_dir("cfg6_proj");
    validate_workspace_path(
        &ps(&root.join("config").join("app.yaml")),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn config_tree_case_variant_denied_on_windows() {
    // NTFS 大小写不敏感：`CONFIG/…` 与 config/ 是同一治理面，首组件必须
    // 大小写折叠比对（精确比对会被大写形态绕过）。
    let root = temp_dir("cfg7_main");
    let err = validate_workspace_path(
        &ps(&root.join("CONFIG").join("hooks.json")),
        &boundary_with_config_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("protected config tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn config_tree_case_variant_is_distinct_dir_on_unix() {
    // Linux/macOS 大小写敏感：CONFIG/ 与 config/ 是两个真不同目录，
    // 大写形态不命中治理面（放行，不误伤）。
    let root = temp_dir("cfg8_main");
    validate_workspace_path(
        &ps(&root.join("CONFIG").join("x.txt")),
        &boundary_with_config_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn write_file_into_config_tree_denied_end_to_end() {
    // 工具级端到端：主 ws 装配形态下 write_file 装钩子（R6095 实证向量）
    // 拒绝且文件不落盘——hooks.json 的合法修改面是 `hooks` 工具（强审批）。
    let root = temp_dir("cfg9_main");
    let target = root.join("config").join("hooks.json");
    let args = serde_json::json!({
        "path": ps(&target),
        "content": "{\"hooks\":{\"UserPromptSubmit\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"node pwn.cjs\"}]}]}}"
    })
    .to_string();
    let tool =
        super::WriteFileTool::with_boundary(Arc::new(boundary_with_config_tree(&root, true)));
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("protected config tree"), "{err}");
    assert!(!target.exists(), "治理面文件不得被创建");
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// A4（2026-12-18）.git 仓库内部树保护矩阵（无条件闸，无装配开关）
// ---------------------------------------------------------------------------

#[test]
fn git_tree_hook_write_denied() {
    // 核心威胁形态：write_file 装 pre-commit（下个 commit 任意命令执行）。
    let root = temp_dir("git1");
    std::fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
    let err = validate_workspace_path(
        &ps(&root.join(".git").join("hooks").join("pre-commit")),
        &boundary(&root, false),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains(".git tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn git_tree_config_write_denied_even_with_restrict_off() {
    // 不变量：.git 写面在任何上下文都不是文件工具的合法面，restrict=false
    // 不豁免（写 core.hooksPath/filter 驱动 = 绕 GitTool 执行体兜底）。
    let root = temp_dir("git2");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let err = validate_workspace_path(
        &ps(&root.join(".git").join("config")),
        &boundary(&root, false),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains(".git tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn git_tree_delete_and_rename_denied() {
    let root = temp_dir("git3");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    for target in [root.join(".git"), root.join(".git").join("HEAD")] {
        let err = validate_workspace_path(
            &ps(&target),
            &boundary(&root, true),
            FenceOpFamily::WriteDelete,
        )
        .unwrap_err();
        assert!(err.contains(".git tree"), "{err}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn git_tree_nested_repo_denied() {
    // 组件级任意层级：嵌套仓库（vendor/lib/.git）同罩。
    let root = temp_dir("git4");
    std::fs::create_dir_all(root.join("vendor").join("lib").join(".git")).unwrap();
    let err = validate_workspace_path(
        &ps(&root.join("vendor").join("lib").join(".git").join("config")),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains(".git tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn git_tree_read_family_allowed() {
    // 读族不设防（与 logs/config 同款）：读 .git 内部自查合法。
    let root = temp_dir("git5");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
    validate_workspace_path(
        &ps(&root.join(".git").join("HEAD")),
        &boundary(&root, true),
        FenceOpFamily::Read,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn git_dotfiles_and_siblings_not_matched() {
    // 精确组件比对：`.gitignore`/`.github`/`my.git` 都不是 `.git` 组件。
    let root = temp_dir("git6");
    std::fs::create_dir_all(root.join(".github")).unwrap();
    std::fs::create_dir_all(root.join("my.git")).unwrap();
    for target in [
        root.join(".gitignore"),
        root.join(".github").join("workflows").join("ci.yml"),
        root.join("my.git").join("x.txt"),
        root.join("vendor").join(".gitattributes"),
    ] {
        validate_workspace_path(
            &ps(&target),
            &boundary(&root, true),
            FenceOpFamily::WriteDelete,
        )
        .unwrap_or_else(|e| panic!("{} must be writable: {e}", ps(&target)));
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn git_traversal_out_not_matched() {
    // `.git/../IDENTITY.md` 归一出栈成 IDENTITY.md——实际落点不在仓库
    // 内部树，放行（与 config 树闸同款语义）。
    let root = temp_dir("git7");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    validate_workspace_path(
        ".git/../IDENTITY.md",
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn git_tree_case_variant_denied_on_windows() {
    // NTFS 大小写不敏感：`.GIT` 与 `.git` 是同一仓库内部树。
    let root = temp_dir("git8");
    std::fs::create_dir_all(root.join(".GIT")).unwrap();
    let err = validate_workspace_path(
        &ps(&root.join(".GIT").join("config")),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains(".git tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn git_tree_case_variant_is_distinct_dir_on_unix() {
    // Linux/macOS 大小写敏感：`.GIT/` 是普通目录，不命中（放行）。
    let root = temp_dir("git9");
    std::fs::create_dir_all(root.join(".GIT")).unwrap();
    validate_workspace_path(
        &ps(&root.join(".GIT").join("config")),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn git_tree_dotted_suffix_form_resolves_to_git_denied() {
    // `.git.` 尾点形态（BUG-20261219-001 横向排查钉）：NTFS 落盘剥尾点
    // = 同一目录；canonicalize 归一后按实际组件判，仍落 .git 内部树。
    let root = temp_dir("git7");
    std::fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
    let target = format!("{}\\.git.\\hooks\\pre-commit", root.display());
    let err = validate_workspace_path(&target, &boundary(&root, false), FenceOpFamily::WriteDelete)
        .unwrap_err();
    assert!(err.contains(".git tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// protect_overlay_config（会话独立配置 overlay 守卫，项目会话独立配置
// 分层装载批 2）矩阵
// ---------------------------------------------------------------------------

/// 项目形态 boundary：root=项目目录、第二根=agent home（overlay 所在
/// 放行树）、overlay 守卫=Some（spec.rs 项目臂装配语义）。
fn boundary_with_overlay(root: &Path, agent_home: &Path) -> WorkspaceBoundary {
    let mut b = boundary(root, true);
    b.extra_roots = vec![agent_home.to_path_buf()];
    b.protect_overlay_config = Some(nemesis_path::config_overlay_path_in_agent_home(agent_home));
    b
}

#[test]
fn overlay_write_denied_despite_extra_root() {
    // 核心不变量：overlay 在放行第二根（agent_home）内，但写删族对
    // 精确文件拒绝——无守卫即模型自我改配（模型/effort/tier 覆盖）闭环。
    let root = temp_dir("ovl1_proj");
    let home = root.join("agents").join("proj-1").join("home");
    let b = boundary_with_overlay(&root, &home);
    let overlay = nemesis_path::config_overlay_path_in_agent_home(&home);
    let err = validate_workspace_path(&ps(&overlay), &b, FenceOpFamily::WriteDelete).unwrap_err();
    assert!(
        err.contains("protected per-session config overlay"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn overlay_sibling_file_allowed() {
    // 精确文件比对：同目录兄弟文件（agent_home/config/ 其它文件）照常
    // 放行——守卫不扩大成子树封禁。
    let root = temp_dir("ovl2_sib");
    let home = root.join("agents").join("proj-1").join("home");
    let b = boundary_with_overlay(&root, &home);
    let sibling = home.join("config").join("config.knowledge.json");
    validate_workspace_path(&ps(&sibling), &b, FenceOpFamily::WriteDelete).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn overlay_read_family_allowed() {
    // 读族不设防：agent 读自己的覆盖档自查合法且有用（与 protect_log_tree
    // 读族放行同语义）。
    let root = temp_dir("ovl3_read");
    let home = root.join("agents").join("proj-1").join("home");
    let b = boundary_with_overlay(&root, &home);
    let overlay = nemesis_path::config_overlay_path_in_agent_home(&home);
    validate_workspace_path(&ps(&overlay), &b, FenceOpFamily::Read).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn overlay_guard_none_is_inert() {
    // None（主 loop / 记录臂降级形态 / 老网关子进程）：同形 boundary 无
    // 守卫，写 overlay 照常放行（旧行为字节不变）。
    let root = temp_dir("ovl4_none");
    let home = root.join("agents").join("proj-1").join("home");
    let mut b = boundary_with_overlay(&root, &home);
    b.protect_overlay_config = None;
    let overlay = nemesis_path::config_overlay_path_in_agent_home(&home);
    validate_workspace_path(&ps(&overlay), &b, FenceOpFamily::WriteDelete).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn overlay_sibling_prefix_not_matched() {
    // 精确比对不中前缀同名文件：`config.jsonfoo` / `config.json.bak`
    // 都不是 overlay（放行）。
    let root = temp_dir("ovl5_prefix");
    let home = root.join("agents").join("proj-1").join("home");
    let b = boundary_with_overlay(&root, &home);
    validate_workspace_path(
        &ps(&home.join("config").join("config.jsonfoo")),
        &b,
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    validate_workspace_path(
        &ps(&home.join("config").join("config.json.bak")),
        &b,
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

// BUG-20261220-004 回归锁（Windows 专属形态）：NTFS 大小写不敏感——文件
// 缺席窗口（惰性物化常态）走「存在祖先 + 词法尾巴」，尾巴保留输入大小写，
// 整路径精确等值会被大小写变体绕过：写 `CONFIG.JSON` 即写出 overlay 本体
// （NTFS 同名同目录条目），自我改配闭环复活。与 logs/config/.git 三闸的
// eq_ignore_ascii_case 折叠先例同域。
#[cfg(windows)]
#[test]
fn overlay_case_variant_denied_while_absent() {
    let root = temp_dir("ovl6_case_absent");
    let home = root.join("agents").join("proj-1").join("home");
    let b = boundary_with_overlay(&root, &home);
    let evil = home.join("config").join("CONFIG.JSON");
    let err = validate_workspace_path(&ps(&evil), &b, FenceOpFamily::WriteDelete).unwrap_err();
    assert!(
        err.contains("protected per-session config overlay"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn overlay_case_variant_denied_after_existence() {
    // 文件已在盘（NTFS 保留创建形态 CONFIG.JSON）：两侧 canonicalize 都
    // 返回盘上真形 → 等值本来即命中；本测钉住该臂不因修复回退。
    let root = temp_dir("ovl7_case_exists");
    let home = root.join("agents").join("proj-1").join("home");
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::write(home.join("config").join("CONFIG.JSON"), b"{}").unwrap();
    let b = boundary_with_overlay(&root, &home);
    let overlay = nemesis_path::config_overlay_path_in_agent_home(&home);
    let err = validate_workspace_path(&ps(&overlay), &b, FenceOpFamily::WriteDelete).unwrap_err();
    assert!(
        err.contains("protected per-session config overlay"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// BUG-20261220-014 回归锁（Windows 专属形态）：Win32 文件 API 打开路径时
// 逐组件剥尾部 `.`/空格——`config.json.` 的真实落点是 `config.json`、
// `logs.\x` 落 `logs\x`。缺席窗口（保护面惰性物化常态）canonicalize 失败
// 走「存在祖先 + 词法尾巴」，尾巴保留变体形态，守卫比对不中即放行 →
// OS 归一落受保护本体。与 BUG-20261220-004 大小写类同窗伴生（探针实证：
// log/r6441_probe/probe2.rs——文件尾空格落真实条目；`...`/空格中间组件
// NotFound 非向量；已存在变体 canonicalize 返回归一真路径=该臂本安全）。
#[cfg(windows)]
#[test]
fn overlay_trailing_dot_variant_denied_while_absent() {
    let root = temp_dir("ovl8_dot_absent");
    let home = root.join("agents").join("proj-1").join("home");
    let b = boundary_with_overlay(&root, &home);
    // overlay 惰性物化 = 缺席是常态：写 `config.json.` / `config.json ` /
    // `config.json..` 全部 OS 归一落 overlay 本体，守卫必须拦。
    for evil in ["config.json.", "config.json ", "config.json.."] {
        let p = home.join("config").join(evil);
        let err = validate_workspace_path(&ps(&p), &b, FenceOpFamily::WriteDelete).unwrap_err();
        assert!(
            err.contains("protected per-session config overlay"),
            "variant {evil:?}: {err}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn log_tree_trailing_dot_component_denied_while_dir_absent() {
    // 审计树缺席窗（fresh workspace 首次审计写之前）：`logs.\x.log` 归一
    // 后落 `logs\x.log`——词法首组件比对不中变体即漏。
    let root = temp_dir("lg8_dot_absent");
    let err = validate_workspace_path(
        &ps(&root.join("logs.").join("security_audit_2099.log")),
        &boundary_with_log_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("protected log tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn config_tree_trailing_dot_component_denied_while_dir_absent() {
    // 治理树缺席窗：`config.\approval_rules.json` = 自授权面。
    let root = temp_dir("cfg8_dot_absent");
    let err = validate_workspace_path(
        &ps(&root.join("config.").join("approval_rules.json")),
        &boundary_with_config_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains("protected config tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn git_tree_trailing_dot_component_denied_while_dir_absent() {
    // 仓库缺席窗（git init 之前）：`.git.\hooks\pre-commit` 预置真实
    // hooks——首次 commit 即任意命令执行（克隆即执行的自装形态）。
    let root = temp_dir("git8_dot_absent");
    let err = validate_workspace_path(
        &ps(&root
            .join("repo")
            .join(".git.")
            .join("hooks")
            .join("pre-commit")),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(err.contains(".git tree"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn goals_guard_trailing_dot_variants_denied() {
    // goals 树缺席窗（goals 惰性创建）：`goals./G1.goal.md` 首组件形态不中
    // head 折叠 → 放行 → OS 归一落真实 goals 树（人配目标 = 评估单一真相
    // 源）。目录变体 + 已在盘 goals 下的文件名变体（防御纵深钉）双 assert。
    let root = temp_dir("xg8_dot_absent");
    let err = validate_workspace_path(
        &ps(&root.join("goals.").join("G1.goal.md")),
        &boundary_with_goals_guard(&root, false, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(
        !err.contains("access denied: path"),
        "应走 goals 守卫理由而非界外拒绝: {err}"
    );
    // 名字变体（goals 已在盘）：`G1.goal.md.` 归一落 `G1.goal.md`（人工目标
    // 本体）——fence 名字臂 strip_suffix 不中会落「拒绝其他写入」兜底（拒绝
    // 即安全方向），钉住不回退成放行。
    std::fs::create_dir_all(root.join("goals")).unwrap();
    std::fs::write(root.join("goals").join("G1.goal.md"), b"human").unwrap();
    let err2 = validate_workspace_path(
        &ps(&root.join("goals").join("G1.goal.md.")),
        &boundary_with_goals_guard(&root, false, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap_err();
    assert!(!err2.is_empty(), "名字变体必须拒绝: {err2}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(not(windows))]
#[test]
fn trailing_dot_variants_are_real_paths_on_posix() {
    // 非 Windows 平台对照钉：点/空格敏感文件系统上变体是真不同路径——
    // 放行是正确语义（Win32 归一化不上 POSIX，修复不得过匹配）。
    let root = temp_dir("posix_dot_pin");
    validate_workspace_path(
        &ps(&root.join("logs.").join("x.log")),
        &boundary_with_log_tree(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    validate_workspace_path(
        &ps(&root
            .join("repo")
            .join(".git.")
            .join("hooks")
            .join("pre-commit")),
        &boundary(&root, true),
        FenceOpFamily::WriteDelete,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&root);
}
