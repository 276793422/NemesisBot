//! multiedit 批量编辑单元测试。
//!
//! 覆盖：args 解析（缺字段/空数组/坏 JSON）/ **原子性**（任一失败整批不
//! 落盘 + 逐条状态回灌）/ 同文件多条编辑按序累积 / **同物理文件变体拼写
//! 并桶**（BUG-20261202-031：`.\x`、`sub/../sub/x` 词法变体与 Windows
//! 大小写变体并入同一内存缓冲，防后写覆盖先编辑）/ 级联命中标注 /
//! replace_all 条目 / 缺文件中止 / 无差异诚实标注 / preview_all 多点预检
//! （去重保序、坏 args 空、Modify kind）/ 边界形态（with_boundary 拦工作
//! 区外路径整批中止）/ 基线注册接线。全用绝对路径（不碰进程 cwd——并行
//! 测试全局状态竞争家族）。

use super::{MultiEditTool, WorkspaceBoundary, register_default_tools};
use crate::context::RequestContext;
use crate::r#loop::{FileChangeKind, Tool};

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat1", "user1", "sess1")
}

fn multiedit_args(edits: serde_json::Value) -> String {
    serde_json::json!({ "edits": edits }).to_string()
}

/// 绝对路径字符串（Windows 下 to_string_lossy 带反斜杠，PathBuf::from 原样
/// 接受；工具不走 shell，无转义问题）。
fn p(dir: &std::path::Path, name: &str) -> String {
    dir.join(name).to_string_lossy().to_string()
}

#[tokio::test]
async fn parse_rejects_empty_and_missing_fields() {
    let tool = MultiEditTool::default();
    // 空 edits 数组
    let err = tool
        .execute(&multiedit_args(serde_json::json!([])), &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("non-empty"), "err: {err}");
    // 缺 edits 字段
    let err = tool
        .execute(&serde_json::json!({}).to_string(), &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("'edits'"), "err: {err}");
    // 条目缺 old_text
    let err = tool
        .execute(
            &multiedit_args(serde_json::json!([{"path": "a.txt", "new_text": "x"}])),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("old_text"), "err: {err}");
    // 坏 JSON（截断）
    let err = tool.execute("{\"edits\": [", &ctx()).await.unwrap_err();
    assert!(err.contains("Invalid JSON"), "err: {err}");
}

#[tokio::test]
async fn atomic_success_edits_three_files_with_diffs() {
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in [
        ("a.txt", "hello world\n"),
        ("b.txt", "foo bar\n"),
        ("c.txt", "line one\nline two\n"),
    ] {
        std::fs::write(dir.path().join(name), body).unwrap();
    }
    let tool = MultiEditTool::default();
    let out = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "a.txt"), "old_text": "world", "new_text": "rust"},
                {"path": p(dir.path(), "b.txt"), "old_text": "bar", "new_text": "baz"},
                {"path": p(dir.path(), "c.txt"), "old_text": "one", "new_text": "1"}
            ])),
            &ctx(),
        )
        .await
        .unwrap();

    assert!(
        out.contains("Multiedit complete: 3 edit(s) across 3 file(s)"),
        "out: {out}"
    );
    assert!(out.contains("1 edit(s)"), "out: {out}");
    assert!(out.contains("```diff"), "out: {out}");
    // 磁盘逐字验证
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "hello rust\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
        "foo baz\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("c.txt")).unwrap(),
        "line 1\nline two\n"
    );
}

