//! archive 项目档案目录测试（看板项目档案 goal；2026-09-17 补齐）。
//!
//! 覆盖：`sanitize_project_name` 纯函数矩阵（非法字符/连续塌缩/多字节截断/
//! 空名兜底）、`default_directory` 序号分配与 canonical 去重、
//! `resolve_project_directory` 校验矩阵（相对路径/8.3 短名/workspace 双向
//! 重叠/项目目录重叠/自动分配+mkdir）、`ensure_scaffold` 首建四件套 + 幂等、
//! `write_manifest`/`read_manifest` 往返与降级读、`append_timeline` 结构化行。
//!
//! 注：本文件在上游提交 `4edbaf61` 中声明（archive.rs 末尾 `mod tests;`）
//! 但从未被创建——`cargo test -p nemesis-board` / `--workspace` 全新构建
//! 即 。2026-09-17 由修复 goal 补齐（先占位后实装）。

use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// 唯一临时目录（crate 无 tempfile 依赖，与 archive_writer/tests.rs 同款）。
fn temp_root(name: &str) -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-arch-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

// 短名链直传说明：CI Windows runner 的 %TEMP% 落在 `C:\Users\RUNNER~1\...`
// （用户名本身是 8.3 短名形态）。实测曾让 resolve 系列先撞
// 「8.3 词法拦截」而非被测分支——archive.rs 修复后 8.3 检查先展开盘上
// 存在的祖先链（RUNNER~1 → 真名）再匹配，因此这里**故意用 temp_root
// 原始形态直传**：本机（无短名）与 CI（短名链）都必须按被测分支分流。

// ---------------------------------------------------------------------------
// sanitize_project_name（纯函数矩阵）
// ---------------------------------------------------------------------------

#[test]
fn sanitize_folds_whitespace_and_illegal_chars() {
    // 空白 → `_`；Windows 非法字符 `< >: " / \ | ? *` → `_`；控制字符 → `_`。
    assert_eq!(sanitize_project_name("hello world"), "hello_world");
    assert_eq!(
        sanitize_project_name("a<b>c:d\"e/f\\g|h|i?j*k"),
        "a_b_c_d_e_f_g_h_i_j_k"
    );
    assert_eq!(sanitize_project_name("a\u{0007}b"), "a_b");
}

#[test]
fn sanitize_collapses_underscores_and_trims_edges() {
    // 连续 `_` 塌缩；首尾 `._ ` 修剪（Windows 尾点/尾空格陷阱）。
    assert_eq!(sanitize_project_name("a____b"), "a_b");
    assert_eq!(sanitize_project_name("..__proj__.."), "proj");
    assert_eq!(sanitize_project_name("  spaced  "), "spaced");
}

#[test]
fn sanitize_truncates_multibyte_at_40_chars() {
    // 截断不变量：输出**字节数 ≤ 40** 且不撕裂多字节字符（实现 = 40 字节
    // 上限向下取整到 char 边界；doc 注释写"40 字符"对纯 ASCII 与实现一致，
    // 多字节下实际更短——安全方向，此处按实现语义钉死字节不变量）。
    let long_cn = "项".repeat(50); // 150 字节
    let out = sanitize_project_name(&long_cn);
    assert!(out.len() <= 40, "字节上限: {}", out.len());
    assert!(out.is_char_boundary(out.len()), "不得撕裂多字节字符");
    assert!(out.chars().all(|c| c == '项'), "截断不丢前缀: {out}");
    // 混合字节长度同样不越界 + 前缀保真。
    let mixed = format!("{}{}", "a".repeat(39), "项目名称很长很长");
    let out = sanitize_project_name(&mixed);
    assert!(out.len() <= 40, "字节上限: {}", out.len());
    assert!(out.starts_with(&"a".repeat(39)));
}

#[test]
fn sanitize_empty_yields_project_default() {
    assert_eq!(sanitize_project_name(""), "project");
    assert_eq!(sanitize_project_name("   "), "project");
    // 全部由可修剪字符构成 → 修剪后为空 → 兜底。
    assert_eq!(sanitize_project_name("._ ._"), "project");
}

