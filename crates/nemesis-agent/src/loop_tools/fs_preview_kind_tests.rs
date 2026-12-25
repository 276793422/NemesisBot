//! （R3123 / BUG-20261127-039）写族工具 preview kind 的路径解析同源回归。
//!
//! 根因：`WriteFileTool::preview` / `EditFileTool::preview`（append 分支）
//! 对**裸 args 路径**做 `Path::exists()` 判 Create/Modify，而 execute 经
//! `validate_workspace_path` 把相对路径解析到工作区落点。gateway 进程 CWD
//! ≠ 工作区 → 相对路径指向的工作区已有文件被系统性误报 Create → checkpoint
//! 快照按 Create 语义不读基线内容（content=None）→ rewind 落删除臂整删
//! 文件而非还原（JSON 形态无影子 tree，前向内容不可恢复）。
//!
//! 覆盖：
//! - 工具级：write_file 相对路径已存在=Modify / 不存在=Create；
//!   绝对路径界内已存在=Modify（旧行为保持）；界外路径（围栏必拒）=None。
//! - edit_file append 分支：相对路径已存在=Modify / 不存在=Create；
//!   action=edit 恒 Modify。
//! - checkpoint 级闭环锁：相对路径覆盖写的基线（Modify + 现盘内容）被
//!   快照捕获，restore_code_scoped 还原**上一版内容**而非删除文件。