#[tokio::test]
async fn atomic_rollback_leaves_disk_untouched() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ok.txt"), "alpha beta\n").unwrap();
    // old_text 在该文件出现两次（多命中歧义路径）
    std::fs::write(dir.path().join("bad.txt"), "gamma\ngamma\n").unwrap();
    let tool = MultiEditTool::default();
    let err = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "ok.txt"), "old_text": "alpha", "new_text": "ALPHA"},
                {"path": p(dir.path(), "bad.txt"), "old_text": "gamma", "new_text": "GAMMA"}
            ])),
            &ctx(),
        )
        .await
        .unwrap_err();

    // 首个失败详情 + 逐条状态
    assert!(err.contains("multiedit aborted at edit 2/2"), "err: {err}");
    assert!(err.contains("No files were modified"), "err: {err}");
    assert!(err.contains("1. "), "status list missing: {err}");
    assert!(err.contains("ok"), "status ok entry missing: {err}");
    assert!(err.contains("FAILED"), "status FAILED entry missing: {err}");
    assert!(err.contains("appears 2 times"), "err: {err}");
    // 磁盘零变化（原子性核心断言：先成功的编辑也不落盘）
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ok.txt")).unwrap(),
        "alpha beta\n",
        "successful earlier edit must NOT hit disk on batch abort"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("bad.txt")).unwrap(),
        "gamma\ngamma\n"
    );
}

#[tokio::test]
async fn same_file_edits_apply_cumulatively() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.txt"), "one two three\n").unwrap();
    let tool = MultiEditTool::default();
    let out = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "f.txt"), "old_text": "one", "new_text": "1"},
                {"path": p(dir.path(), "f.txt"), "old_text": "1 two", "new_text": "1+2"}
            ])),
            &ctx(),
        )
        .await
        .unwrap();

    // 第二条看到第一条的结果（"1 two" 只有在累积后才存在）
    assert!(out.contains("2 edit(s) across 1 file(s)"), "out: {out}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
        "1+2 three\n"
    );
}

#[tokio::test]
async fn cascade_level_reported_and_replace_all_works() {
    let dir = tempfile::tempdir().unwrap();
    // 行尾空白差异 → line-trimmed 级联命中（确定性模糊 fixture）。
    std::fs::write(dir.path().join("c.txt"), "alpha   \nbeta\n").unwrap();
    std::fs::write(dir.path().join("r.txt"), "dup X dup X\n").unwrap();
    let tool = MultiEditTool::default();
    let out = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "c.txt"), "old_text": "alpha\nbeta", "new_text": "ALPHA\nbeta"},
                {"path": p(dir.path(), "r.txt"), "old_text": "dup", "new_text": "DUP", "replace_all": true}
            ])),
            &ctx(),
        )
        .await
        .unwrap();

    assert!(
        out.contains("matched via"),
        "cascade level must be reported: {out}"
    );
    // replace_all：两处都换
    assert_eq!(
        std::fs::read_to_string(dir.path().join("r.txt")).unwrap(),
        "DUP X DUP X\n"
    );
}

#[tokio::test]
async fn missing_file_aborts_before_any_write() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("exists.txt"), "data\n").unwrap();
    let tool = MultiEditTool::default();
    let err = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "ghost.txt"), "old_text": "a", "new_text": "b"}
            ])),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("File not found"), "err: {err}");
    assert!(err.contains("No files were modified"), "err: {err}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("exists.txt")).unwrap(),
        "data\n"
    );
}

#[tokio::test]
async fn no_change_edits_reported_honestly() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("same.txt"), "abc\n").unwrap();
    let tool = MultiEditTool::default();
    let out = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "same.txt"), "old_text": "abc", "new_text": "abc"}
            ])),
            &ctx(),
        )
        .await
        .unwrap();
    // 替换为相同内容 = 应用成功但无差异 → 诚实标注 (no change)，磁盘不动
    assert!(out.contains("(no change)"), "out: {out}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("same.txt")).unwrap(),
        "abc\n"
    );
}

// ---------------------------------------------------------------------------
// preview_all（checkpoint 多点预检）
// ---------------------------------------------------------------------------

#[test]
fn preview_all_lists_unique_modify_changes_in_order() {
    let tool = MultiEditTool::default();
    let changes = tool.preview_all(&multiedit_args(serde_json::json!([
        {"path": "a.txt", "old_text": "1", "new_text": "2"},
        {"path": "b.txt", "old_text": "3", "new_text": "4"},
        {"path": "a.txt", "old_text": "5", "new_text": "6"}
    ])));
    assert_eq!(changes.len(), 2, "same-file edits dedupe to one snapshot");
    assert_eq!(changes[0].path, "a.txt");
    assert_eq!(changes[1].path, "b.txt");
    assert!(changes.iter().all(|c| c.kind == FileChangeKind::Modify));
}