// ---------------------------------------------------------------------------
// default_directory（序号分配）
// ---------------------------------------------------------------------------

#[test]
fn default_directory_allocates_unique_with_sequence() {
    let ws = temp_root("alloc");
    std::fs::create_dir_all(ws.join(BOARD_PROJECTS_DIR)).unwrap();

    // 首次：`board-projects/<名>`。
    let first = default_directory(&ws, "alpha", &[]).unwrap();
    assert_eq!(first, ws.join(BOARD_PROJECTS_DIR).join("alpha"));

    // 落盘模拟已占用 → 序号 `-2`、`-3`。
    std::fs::create_dir_all(&first).unwrap();
    let second = default_directory(&ws, "alpha", &[]).unwrap();
    assert_eq!(
        second,
        ws.join(BOARD_PROJECTS_DIR).join("alpha-2"),
        "重名追加序号"
    );

    // existing 集合（不落盘）同样撞序号：传 second 的 canonical → `-3`。
    let existing = vec![nemesis_path::canonicalize_for_compare(&second)];
    let third = default_directory(&ws, "alpha", &existing).unwrap();
    assert_eq!(third, ws.join(BOARD_PROJECTS_DIR).join("alpha-3"));

    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn default_directory_respects_existing_canonical_set() {
    // 词法不同、canonical 相同的目录（`.\alpha` vs `alpha`）也要撞出序号
    // ——去重比对在 canonical 域进行。
    let ws = temp_root("alloc_canon");
    let base = ws.join(BOARD_PROJECTS_DIR).join("beta");
    std::fs::create_dir_all(&base).unwrap();
    let dotted = ws.join(".").join(BOARD_PROJECTS_DIR).join("beta");
    let existing = vec![nemesis_path::canonicalize_for_compare(&dotted)];
    let out = default_directory(&ws, "beta", &existing).unwrap();
    assert_ne!(out, base, "canonical 相同的 existing 必须撞出序号");
    assert_eq!(out, ws.join(BOARD_PROJECTS_DIR).join("beta-2"));
    let _ = std::fs::remove_dir_all(&ws);
}

// ---------------------------------------------------------------------------
// resolve_project_directory（校验矩阵）
// ---------------------------------------------------------------------------

#[test]
fn resolve_rejects_relative_path() {
    let ws = temp_root("res_rel");
    let err = resolve_project_directory(Some("relative/dir"), &ws, "p", &[]).unwrap_err();
    assert!(err.contains("绝对路径"), "{err}");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn resolve_rejects_short_name_components() {
    // 8.3 短名（`AAAAAA~1`）词法拦截——canonicalize 之前就拒绝。
    let ws = temp_root("res_83");
    let evil = std::env::temp_dir().join("SOMEDI~1").join("proj");
    let err = resolve_project_directory(Some(&evil.to_string_lossy()), &ws, "p", &[]).unwrap_err();
    assert!(err.contains("8.3 短名"), "{err}");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn resolve_rejects_workspace_overlap_both_directions() {
    let ws = temp_root("res_ws");
    // 项目目录在主 workspace 之内 → 拒绝。
    let inside = ws.join("sub").join("proj");
    let err =
        resolve_project_directory(Some(&inside.to_string_lossy()), &ws, "p", &[]).unwrap_err();
    assert!(err.contains("主 workspace 重叠"), "{err}");
    // 主 workspace 在项目目录之内（反向 contains）→ 同样拒绝。
    let err = resolve_project_directory(Some(&ws.to_string_lossy()), &ws, "p", &[]).unwrap_err();
    assert!(err.contains("主 workspace 重叠"), "{err}");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn resolve_rejects_existing_project_overlap() {
    let ws = temp_root("res_peer");
    let other = temp_root("res_peer_other");
    std::fs::create_dir_all(&other).unwrap();
    let existing = vec![nemesis_path::canonicalize_for_compare(&other)];
    // 子目录重叠（项目目录在既有项目目录之下）→ 拒绝。
    let child = other.join("child");
    let err =
        resolve_project_directory(Some(&child.to_string_lossy()), &ws, "p", &existing).unwrap_err();
    assert!(err.contains("其他项目目录重叠"), "{err}");
    // 父目录重叠（既有项目目录在项目目录之下）→ 同样拒绝。
    let err =
        resolve_project_directory(Some(&other.to_string_lossy()), &ws, "p", &existing).unwrap_err();
    assert!(err.contains("其他项目目录重叠"), "{err}");
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
#[cfg(windows)]
fn resolve_rejects_overlap_with_raw_form_existing() {
    // BUG-20261218-015：existing 是落库原始字符串形态（大小写/8.3 短名
    // 变体），不得因形态分叉漏判重叠——比较前两侧都须 canonicalize_for_compare。
    // 大小写变体在每台 Windows 上都确定性触发（Path 比较字节敏感，而
    // canonicalize 折到盘上真名），不依赖本机 %TEMP% 短名注册状态。
    let ws = temp_root("res_peer_raw");
    let other = temp_root("res_peer_raw_other");
    std::fs::create_dir_all(&other).unwrap();
    let raw_variant: std::path::PathBuf = other.to_string_lossy().to_uppercase().as_str().into();
    let existing = vec![raw_variant];
    let err =
        resolve_project_directory(Some(&other.to_string_lossy()), &ws, "p", &existing).unwrap_err();
    assert!(err.contains("其他项目目录重叠"), "{err}");
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn resolve_auto_allocates_and_creates_dir() {
    let ws = temp_root("res_auto");
    // requested = None → 自动分配 + mkdir + 返回 canonical 显示路径。
    let out = resolve_project_directory(None, &ws, "gamma", &[]).unwrap();
    assert!(out.is_dir(), "自动分配目录必须已创建");
    assert!(
        out.starts_with(nemesis_path::canonicalize_for_compare(
            &ws.join(BOARD_PROJECTS_DIR)
        )),
        "落在 board-projects/ 下: {}",
        out.display()
    );
    // 已存在目录是合法形态（用户选已有目录作初始基线）→ 直接使用。
    let again = resolve_project_directory(None, &ws, "gamma", &[]).unwrap();
    assert_ne!(out, again, "第二次自动分配撞已存在目录 → 序号");
    // 已存在同名【文件】拒绝（路径须在 workspace 外——否则先命中重叠拒绝）。
    // 短名链直传（见文件头说明）：CI 的 %TEMP% 带 RUNNER~1 短名组件，
    // 8.3 检查须展开后放行，才能到达被测的「已是文件」分支。
    let outside = temp_root("res_auto_file");
    std::fs::create_dir_all(&outside).unwrap();
    let file = outside.join("afile");
    std::fs::write(&file, b"x").unwrap();
    let err = resolve_project_directory(Some(&file.to_string_lossy()), &ws, "p", &[]).unwrap_err();
    assert!(err.contains("已是文件") || err.contains("是文件"), "{err}");
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&outside);
}

// ---------------------------------------------------------------------------
// ensure_scaffold + manifest + timeline
// ---------------------------------------------------------------------------

#[test]
fn ensure_scaffold_first_run_creates_all_and_idempotent() {
    let root = temp_root("scaffold");

    // 首次：四件套 + 子目录 + fresh=true。
    assert!(ensure_scaffold(&root, 7, "proj", "active").unwrap());
    assert!(root.join("project.json").exists());
    assert!(root.join("timeline.jsonl").exists());
    assert!(root.join(".gitignore").exists());
    for sub in ["docs/review", "artifacts", "records", "code"] {
        assert!(root.join(sub).is_dir(), "{sub} 必须存在");
    }
    // code/ 树形改造（计划 2026-12-03 #1）：code/ 种子 README 在场且口径 =
    // 「worker 交付区（执行根）+ 仓库根相对锚点形态」；根 README 提及 code/。
    let code_readme = root.join("code").join("README.md");
    assert!(code_readme.is_file(), "code/README.md 种子必须存在");
    let code_readme_text = std::fs::read_to_string(&code_readme).unwrap();
    assert!(code_readme_text.contains("worker 交付区"));
    assert!(code_readme_text.contains("file:code/"));
    assert!(code_readme_text.contains("code/docs/"));
    let root_readme_text = std::fs::read_to_string(root.join("README.md")).unwrap();
    assert!(
        root_readme_text.contains("code/"),
        "根 README 必须描述 code/ 目录"
    );
    // manifest 内容落盘正确。
    let m = read_manifest(&root).expect("manifest 可读");
    assert_eq!(m.project_id, 7);
    assert_eq!(m.name, "proj");
    assert_eq!(m.status, "active");
    assert_eq!(m.integrity, "ok");
    assert!(m.missing_blocks.is_empty());

    // 幂等：用户改动不被覆盖（语义），fresh=false。
    std::fs::write(root.join("timeline.jsonl"), b"user data").unwrap();
    std::fs::write(root.join(".gitignore"), b"user rules").unwrap();
    std::fs::write(root.join("code").join("README.md"), b"worker note").unwrap();
    assert!(!ensure_scaffold(&root, 9, "renamed", "done").unwrap());
    assert_eq!(
        std::fs::read(root.join("timeline.jsonl")).unwrap(),
        b"user data"
    );
    assert_eq!(
        std::fs::read(root.join(".gitignore")).unwrap(),
        b"user rules"
    );
    assert_eq!(
        std::fs::read(root.join("code").join("README.md")).unwrap(),
        b"worker note",
        "code/README.md 用户改动不得被种子覆盖"
    );
    // project.json 未重建（保留首次内容）。
    assert_eq!(read_manifest(&root).unwrap().project_id, 7);

    // .gitignore 内容断言：投影件精确排除（修复5：不再整目录吞 docs/——
    // 其余 docs/ 交付文档属工作集）+ 垃圾段（修复4）+ 自排除（自排除 =
    // publish 内容等值臂的前提——pre-merge 落定不得把它带进跟踪树）。
    assert!(GITIGNORE_CONTENT.contains("/project.json"));
    assert!(GITIGNORE_CONTENT.contains("/timeline.jsonl"));
    assert!(
        !GITIGNORE_CONTENT.contains("\n/docs/\n"),
        "修复5：不得保留 /docs/ 整目录排除行"
    );
    assert!(GITIGNORE_CONTENT.contains("/docs/plan.md"));
    assert!(GITIGNORE_CONTENT.contains("/docs/review/"));
    assert!(GITIGNORE_CONTENT.contains("/docs/summary.md"));
    assert!(GITIGNORE_CONTENT.contains("/records/"));
    assert!(GITIGNORE_CONTENT.contains("__pycache__/"));
    assert!(GITIGNORE_CONTENT.contains("*.pyc"));
    assert!(GITIGNORE_CONTENT.contains(".pytest_cache/"));
    assert!(GITIGNORE_CONTENT.contains("node_modules/"));
    // v3（2026-12-17）：派发镜像区排除——镜像副本是系统管理件非交付物。
    assert!(GITIGNORE_CONTENT.contains(".board/"));
    assert!(GITIGNORE_CONTENT.contains(".gitignore"));
    // V1 基准必须还是旧形态（迁移比对基准不得漂移）。
    assert!(GITIGNORE_CONTENT_V1.contains("\n/docs/\n"));
    assert!(!GITIGNORE_CONTENT_V1.contains("__pycache__"));
    // V2 基准 = v2 形态（垃圾段在场、无 .board/ 行——迁移比对基准不得漂移）。
    assert!(GITIGNORE_CONTENT_V2.contains("__pycache__"));
    assert!(GITIGNORE_CONTENT_V2.contains("/docs/plan.md"));
    assert!(!GITIGNORE_CONTENT_V2.contains(".board/"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ensure_scaffold_upgrades_stale_machine_gitignore_in_place() {
    // 修复4/5 精确迁移臂：与旧版逐字节相等 = 机器产物（无用户意志）→
    // 原地升级新内容（.gitignore 自身不入库，历史不改写）。
    let root = temp_root("gitignore-migrate");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".gitignore"), GITIGNORE_CONTENT_V1).unwrap();
    assert!(ensure_scaffold(&root, 1, "p", "active").unwrap());
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        GITIGNORE_CONTENT,
        "旧机器内容必须原地升级为新内容"
    );
    // 升级后再跑一次幂等（不再触发迁移臂写入）。
    assert!(!ensure_scaffold(&root, 2, "p2", "active").unwrap());
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        GITIGNORE_CONTENT
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ensure_scaffold_upgrades_v2_machine_gitignore_to_v3() {
    // v3（2026-12-17 .board/ 镜像区排除）：v2 机器形态存量原地升级，
    // 迁移纪律与 V1 臂同款（逐字节相等才动，用户定制不动）。
    let root = temp_root("gitignore-migrate-v2");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".gitignore"), GITIGNORE_CONTENT_V2).unwrap();
    assert!(ensure_scaffold(&root, 1, "p", "active").unwrap());
    let upgraded = std::fs::read_to_string(root.join(".gitignore")).unwrap();
    assert_eq!(upgraded, GITIGNORE_CONTENT, "v2 机器内容必须原地升级为 v3");
    assert!(upgraded.contains(".board/"), "升级后必须带 .board/ 排除行");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ensure_scaffold_never_touches_user_gitignore() {
    // 用户改过（不等于任何机器版本）→ 原样保留 + 一次性日志提示。
    let root = temp_root("gitignore-user");
    std::fs::create_dir_all(&root).unwrap();
    let user_rules = "# my own rules\nbuild/\n";
    std::fs::write(root.join(".gitignore"), user_rules).unwrap();
    ensure_scaffold(&root, 1, "p", "active").unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        user_rules,
        "用户内容必须原样保留"
    );
    // 当前机器版本（含升级后 = 新版）也绝不被「提示臂」重写。
    std::fs::write(root.join(".gitignore"), GITIGNORE_CONTENT).unwrap();
    ensure_scaffold(&root, 1, "p", "active").unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        GITIGNORE_CONTENT
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn manifest_roundtrip_and_degraded_read() {
    let root = temp_root("manifest");
    std::fs::create_dir_all(&root).unwrap();

    // 缺失 → None（投影可重建，不炸）。
    assert!(read_manifest(&root).is_none());

    // 往返：字段保真。
    let m = ProjectManifest {
        project_id: 42,
        name: "roundtrip".into(),
        status: "active".into(),
        integrity: "ok".into(),
        missing_blocks: vec!["artifacts/x.bin".into()],
        created_at: "2026-09-17T12:00:00+08:00".into(),
    };
    write_manifest(&root, &m).unwrap();
    let back = read_manifest(&root).unwrap();
    assert_eq!(back.project_id, 42);
    assert_eq!(back.name, "roundtrip");
    assert_eq!(back.missing_blocks, vec!["artifacts/x.bin".to_string()]);

    // 损坏 JSON → None（诚实降级）。
    std::fs::write(root.join("project.json"), b"{broken json").unwrap();
    assert!(read_manifest(&root).is_none());

    // 二次序列化 fixpoint（写出的文件再读再写字节稳定）。
    write_manifest(&root, &m).unwrap();
    let first = std::fs::read_to_string(root.join("project.json")).unwrap();
    write_manifest(&root, &read_manifest(&root).unwrap()).unwrap();
    assert_eq!(
        first,
        std::fs::read_to_string(root.join("project.json")).unwrap()
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn append_timeline_writes_structured_lines() {
    let root = temp_root("timeline");
    std::fs::create_dir_all(&root).unwrap();

    append_timeline(&root, "dispatch", Some("12"), "worker-1", "派发子任务").unwrap();
    append_timeline(&root, "deliver", None, "worker-2", "交付完成").unwrap();

    let raw = std::fs::read_to_string(root.join("timeline.jsonl")).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 2, "两次追加 = 两行 jsonl");
    let first: serde_json::Value = serde_json::from_str(lines[0]).expect("每行是合法 JSON");
    assert_eq!(first["kind"], "dispatch");
    assert_eq!(first["issue"], "12");
    assert_eq!(first["actor"], "worker-1");
    assert_eq!(first["summary"], "派发子任务");
    assert!(first["ts"].as_str().is_some(), "ts 必填");
    // issue=None 序列化为 null（字段在场，值可空）。
    let second: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    assert!(second["issue"].is_null());

    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// ensure_git_baseline（BUG 2026-12-01 #4：登记即锚）
// ---------------------------------------------------------------------------

#[test]
fn git_baseline_inits_repo_and_commits_head() {
    let root = temp_root("git-baseline-happy");
    ensure_scaffold(&root, 1, "计算器", "active").unwrap();

    let created = ensure_git_baseline(&root, &[]).unwrap();
    assert!(created, "无 .git = 新建仓库与基线");

    // HEAD 在场（本地派发 pin_local_baseline 的锚点条件——空仓无 HEAD
    // 会诚实缺席，基线提交补的就是这一环）。
    let repo = git2::Repository::open(&root).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    let tree = head.tree().unwrap();
    // 基线不含投影件（.gitignore 尊重）与 .gitignore 自身（自排除）。
    assert!(
        tree.get_path(std::path::Path::new("project.json")).is_err(),
        "投影件 project.json 不入基线（.gitignore 尊重）"
    );
    assert!(
        tree.get_path(std::path::Path::new(".gitignore")).is_err(),
        ".gitignore 自排除，不入基线"
    );
    // 脚手架种子入基线（code/ 树形改造 #7）：README 与 code/README.md 是
    // 初始工作集的一部分——基线树缺种子会让 worker 首轮 diff 带上种子增行。
    assert!(
        tree.get_path(std::path::Path::new("README.md")).is_ok(),
        "README.md 种子入基线"
    );
    assert!(
        tree.get_path(std::path::Path::new("code/README.md"))
            .is_ok(),
        "code/README.md 种子入基线"
    );
    assert_eq!(
        head.message().unwrap(),
        "基线：项目登记时初始状态（系统初始化）"
    );

    // 幂等：已有仓库 no-op。
    assert!(
        !ensure_git_baseline(&root, &[]).unwrap(),
        "已有 .git = 尊重现状"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn git_baseline_includes_existing_user_files() {
    // 用户选已有目录 = 现有文件进基线（goal：初始基线保留）——worker
    // 变更 diff 有真锚。
    let root = temp_root("git-baseline-existing");
    std::fs::create_dir_all(root.join("app")).unwrap();
    std::fs::write(root.join("app/main.rs"), "fn main() {}\n").unwrap();
    ensure_scaffold(&root, 2, "已有目录项目", "active").unwrap();

    assert!(ensure_git_baseline(&root, &[]).unwrap());
    let repo = git2::Repository::open(&root).unwrap();
    let tree = repo
        .head()
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .tree()
        .unwrap();
    let blob_oid = tree
        .get_path(std::path::Path::new("app/main.rs"))
        .unwrap()
        .id();
    assert_eq!(
        std::str::from_utf8(repo.find_blob(blob_oid).unwrap().content()).unwrap(),
        "fn main() {}\n",
        "用户现有文件进基线（初始状态锚）"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn git_baseline_exempts_board_projects_subtree() {
    // 豁免臂（board-uat3 计算器R2 事故）：路径任一组件为 board-projects
    // = 系统自有子树（checkpoint 忽略表成员），嵌套仓库无害 → 正常 init。
    // 默认分配目录 `<workspace>/board-projects/<名>` 由此获得基线——基线
    // 缺席 = pin_local_baseline None = 交付证据闸必熔断。
    let outer = temp_root("git-baseline-exempt");
    let auto = outer.join("board-projects").join("p1");
    std::fs::create_dir_all(&auto).unwrap();
    assert!(
        ensure_git_baseline(&auto, std::slice::from_ref(&outer)).unwrap(),
        "默认分配形态（forbidden 根/board-projects/p）= 豁免 init"
    );
    assert!(auto.join(".git").exists(), "豁免 = 仓库在场");

    // 真实嵌套形态：home/workspace/board-projects/p1，forbidden=[home]
    // （workspace ⊂ home，workspace 根不是末段）——组件扫描照常豁免。
    let deep = outer.join("workspace").join("board-projects").join("p2");
    std::fs::create_dir_all(&deep).unwrap();
    assert!(
        ensure_git_baseline(&deep, std::slice::from_ref(&outer)).unwrap(),
        "深层嵌套形态 = 组件级豁免照常命中"
    );

    let _ = std::fs::remove_dir_all(&outer);
}

#[test]
fn git_baseline_skips_inside_forbidden_root() {
    // 嵌套守卫收窄后（board-projects 子树已豁免）：用户手选的 forbidden
    // 根内部**非自有子树**目录 = 跳过 + 不建 .git（非自有子树的嵌套仓库
    // 污染 checkpoint 影子库语义，宁可捕获缺席不错误嵌套）。
    let outer = temp_root("git-baseline-nested");
    let inner = outer.join("plain").join("p1");
    std::fs::create_dir_all(&inner).unwrap();

    let created = ensure_git_baseline(&inner, std::slice::from_ref(&outer)).unwrap();
    assert!(!created, "forbidden 根内部非自有子树 = 跳过");
    assert!(!inner.join(".git").exists(), "跳过 = 不产生嵌套仓库");

    // 外部目录不受影响（守卫只挡内部）。
    let external = temp_root("git-baseline-external");
    assert!(ensure_git_baseline(&external, std::slice::from_ref(&outer)).unwrap());

    let _ = std::fs::remove_dir_all(&outer);
    let _ = std::fs::remove_dir_all(&external);
}

#[test]
fn git_baseline_skips_when_dir_contains_forbidden_root() {
    // 逆向包含（BUG-20261203-014）：项目目录是 forbidden 根的**祖先**
    // ——守卫必须双向，否则 git init 落在祖先目录上、add_all 把整个
    // 子树（含 forbidden 根）全量暂存进基线。
    let outer = temp_root("git-baseline-ancestor");
    let root = outer.join("user-home");
    let inner_forbidden = root.join(".nemesisbot");
    std::fs::create_dir_all(&inner_forbidden).unwrap();
    std::fs::write(inner_forbidden.join("config.json"), "{}").unwrap();

    let created = ensure_git_baseline(&root, &[inner_forbidden]).unwrap();
    assert!(!created, "forbidden 根在项目目录内部 = 跳过");
    assert!(!root.join(".git").exists(), "祖先目录不得被 git init");

    let _ = std::fs::remove_dir_all(&outer);
}

#[test]
fn git_baseline_respects_user_repo() {
    // 用户自带仓库 = 尊重现状 no-op（不 reinit 不动 HEAD）。
    let root = temp_root("git-baseline-user-repo");
    let repo = git2::Repository::init(&root).unwrap();
    std::fs::write(root.join("x.txt"), "user\n").unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("u", "u@u").unwrap();
    let head = repo
        .commit(Some("HEAD"), &sig, &sig, "user init", &tree, &[])
        .unwrap();

    assert!(!ensure_git_baseline(&root, &[]).unwrap(), "已有仓库 no-op");
    let repo = git2::Repository::open(&root).unwrap();
    assert_eq!(
        repo.head().unwrap().peel_to_commit().unwrap().id(),
        head,
        "用户 HEAD 不被触碰"
    );

    let _ = std::fs::remove_dir_all(&root);
}

// BUG-20261222-019：写侧不逐条补尾（BUG-20261222-012 同判据——多写者
// 热路径补尾竞态）。崩溃残留尾行使其后第一条 append 粘行：该物理行
// parse 失败由读端 decode_jsonl_lines 隔离丢弃（只损失粘住的一条），
// 其后事件全部完好。
#[test]
fn append_timeline_after_torn_tail_glue_loss_is_bounded() {
    let root = temp_root("timeline-torn");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("timeline.jsonl");
    // 手工布景：好一行 + 无换行撕裂尾。
    let bytes: Vec<u8> = b"{\"kind\":\"old\",\"summary\":\"ok\"}\n{\"kind\":\"\xE5".to_vec();
    std::fs::write(&path, &bytes).unwrap();

    append_timeline(&root, "dispatch", Some("12"), "worker-1", "派发子任务").unwrap();
    append_timeline(&root, "review", Some("12"), "reviewer", "验收通过").unwrap();

    let raw = std::fs::read(&path).unwrap();
    let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
    let parsed: Vec<serde_json::Value> = lines
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    assert_eq!(
        parsed.len(),
        2,
        "粘行只损失粘住的一条（dispatch 牺牲），old 与其后事件完好"
    );
    assert_eq!(parsed[0]["kind"], "old");
    assert_eq!(parsed[1]["kind"], "review");
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// ensure_git_baseline 半成品回滚（BUG-20261229-019）
// ---------------------------------------------------------------------------

/// BUG-20261229-019：init 成功后 add_all 撞 Windows 保留名设备文件 →
/// 首次 Err 且本调用刚创建的半成品 .git 必须回滚（否则下次调用被
/// 「.git 已存在」早退挡住——基线永远缺席、交付证据闸必熔断且无自愈）；
/// 移除毒文件后重新登记可完整重建基线。
#[cfg(windows)]
#[test]
fn baseline_init_failure_rolls_back_fresh_git_and_recovers() {
    let root = temp_root("baseline-rollback");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("ok.txt"), "v1").unwrap();
    // canonicalize 返回 `\\?\` verbatim 形态，经 NT 命名空间旁路 DOS 设备名
    // 解析真造一个保留名文件（同 checkpoint 事故复现手法）。
    let nul_verbatim = std::fs::canonicalize(&root).unwrap().join("nul");
    std::fs::write(&nul_verbatim, b"reserved").unwrap();

    let err = ensure_git_baseline(&root, &[]).expect_err("保留名在场必须失败");
    assert!(err.contains("基线暂存失败"), "原始错误必须保留: {err}");
    assert!(err.contains("已回滚"), "回滚注记必须在场: {err}");
    assert!(
        !root.join(".git").exists(),
        "半成品 .git 必须已删除（否则下次调用早退永久跳过基线）"
    );
    // 毒文件本体不被触碰（bot 不动用户文件）。
    assert_eq!(std::fs::read(&nul_verbatim).unwrap(), b"reserved");

    // 移除毒文件（verbatim 删除防保留名残留）→ 重新登记完整重建基线。
    std::fs::remove_file(&nul_verbatim).unwrap();
    let created = ensure_git_baseline(&root, &[]).expect("移除毒文件后必须成功");
    assert!(created, "重建路径必须新建基线");
    let repo = git2::Repository::open(&root).unwrap();
    assert!(repo.head().is_ok(), "基线 commit 必须在场");
    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261229-019 unix 臂：不可读文件（chmod 000）令 add_all 失败 →
/// 半成品 .git 回滚 + 移除毒文件后重建。root 环境权限毒不生效 = 诚实 SKIP。
#[cfg(unix)]
#[test]
fn baseline_init_failure_rolls_back_fresh_git_and_recovers_unix() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_root("baseline-rollback-unix");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("ok.txt"), "v1").unwrap();
    let poison = root.join("locked.bin");
    std::fs::write(&poison, b"data").unwrap();
    std::fs::set_permissions(&poison, PermissionsExt::from_mode(0o000)).unwrap();
    if std::fs::read(&poison).is_ok() {
        // root 运行（权限模型不拦截）——环境不满足，诚实跳过。
        std::fs::set_permissions(&poison, PermissionsExt::from_mode(0o644)).unwrap();
        eprintln!("SKIP: root 环境权限毒文件不可用");
        return;
    }

    let err = ensure_git_baseline(&root, &[]).expect_err("不可读文件必须令暂存失败");
    assert!(err.contains("已回滚"), "回滚注记必须在场: {err}");
    assert!(!root.join(".git").exists(), "半成品 .git 必须已删除");

    std::fs::set_permissions(&poison, PermissionsExt::from_mode(0o644)).unwrap();
    let created = ensure_git_baseline(&root, &[]).expect("移除毒文件后必须成功");
    assert!(created, "重建路径必须新建基线");
    let repo = git2::Repository::open(&root).unwrap();
    assert!(repo.head().is_ok(), "基线 commit 必须在场");
    let _ = std::fs::remove_dir_all(&root);
}