use super::Tool;
use super::fs::{DeleteDirTool, DeleteFileTool, EditFileTool, WriteFileTool};
use crate::checkpoint::CheckpointStore;
use crate::context::RequestContext;
use crate::loop_tools::FileChangeKind;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::WorkspaceBoundary;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis_lt_prevkind_{}_{}_{}",
        tag,
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn boundary(root: &Path) -> WorkspaceBoundary {
    WorkspaceBoundary {
        root: root.to_path_buf(),
        restrict: true,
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
fn preview_write_rel_existing_is_modify() {
    let root = temp_root("mod");
    fs::write(root.join("a.txt"), "v1").unwrap();
    let tool = WriteFileTool::with_boundary(Arc::new(boundary(&root)));
    let fc = tool
        .preview(r#"{"path":"a.txt","content":"v2"}"#)
        .expect("in-root write must preview");
    assert!(
        matches!(fc.kind, FileChangeKind::Modify),
        "rel path to existing workspace file must preview Modify, got {:?}",
        fc.kind
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn preview_write_rel_missing_is_create() {
    let root = temp_root("new");
    let tool = WriteFileTool::with_boundary(Arc::new(boundary(&root)));
    let fc = tool
        .preview(r#"{"path":"new.txt","content":"v1"}"#)
        .expect("in-root write must preview");
    assert!(matches!(fc.kind, FileChangeKind::Create));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn preview_write_abs_existing_is_modify() {
    let root = temp_root("abs");
    let abs = root.join("a.txt");
    fs::write(&abs, "v1").unwrap();
    let tool = WriteFileTool::with_boundary(Arc::new(boundary(&root)));
    // JSON 里反斜杠是转义字符——测试用正斜杠形态（Windows API 同接受）。
    let args = format!(
        r#"{{"path":"{}","content":"v2"}}"#,
        abs.display().to_string().replace('\\', "/")
    );
    let fc = tool.preview(&args).expect("in-root write must preview");
    assert!(matches!(fc.kind, FileChangeKind::Modify));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn preview_write_outside_ws_returns_none() {
    let root = temp_root("out");
    let outside = std::env::temp_dir().join(format!(
        "nemesis_lt_prevkind_out_{}.txt",
        std::process::id()
    ));
    fs::write(&outside, "x").unwrap();
    let tool = WriteFileTool::with_boundary(Arc::new(boundary(&root)));
    let args = format!(r#"{{"path":"{}","content":"y"}}"#, outside.display());
    assert!(
        tool.preview(&args).is_none(),
        "fence-doomed out-of-root write must not preview a baseline"
    );
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_file(&outside);
}

#[test]
fn preview_edit_append_rel_existing_is_modify() {
    let root = temp_root("appmod");
    fs::write(root.join("a.txt"), "v1").unwrap();
    let tool = EditFileTool::with_boundary(Arc::new(boundary(&root)));
    let fc = tool
        .preview(r#"{"path":"a.txt","action":"append","content":"!"}"#)
        .expect("append must preview");
    assert!(matches!(fc.kind, FileChangeKind::Modify));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn preview_edit_append_rel_missing_is_create() {
    let root = temp_root("appnew");
    let tool = EditFileTool::with_boundary(Arc::new(boundary(&root)));
    let fc = tool
        .preview(r#"{"path":"b.txt","action":"append","content":"!"}"#)
        .expect("append must preview");
    assert!(matches!(fc.kind, FileChangeKind::Create));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn preview_edit_action_edit_is_modify() {
    let root = temp_root("edit");
    fs::write(root.join("a.txt"), "old").unwrap();
    let tool = EditFileTool::with_boundary(Arc::new(boundary(&root)));
    let fc = tool
        .preview(r#"{"path":"a.txt","old_text":"old","new_text":"new"}"#)
        .expect("edit must preview");
    assert!(matches!(fc.kind, FileChangeKind::Modify));
    let _ = fs::remove_dir_all(&root);
}

/// checkpoint 级闭环锁（数据破坏面的端到端钉死）：相对路径覆盖写必须
/// 捕获基线内容，rewind 还原**上一版**而非删除。旧代码此处 fc2.kind=Create
/// → 基线 content=None → restore 删除臂 → 文件丢失。
#[tokio::test]
async fn rewind_restores_rel_path_overwrite_baseline() {
    let root = temp_root("rt");
    let store = CheckpointStore::new(None, root.clone());
    let sess = "agent:prevkind/ws";
    let tool = WriteFileTool::with_boundary(Arc::new(boundary(&root)));

    // turn1：新建（Create，基线=不存在）。
    store.begin_for_session(1, "p1", Some(sess));
    let fc1 = tool
        .preview(r#"{"path":"a.txt","content":"v1"}"#)
        .expect("preview turn1");
    assert!(matches!(fc1.kind, FileChangeKind::Create));
    // 快照先于 execute（dispatch preview 阶段时序）。
    store.snapshot_for_session(&fc1, Some(sess)).await;
    fs::write(root.join("a.txt"), "v1").unwrap();
    store.seal_turn(1);

    // turn2：覆盖写（Modify，基线=现盘 v1）。
    store.begin_for_session(2, "p2", Some(sess));
    let fc2 = tool
        .preview(r#"{"path":"a.txt","content":"v2"}"#)
        .expect("preview turn2");
    assert!(
        matches!(fc2.kind, FileChangeKind::Modify),
        "overwrite of existing file must preview Modify (BUG-20261127-039)"
    );
    store.snapshot_for_session(&fc2, Some(sess)).await;
    fs::write(root.join("a.txt"), "v2").unwrap();
    store.seal_turn(2);

    // rewind：只移除 turn2 → 基线 v1 必须被**写回**（旧代码：文件被删）。
    let report = store.restore_code_scoped(2, Some(sess)).await;
    assert!(
        report.failures.is_empty(),
        "restore must succeed, failures={:?}",
        report.failures
    );
    assert!(
        report.written.iter().any(|p| p.ends_with("a.txt")),
        "baseline must be restored via write arm, written={:?} deleted={:?}",
        report.written,
        report.deleted
    );
    assert_eq!(
        fs::read_to_string(root.join("a.txt")).unwrap(),
        "v1",
        "rewind over overwrite turn must restore pre-turn content v1"
    );
    let _ = fs::remove_dir_all(&root);
}

// --------------------------------------------------------------------------
// BUG-20261224-009：DeleteFileTool::preview 围栏/存在性对齐（039 横扫「Delete
// 免疫」判词的漏审维度——判词只覆盖 Create 误报形态，未覆盖围栏/幻影基线）。
// preview 必须 mirror execute 的失败面：围栏必拒 → None（无基线可预览）、
// 不存在/是目录 → None（execute 报错不删），界内现存文件 → Some(Delete)。
// --------------------------------------------------------------------------

#[test]
fn preview_delete_outside_ws_returns_none() {
    let root = temp_root("del_out");
    let outside = temp_root("del_out_tgt");
    let out_file = outside.join("secret.txt");
    fs::write(&out_file, "outside content").unwrap();
    let tool = DeleteFileTool::with_boundary(Arc::new(boundary(&root)));
    let args = format!(
        r#"{{"path":"{}"}}"#,
        out_file.display().to_string().replace('\\', "/")
    );
    assert!(
        tool.preview(&args).is_none(),
        "fence-doomed out-of-root delete must not preview a baseline \
         (old code returned Some(Delete) on the raw declared path → checkpoint \
         read the outside file's content into turn snapshot and rewind wrote \
         it back unfenced)"
    );
    let _ = fs::remove_dir_all(&outside);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn preview_delete_missing_file_or_dir_returns_none() {
    let root = temp_root("del_noent");
    let tool = DeleteFileTool::with_boundary(Arc::new(boundary(&root)));
    assert!(
        tool.preview(r#"{"path":"ghost.txt"}"#).is_none(),
        "execute fails File not found — no baseline to preview"
    );
    fs::create_dir_all(root.join("subdir")).unwrap();
    assert!(
        tool.preview(r#"{"path":"subdir"}"#).is_none(),
        "execute rejects directories — no baseline to preview"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn preview_delete_in_root_existing_is_delete() {
    let root = temp_root("del_ok");
    fs::write(root.join("a.txt"), "v1").unwrap();
    let tool = DeleteFileTool::with_boundary(Arc::new(boundary(&root)));
    let fc = tool
        .preview(r#"{"path":"a.txt"}"#)
        .expect("in-root existing file delete must preview a baseline");
    assert!(
        matches!(fc.kind, FileChangeKind::Delete),
        "kind must stay Delete, got {:?}",
        fc.kind
    );
    let _ = fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// BUG-20261225-008：delete_dir 声明面（递归删目录此前零 preview 声明——
// JSON 快照形态下被删文件无基线，rewind 不可恢复 = 039 同害类）。
// ---------------------------------------------------------------------------

/// 目录内全部常规文件（含子目录递归）逐条声明 Delete。
#[test]
fn preview_delete_dir_declares_contained_files_as_delete() {
    let root = temp_root("ddir");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    fs::create_dir_all(root.join("sub/deep")).unwrap();
    fs::write(root.join("sub/a.txt"), "1").unwrap();
    fs::write(root.join("sub/deep/b.txt"), "2").unwrap();

    let fcs = tool.preview_all(r#"{"path":"sub"}"#);
    assert_eq!(fcs.len(), 2, "both regular files declared, got {:?}", fcs);
    assert!(
        fcs.iter().all(|f| matches!(f.kind, FileChangeKind::Delete)),
        "kind must be Delete, got {:?}",
        fcs
    );
    let paths = fcs
        .iter()
        .map(|f| f.path.replace('\\', "/"))
        .collect::<Vec<_>>();
    assert!(
        paths.iter().any(|p| p.ends_with("sub/a.txt")),
        "paths={paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.ends_with("sub/deep/b.txt")),
        "paths={paths:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// mirror execute 失败面（BUG-20261224-009 纪律）：不存在 / 普通文件 /
/// 围栏外 → execute 必死，preview 空清单（必死的删除无基线）。
#[test]
fn preview_delete_dir_execute_doomed_faces_are_empty() {
    let root = temp_root("ddire");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    assert!(tool.preview_all(r#"{"path":"nope"}"#).is_empty());
    fs::write(root.join("plain.txt"), "x").unwrap();
    assert!(tool.preview_all(r#"{"path":"plain.txt"}"#).is_empty());
    let outside = temp_root("ddirout");
    fs::create_dir_all(outside.join("d")).unwrap();
    // 正斜杠形态：JSON 合法解析后仍必须被围栏闸拒（反斜杠态解析失败落
    // lenient 回退同样拒，但那不是本钉要钉的路径）。
    let args = format!(
        r#"{{"path":"{}"}}"#,
        outside.join("d").display().to_string().replace('\\', "/")
    );
    assert!(
        tool.preview_all(&args).is_empty(),
        "outside-fence dir must not preview (BUG-20261127-048 contract)"
    );
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

/// 超帽：execute 诚实拒绝（fail-closed）且目录保留——JSON 形态下未声明
/// 的批量删除 = rewind 不可恢复，宁可拒绝。
#[tokio::test]
async fn execute_delete_dir_over_cap_refuses_and_keeps_dir() {
    let root = temp_root("ddircap");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    let dir = root.join("big");
    fs::create_dir_all(&dir).unwrap();
    for i in 0..1001 {
        fs::write(dir.join(format!("f{i:04}.txt")), "x").unwrap();
    }
    let args = format!(
        r#"{{"path":"{}"}}"#,
        dir.display().to_string().replace('\\', "/")
    );
    let err = tool
        .execute(
            &args,
            &RequestContext::new("web", "chat", "u", "agent:prevkind"),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("declaration cap"),
        "refusal must be honest, err={err}"
    );
    assert!(dir.exists(), "over-cap dir must be kept");
    let _ = fs::remove_dir_all(&root);
}

/// 帽内：正常删除不受新闸影响。
#[tokio::test]
async fn execute_delete_dir_under_cap_still_deletes() {
    let root = temp_root("ddirok");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    let dir = root.join("small");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.txt"), "x").unwrap();
    let args = format!(
        r#"{{"path":"{}"}}"#,
        dir.display().to_string().replace('\\', "/")
    );
    tool.execute(
        &args,
        &RequestContext::new("web", "chat", "u", "agent:prevkind"),
    )
    .await
    .unwrap();
    assert!(!dir.exists());
    let _ = fs::remove_dir_all(&root);
}

/// checkpoint 级闭环锁（039 #8 同款时序）：preview 声明 → 快照基线 →
/// execute 删除 → rewind → 被删文件**复活**且内容=删除前（旧代码零声明，
/// restore 无基线可还，文件永久丢失）。
#[tokio::test]
async fn rewind_restores_files_deleted_by_delete_dir() {
    let root = temp_root("ddirr");
    let store = CheckpointStore::new(None, root.clone());
    let sess = "agent:prevkind/ddir";
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    fs::create_dir_all(root.join("d")).unwrap();
    fs::write(root.join("d/a.txt"), "va").unwrap();
    fs::write(root.join("d/b.txt"), "vb").unwrap();

    store.begin_for_session(1, "p1", Some(sess));
    let fcs = tool.preview_all(r#"{"path":"d"}"#);
    assert_eq!(
        fcs.len(),
        2,
        "contained files declared for baseline capture"
    );
    // 快照先于 execute（dispatch preview 阶段时序）。
    for fc in &fcs {
        store.snapshot_for_session(fc, Some(sess)).await;
    }
    let args = format!(
        r#"{{"path":"{}"}}"#,
        root.join("d").display().to_string().replace('\\', "/")
    );
    tool.execute(
        &args,
        &RequestContext::new("web", "chat", "u", "agent:prevkind"),
    )
    .await
    .unwrap();
    assert!(!root.join("d").exists(), "dir deleted during turn");
    store.seal_turn(1);

    let report = store.restore_code_scoped(1, Some(sess)).await;
    assert!(
        report.failures.is_empty(),
        "restore must succeed, failures={:?}",
        report.failures
    );
    assert_eq!(
        fs::read_to_string(root.join("d/a.txt")).unwrap(),
        "va",
        "rewind must resurrect deleted file with pre-delete content"
    );
    assert_eq!(fs::read_to_string(root.join("d/b.txt")).unwrap(), "vb");
    let _ = fs::remove_dir_all(&root);
}

/// 符号链接条目不跟随不声明（FileSnap 无链接语义；059 同族不入栈）。
#[cfg(unix)]
#[test]
fn preview_delete_dir_skips_symlink_entries() {
    use std::os::unix::fs::symlink;
    let root = temp_root("ddirlnk");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    fs::create_dir_all(root.join("d")).unwrap();
    fs::write(root.join("d/real.txt"), "x").unwrap();
    symlink("/etc/hostname", root.join("d/link.txt")).unwrap();

    let fcs = tool.preview_all(r#"{"path":"d"}"#);
    assert_eq!(
        fcs.len(),
        1,
        "symlink entries must not be declared, got {:?}",
        fcs
    );
    let _ = fs::remove_dir_all(&root);
}

/// 恰在帽上（1000）必须放行——帽闸是 `>` 不是 `>=`。此钉防「off-by-one
/// 收紧」变异（R6528 纪律：守卫边界必须钉死，超帽钉只锁住越限侧）。
#[tokio::test]
async fn execute_delete_dir_at_cap_deletes() {
    let root = temp_root("ddircapok");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    let dir = root.join("exact");
    fs::create_dir_all(&dir).unwrap();
    for i in 0..1000 {
        fs::write(dir.join(format!("f{i:04}.txt")), "x").unwrap();
    }
    let args = format!(
        r#"{{"path":"{}"}}"#,
        dir.display().to_string().replace('\\', "/")
    );
    tool.execute(
        &args,
        &RequestContext::new("web", "chat", "u", "agent:prevkind"),
    )
    .await
    .unwrap();
    assert!(!dir.exists(), "at-cap dir must delete");
    let _ = fs::remove_dir_all(&root);
}

/// 超帽 preview 必空（execute 必拒，无基线可预览）——039 mirror 纪律的
/// 枚举臂补钉（BUG-20261225-013；008 首版只钉了 execute 侧拒绝面）。
#[test]
fn preview_delete_dir_over_cap_is_empty() {
    let root = temp_root("ddircappv");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    let dir = root.join("big");
    fs::create_dir_all(&dir).unwrap();
    for i in 0..1001 {
        fs::write(dir.join(format!("f{i:04}.txt")), "x").unwrap();
    }
    let fcs = tool.preview_all(r#"{"path":"big"}"#);
    assert!(
        fcs.is_empty(),
        "over-cap dir must not preview, got {} declarations",
        fcs.len()
    );
    let _ = fs::remove_dir_all(&root);
}

/// 总字节超快照预算：诚实拒绝且目录保留——数帽 1000 远未到，证明两道闸
/// 独立（BUG-20261225-014）。O(N²) 全量克隆持久化的快照体量必须被框住。
#[tokio::test]
async fn execute_delete_dir_over_budget_refuses_and_keeps_dir() {
    let root = temp_root("ddirbud");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    let dir = root.join("heavy");
    fs::create_dir_all(&dir).unwrap();
    // 预算常量 32MiB：单文件 33MiB 越限。
    let blob = vec![0u8; 33 * 1024 * 1024];
    fs::write(dir.join("blob.bin"), &blob).unwrap();
    drop(blob);
    let args = format!(
        r#"{{"path":"{}"}}"#,
        dir.display().to_string().replace('\\', "/")
    );
    let err = tool
        .execute(
            &args,
            &RequestContext::new("web", "chat", "u", "agent:prevkind"),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("snapshot budget"),
        "refusal must be honest, err={err}"
    );
    assert!(dir.exists(), "over-budget dir must be kept");
    let _ = fs::remove_dir_all(&root);
}

/// restrict 围栏契约钉（Windows junction 形态）：围栏把链接根解析成物理
/// 目标（BUG-20261204-038「校验过的就是打开的」），删除作用在物理目录，
/// 声明清单 = 物理文件（与实际删除集对称，rewind 恢复物理目标后悬空
/// junction 自动恢复工作）；junction 本体存活。注意断言方向：早期版本
/// 本钉误按「链接透明、只摘链接」断言，Windows 实跑当场红——restrict
/// 契约是解析不是透明，见 docs/BUG_FIX/BUG-20261225-013。
#[cfg(windows)]
#[tokio::test]
async fn delete_dir_root_junction_resolves_to_physical_target_under_restrict() {
    let root = temp_root("ddirjnct");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    let target = root.join("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("kept.txt"), "kept").unwrap();
    let link = root.join("jlink");
    let out = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .output()
        .expect("spawn mklink");
    assert!(
        out.status.success(),
        "mklink /J failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let fcs = tool.preview_all(r#"{"path":"jlink"}"#);
    assert_eq!(
        fcs.len(),
        1,
        "restrict fence resolves link root to physical target; declarations \
         must enumerate physical files, got {:?}",
        fcs
    );
    assert_eq!(
        fcs[0].path,
        nemesis_path::paths::canonicalize_for_compare(&target.join("kept.txt"))
            .to_string_lossy()
            .to_string(),
        "declaration path must be the physical target file (canonicalized \
         form — temp env 可能是 8.3 短名，围栏归一成长名)"
    );

    let args = format!(
        r#"{{"path":"{}"}}"#,
        root.join("jlink").display().to_string().replace('\\', "/")
    );
    tool.execute(
        &args,
        &RequestContext::new("web", "chat", "u", "agent:prevkind"),
    )
    .await
    .unwrap();
    assert!(!target.exists(), "physical target dir must be removed");
    assert!(
        fs::symlink_metadata(&link).is_ok(),
        "junction entry itself survives (dangling after target removal)"
    );
    let _ = fs::remove_dir_all(&root);
}

/// 无边界（baseline）形态契约钉（Windows junction）：无围栏解析，链接根
/// 直通枚举——fs.rs 根链接检查把声明集对齐到实际删除集：remove_dir_all
/// 对链接根只摘链接本体（std ≥1.59 加固），声明必须为空，目标目录原样
/// 存活（BUG-20261225-013）。junction 经 std is_symlink/meta_is_link 命中。
#[cfg(windows)]
#[tokio::test]
async fn delete_dir_root_junction_no_boundary_declares_nothing_removes_link_only() {
    let root = temp_root("ddirjnctnb");
    let tool = DeleteDirTool::default();
    let target = root.join("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("kept.txt"), "kept").unwrap();
    let link = root.join("jlink");
    let out = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .output()
        .expect("spawn mklink");
    assert!(
        out.status.success(),
        "mklink /J failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let args = format!(
        r#"{{"path":"{}"}}"#,
        link.display().to_string().replace('\\', "/")
    );
    let fcs = tool.preview_all(&args);
    assert!(
        fcs.is_empty(),
        "link root must declare nothing (removal set = link only), got {:?}",
        fcs
    );
    tool.execute(
        &args,
        &RequestContext::new("web", "chat", "u", "agent:prevkind"),
    )
    .await
    .unwrap();
    assert!(fs::symlink_metadata(&link).is_err(), "link itself removed");
    assert!(target.exists(), "junction target dir must survive");
    assert_eq!(
        fs::read_to_string(target.join("kept.txt")).unwrap(),
        "kept",
        "junction target content must survive"
    );
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&target);
}

/// 同上契约的 Unix 符号链接孪生钉：meta_is_link 的 cfg(unix) 分支
/// （FileType::is_symlink）在根位与 cfg(windows) reparse 分支同逻辑，
/// Linux CI 夜全量借此钉覆盖。
#[cfg(unix)]
#[tokio::test]
async fn delete_dir_root_symlink_no_boundary_declares_nothing_removes_link_only() {
    use std::os::unix::fs::symlink;
    let root = temp_root("ddirrootnb");
    let tool = DeleteDirTool::default();
    let target = root.join("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("kept.txt"), "kept").unwrap();
    let link = root.join("slink");
    symlink(&target, &link).unwrap();

    let args = format!(
        r#"{{"path":"{}"}}"#,
        link.display().to_string().replace('\\', "/")
    );
    let fcs = tool.preview_all(&args);
    assert!(
        fcs.is_empty(),
        "link root must declare nothing (removal set = link only), got {:?}",
        fcs
    );
    tool.execute(
        &args,
        &RequestContext::new("web", "chat", "u", "agent:prevkind"),
    )
    .await
    .unwrap();
    assert!(fs::symlink_metadata(&link).is_err(), "link itself removed");
    assert!(target.exists(), "symlink target dir must survive");
    assert_eq!(
        fs::read_to_string(target.join("kept.txt")).unwrap(),
        "kept",
        "symlink target content must survive"
    );
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&target);
}

/// 子树读取失败（chmod 000）→ fail-closed 拒绝整删且目录保留——旧代码
/// `continue` 静默跳过 = locked 子树整体未声明删除（BUG-20261225-013 案
/// 发现场）。root 容器跑测试时 chmod 拦不住 → 诚实跳过本钉而非假绿。
#[cfg(unix)]
#[tokio::test]
async fn execute_delete_dir_unreadable_subtree_refuses_and_keeps_dir() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_root("ddirunread");
    let tool = DeleteDirTool::with_boundary(Arc::new(boundary(&root)));
    let dir = root.join("tree");
    let locked = dir.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(dir.join("a.txt"), "x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&locked).is_ok() {
        // 特权环境（chmod 000 无效）：恢复权限后诚实跳过。
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&root);
        return;
    }
    let args = format!(
        r#"{{"path":"{}"}}"#,
        dir.display().to_string().replace('\\', "/")
    );
    let err = tool
        .execute(
            &args,
            &RequestContext::new("web", "chat", "u", "agent:prevkind"),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("could not be fully enumerated"),
        "refusal must be honest, err={err}"
    );
    assert!(dir.exists(), "unreadable-subtree dir must be kept");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let _ = fs::remove_dir_all(&root);
}