#[test]
fn preview_all_empty_on_bad_args() {
    let tool = MultiEditTool::default();
    assert!(tool.preview_all("not json").is_empty());
    assert!(tool.preview_all("{\"edits\": []}").is_empty());
}

// ---------------------------------------------------------------------------
// 边界形态（with_boundary）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn boundary_rejects_outside_path_and_aborts_batch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("in.txt"), "inside\n").unwrap();
    std::fs::write(dir.path().join("out.txt"), "outside\n").unwrap();

    let tool = MultiEditTool::with_boundary(std::sync::Arc::new(WorkspaceBoundary {
        root: root.clone(),
        restrict: true,
        extra_roots: Vec::new(),
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    }));
    let err = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": "in.txt", "old_text": "inside", "new_text": "IN"},
                {"path": "../out.txt", "old_text": "outside", "new_text": "OUT"}
            ])),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("multiedit aborted"), "err: {err}");
    assert!(err.contains("No files were modified"), "err: {err}");
    // 盒内文件也没写（整批原子）
    assert_eq!(
        std::fs::read_to_string(root.join("in.txt")).unwrap(),
        "inside\n"
    );
}

// ---------------------------------------------------------------------------
// 注册面 + Tool trait 接线
// ---------------------------------------------------------------------------

#[test]
fn registered_by_default_and_preview_all_wired() {
    let tools = register_default_tools();
    assert!(
        tools.contains_key("multiedit"),
        "multiedit must be in baseline registry"
    );
    // dyn Tool 对象上 preview_all 覆盖生效（checkpoint 调用形态）。
    let tool = tools.get("multiedit").unwrap();
    let changes = tool.preview_all(&multiedit_args(serde_json::json!([
        {"path": "x.txt", "old_text": "a", "new_text": "b"}
    ])));
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "x.txt");
    assert_eq!(changes[0].kind, FileChangeKind::Modify);
    // 单点 preview 诚实 None（无从选代表文件）。
    assert!(
        tool.preview(&multiedit_args(serde_json::json!([
            {"path": "x.txt", "old_text": "a", "new_text": "b"}
        ])))
        .is_none()
    );
}

#[test]
fn tool_schema_shape() {
    let tool = MultiEditTool::default();
    let params = tool.parameters();
    assert_eq!(params["properties"]["edits"]["type"], "array");
    assert_eq!(
        params["properties"]["edits"]["items"]["required"],
        serde_json::json!(["path", "old_text", "new_text"])
    );
    assert_eq!(params["required"], serde_json::json!(["edits"]));
}

// ===========================================================================
// BUG-20261202-031：同物理文件多形态路径必须并桶进同一内存缓冲。
// 修复前分组按 PathBuf 词法相等（`f.path == vpath`，Path eq 折叠中段
// CurDir 但不折叠 ParentDir、大小写敏感）——`sub/../x` 词法变体 /
// Windows 大小写变体各自成桶 → 各自从盘上原文起步 → 写盘阶段后写覆盖
// 先编辑 = 静默丢编辑，两条目均假报 ok。修复 = MemFile 加
// canonicalize_for_compare 分组键，变体拼写并入既有缓冲（不重读）。
// 注意：`.\x` 中段 CurDir 变体被 Path eq 天然折叠，无需并桶即安全
// （放这里会测不到修复，已实证）——变体必须选 ParentDir / 大小写形态。
// ===========================================================================

#[tokio::test]
async fn variant_spellings_same_file_merge_into_one_buffer() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("f.txt"), "alpha beta\n").unwrap();
    let tool = MultiEditTool::default();
    // 第二条目用 ParentDir 词法变体 `src\..\f.txt` 指向同一物理文件
    // （Path eq 不折叠 ParentDir 组件，exact 快路径必 miss；
    // canonicalize_for_compare 键相等 → 必须并桶）。
    let variant = format!(
        "{}{}src{}..{}f.txt",
        dir.path().to_string_lossy(),
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR
    );
    let out = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "f.txt"), "old_text": "alpha", "new_text": "ALPHA"},
                {"path": variant, "old_text": "beta", "new_text": "BETA"}
            ])),
            &ctx(),
        )
        .await
        .unwrap();

    // 无修复时第二条从盘上原文重读（看不到 ALPHA），写盘覆盖 → ALPHA 丢失。
    assert_eq!(
        std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
        "ALPHA BETA\n"
    );
    assert!(out.contains("across 1 file(s)"), "out: {out}");
}

#[tokio::test]
async fn parent_dir_variant_same_file_merges_cumulatively() {
    // `src/../src/f.txt` 变体 + 累积语义：第二条必须看到第一条的内存结果
    // （"1 two" 只有在并桶累积后才存在）。中间段 `src` 必须真实存在——
    // 不存在的中间段会让 canonicalize_for_compare 的「最长存在祖先」臂把
    // `..` 弹到真实目录段上，归一键漂移（那是函数已知边界，不是本 BUG 面）。
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src").join("f.txt"), "one two three\n").unwrap();
    let variant = format!(
        "{}{}src{}..{}src{}f.txt",
        dir.path().to_string_lossy(),
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR
    );
    let tool = MultiEditTool::default();
    let out = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(&dir.path().join("src"), "f.txt"), "old_text": "one", "new_text": "1"},
                {"path": variant, "old_text": "1 two", "new_text": "1+2"}
            ])),
            &ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src").join("f.txt")).unwrap(),
        "1+2 three\n"
    );
    assert!(out.contains("2 edit(s) across 1 file(s)"), "out: {out}");
}

#[cfg(windows)]
#[tokio::test]
async fn case_variant_same_file_merges_on_windows() {
    // Windows（NTFS 大小写不敏感）：`F2.TXT` 与 `f2.txt` 同物理文件 →
    // canonicalize_for_compare 键相等 → 并桶。跨平台跑时才是两个文件。
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f2.txt"), "alpha beta\n").unwrap();
    let upper = format!(
        "{}{}F2.TXT",
        dir.path().to_string_lossy(),
        std::path::MAIN_SEPARATOR
    );
    let tool = MultiEditTool::default();
    let out = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "f2.txt"), "old_text": "alpha", "new_text": "ALPHA"},
                {"path": upper, "old_text": "beta", "new_text": "BETA"}
            ])),
            &ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("f2.txt")).unwrap(),
        "ALPHA BETA\n"
    );
    assert!(out.contains("across 1 file(s)"), "out: {out}");
}

#[cfg(not(windows))]
#[tokio::test]
async fn case_variant_on_case_sensitive_fs_is_two_files_or_honest_abort() {
    // Linux（大小写敏感）：`F2.TXT` 是另一个文件——要么两个独立文件各自
    // 编辑成功（先建两个），要么不存在时诚实 File not found 中止（原子性）。
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f2.txt"), "alpha beta\n").unwrap();
    let upper = format!(
        "{}{}F2.TXT",
        dir.path().to_string_lossy(),
        std::path::MAIN_SEPARATOR
    );
    let tool = MultiEditTool::default();
    let err = tool
        .execute(
            &multiedit_args(serde_json::json!([
                {"path": p(dir.path(), "f2.txt"), "old_text": "alpha", "new_text": "ALPHA"},
                {"path": upper, "old_text": "beta", "new_text": "BETA"}
            ])),
            &ctx(),
        )
        .await
        .unwrap_err();
    // 大小写敏感 FS 上 F2.TXT 不存在 → 第二条目诚实失败；第一条目被原子性
    // 回滚（内存态整批不落盘）。
    assert!(err.contains("File not found"), "err: {err}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("f2.txt")).unwrap(),
        "alpha beta\n",
        "abort must leave the file untouched"
    );
}
