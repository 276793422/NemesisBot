//! 本地派发回归锁。
//!
//! - `local_session_key`：斜杠形态锚定 usage 记账（B2——
//!   `aggregate_session_usage_by_task` 的 `LIKE '%/{task_id}'` 后缀锚）。
//! - `pin_local_baseline`：真 git 夹具返 Some（HEAD commit）；非 git 目录 /
//!   文件形态.git（worktree 链接）/ 空仓（无 HEAD commit）三臂 None。
//! - `capture_and_record_local_delivery`：真 TaskDb + 真 git 夹具（基线后
//!   改文件）→ true + `delivery_by_key("{task_id}:branch")` 命中 +
//!   payload `repo_base_sha` == 钉住基线（agent 合法 commit 移动 HEAD 后
//!   HEAD 当基线会失真的同族根修）+ patch 非空 + tree 在场；非 git
//!   目录 → false（capture 缺席诚实上报）。

use super::*;
use std::path::Path;

/// 临时 git 仓库 + 首个 commit（unborn HEAD → 有 HEAD），返回 HEAD sha。
fn git_repo_with_seed_commit(dir: &Path) -> String {
    git2::Repository::init(dir).unwrap();
    std::fs::write(dir.join("seed.txt"), "seed\n").unwrap();
    let repo = git2::Repository::open(dir).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("seed.txt")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("t", "t@t").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "seed", &tree, &[])
        .unwrap()
        .to_string()
}

#[test]
fn pin_baseline_happy_returns_head_commit() {
    let dir = tempfile::tempdir().unwrap();
    let sha = git_repo_with_seed_commit(dir.path());
    let b = pin_local_baseline(dir.path(), "loc-pin-1").expect("git 仓库应钉到 HEAD 基线");
    assert_eq!(b.baseline_commit, sha);
    assert_eq!(b.repo_dir, dir.path().to_path_buf());
}

#[test]
fn pin_baseline_non_git_dir_is_none() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        pin_local_baseline(dir.path(), "loc-pin-2").is_none(),
        "非 git 目录 → None（交付捕获缺席可观测）"
    );
}

#[test]
fn pin_baseline_file_form_dot_git_is_none() {
    let dir = tempfile::tempdir().unwrap();
    // 文件形态.git（worktree 链接指针，不是目录）——镜像 ensure_exec_repo
    // 对文件形态.git 的裁决：不打开（open 沿 gitdir 指针会落到别处）。
    std::fs::write(dir.path().join(".git"), "gitdir: elsewhere.git\n").unwrap();
    assert!(pin_local_baseline(dir.path(), "loc-pin-3").is_none());
}

#[test]
fn pin_baseline_unborn_head_is_none() {
    let dir = tempfile::tempdir().unwrap();
    git2::Repository::init(dir.path()).unwrap();
    assert!(
        pin_local_baseline(dir.path(), "loc-pin-4").is_none(),
        "空仓（无 HEAD commit）→ None"
    );
}

#[test]
fn capture_records_branch_delivery_with_pinned_baseline() {
    let proj = tempfile::tempdir().unwrap();
    let baseline = git_repo_with_seed_commit(proj.path());

    // agent 干活：改旧文件 + 增新文件（未 commit——工作区改动也在捕获面）。
    std::fs::write(proj.path().join("seed.txt"), "fixed\n").unwrap();
    std::fs::write(proj.path().join("extra.txt"), "new file\n").unwrap();

    let ws = tempfile::tempdir().unwrap();
    let db = nemesis_taskstore::TaskDb::open(&nemesis_path::resolve_tasks_db_path_in_workspace(
        ws.path(),
    ))
    .expect("临时 workspace TaskDb 打开");

    let ok = capture_and_record_local_delivery(
        Some(&db),
        proj.path(),
        ws.path(),
        "loc-cap-1",
        "node-self",
        &baseline,
        #[cfg(feature = "security")]
        None,
    );
    assert!(ok, "捕获 + 落账应成功");

    let record = db
        .delivery_by_key("loc-cap-1:branch")
        .expect("账本查询")
        .expect("deliveries 表应有 {task_id}:branch 键（publish 查账键）");
    assert_eq!(record.kind, "branch");
    assert_eq!(record.run_id.as_deref(), Some("loc-cap-1"));

    let payload = &record.payload;
    assert_eq!(
        payload.get("repo_base_sha").and_then(|v| v.as_str()),
        Some(baseline.as_str()),
        "版本链基线 = 发车前钉住的 HEAD（不是捕获时刻 HEAD）"
    );
    assert!(
        payload
            .get("patch")
            .and_then(|v| v.as_str())
            .is_some_and(|p| !p.trim().is_empty()),
        "patch 非空（改动被 diff 进交付）"
    );
    assert!(
        payload
            .get("tree")
            .and_then(|v| v.as_str())
            .is_some_and(|t| !t.is_empty()),
        "交付 tree 在场（already_merged 判定的比对面）"
    );
    assert_eq!(
        payload.get("branch").and_then(|v| v.as_str()),
        Some("run-loc-cap-1")
    );
}

#[test]
fn capture_on_non_git_dir_is_false() {
    let proj = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let db = nemesis_taskstore::TaskDb::open(&nemesis_path::resolve_tasks_db_path_in_workspace(
        ws.path(),
    ))
    .unwrap();
    let ok = capture_and_record_local_delivery(
        Some(&db),
        proj.path(),
        ws.path(),
        "loc-cap-2",
        "node-self",
        &"0".repeat(40),
        #[cfg(feature = "security")]
        None,
    );
    assert!(
        !ok,
        "非 git 目录 capture 缺席 → false（publish 诚实报无可发布物）"
    );
    assert!(db.delivery_by_key("loc-cap-2:branch").unwrap().is_none());
}

/// 会话键形态回归锁（usage 记账锚）：`board_dispatch/{task_id}` 必须
/// 是**斜杠形态**——`aggregate_session_usage_by_task` 以 `LIKE '%/{task_id}'
/// ESCAPE '\'` 后缀匹配聚合 token 回传预算维；冒号形态（旧总线形态
/// `board_dispatch:{task_id}`）不命中锚 = 本地档 token 预算维静默失踪
///（集群先例 `cluster_rpc:{worker}/{task_id}` 同为斜杠形态）。
#[test]
fn local_session_key_is_slash_anchored() {
    let key = local_session_key("t-123");
    assert_eq!(key, "board_dispatch/t-123");
    assert!(
        key.ends_with("/t-123"),
        "必须以斜杠+任务号结尾（usage 记账后缀锚）"
    );
    assert!(
        !key.contains(":t-123"),
        "禁止冒号形态回归（旧总线形态，不命中记账锚）"
    );
}

/// board 命名空间 loop id 形态回归锁（BUG 2026-12-01）：`board-{pid}` 与
/// registry `p-{8hex}` 无结构撞车——绑定不再要求 L6++ registry 注册。
#[test]
fn board_loop_id_namespaced_form() {
    let id = board_loop_id(7);
    assert_eq!(id, "board-7");
    assert!(
        !id.starts_with("p-"),
        "board 命名空间 id 不得与 registry `p-` 前缀混淆"
    );
}

/// 工作目录契约块回归锁（BUG 2026-12-01 #2；code/ 目录树形改造 #6/#7
/// 双臂断言）：执行根点名 + code/docs 布局约定 + 锚点形态 + 黑名单家族
/// 点名 + 包装子目录禁令 + 重建语义——worker 唯一的目录指引来源（事故
/// 形态 = 纯任务文本零契约，worker 自由裁量整树 robocopy 导入）。
/// 统一规则：worker 一切产物（代码+文档）进 code/，锚点统一 file:code/...。
#[test]
fn workdir_contract_names_root_and_blacklist() {
    // —— code/ 在场臂（exec_root ≠ repo_dir）：worker 世界 = code/。 ——
    let code_root = Path::new("C:/X/proj/code");
    let block = workdir_contract_block(Path::new("C:/X/proj"), code_root);
    assert!(
        block.contains("C:/X/proj/code"),
        "契约必须点名执行根: {block}"
    );
    assert!(block.contains("执行根"), "契约必须声明执行根语义");
    assert!(
        block.contains("勿再自建 code/"),
        "在场臂必须禁止 code/ 套娃: {block}"
    );
    assert!(
        block.contains("code/docs/"),
        "在场臂必须写明文档落 code/docs/（仓库形态）: {block}"
    );
    assert!(
        block.contains("file:code/"),
        "锚点必须统一 file:code/... 形态: {block}"
    );
    assert!(
        block.contains("系统档案区"),
        "在场臂必须点名项目根系统档案区（执行根外）: {block}"
    );
    assert!(
        !block.contains("file:docs/"),
        "锚点形态必须单一（file:code/...），不得出现 file:docs/ 分叉: {block}"
    );
    // —— code/ 缺席回落臂（exec_root == repo_dir，旧平铺项目）： ——
    let flat = workdir_contract_block(Path::new("C:/X/old"), Path::new("C:/X/old"));
    assert!(flat.contains("C:/X/old"), "回落臂必须点名执行根: {flat}");
    assert!(
        flat.contains("进 code/") && flat.contains("code/docs/"),
        "回落臂必须写明新交付树形布局（代码进 code/、文档进 code/docs/）: {flat}"
    );
    assert!(
        flat.contains("存量平铺不动"),
        "回落臂必须声明存量不动（非破坏）: {flat}"
    );
    assert!(
        flat.contains("file:code/"),
        "回落臂锚点形态必须与在场臂一致（file:code/...）: {flat}"
    );

    // —— 双臂共有断言（黑名单/禁令/重建语义/拼接收尾）。 ——
    for (tag, b) in [("在场臂", &block), ("回落臂", &flat)] {
        // 包装子目录禁令（product/ 事故形态）。
        assert!(b.contains("product/"), "{tag}必须点名包装子目录禁令");
        // 宿主运行状态黑名单家族（点名到事故实物）。
        for banned in [
            "identity.json",
            "IDENTITY.md",
            "SOUL.md",
            "MEMORY.md",
            "config/",
            "board/",
            "agents/",
            "personas/",
            "backups/",
            "cron/",
            "forge/",
            "goals/",
        ] {
            assert!(b.contains(banned), "{tag}必须点名黑名单家族 {banned}");
        }
        // 宿主禁区 + 重建语义（历史产物缺失就地重建，不回宿主目录找回）。
        assert!(b.contains("禁止"), "{tag}契约必须是禁令形态");
        assert!(b.contains("宿主"), "{tag}契约必须点名宿主运行目录禁区");
        assert!(
            b.contains("就地重建"),
            "{tag}契约必须给出历史产物缺失的重建语义"
        );
        // 尾部双换行 = 任务文本可直接拼接（prompt = 契约块 + 任务文本）。
        assert!(b.ends_with("\n\n"), "{tag}契约块必须以空行收尾便于拼接");
    }
}

/// 执行根三态裁决回归锁（BUG 2026-12-01 根修；code/ 目录树形改造 #7
/// 扩双根断言）：
/// ① 有归属 + 目录 → 绑定四元组（首元素 = 数字 pid 直通；loop id /
///    log_key 均由 pid 单点派生——归因缺失根修：消费方不再 parse loop
///    id）；**双根拆分**：code/ 缺席 → 执行根回落项目目录（旧平铺项目
///    无损），code/ 在场 → 执行根 = `<项目>/code/`（loop 边界/path base/
///    写围栏跟随），repo 根恒为项目目录（基线/捕获/锚点不变）；
/// ② 有归属 + 目录缺失/空白 → Err（执行根错位保护，不再回落主 workspace）；
/// ③ 无归属 → Ok(None)（主持人 loop 回落语义保留）。
#[test]
fn board_execution_root_tri_state() {
    // ① 绑定臂：自足 tempdir 夹具（真机残留免疫——曾用固定路径
    // C:\AI\tmp\calc_proj 断言「目录不存在」，被同机真机看板轮留下的真
    // 项目树（code/ 在场）打穿假设，全量套件假红；夹具生命周期必须归
    // 测试自管，不依赖机器盘面状态）。canonical 表示返回（Windows
    // verbatim 剥离）对真实存在的路径照常成立。
    let td_flat = tempfile::tempdir().expect("tempdir");
    let bound = board_execution_root(Some((
        7,
        "计算器".to_string(),
        Some(td_flat.path().to_string_lossy().into_owned()),
    )))
    .expect("有目录必须绑定");
    let (pid, name, repo_dir, exec_root) = bound.expect("Some = 绑定四元组");
    assert_eq!(pid, 7, "首元素必须数字 pid 直通（真相源，非 loop id）");
    assert_eq!(name, "计算器");
    assert!(
        repo_dir.is_absolute(),
        "repo 根必须 canonical 绝对路径: {repo_dir:?}"
    );
    // code/ 缺席回落臂：目录在场但无 code/ 子目录 → 执行根 = repo 根
    // （旧平铺项目无损，回落键 = 磁盘 code/ 目录存在性）。
    assert_eq!(
        exec_root, repo_dir,
        "code/ 缺席时执行根必须回落项目目录: {exec_root:?}"
    );
    // ①-a' 目录整体缺席臂（canonicalize「最近存在祖先 + 尾巴」分支，
    // BUG-20261202-019 的 abs_root 形态保留在自足夹具里）：项目目录本身
    // 不存在 → 绑定照常成立，回落臂同判。
    let ghost = td_flat.path().join("ghost_proj");
    let (_, _, repo_dir_ghost, exec_root_ghost) = board_execution_root(Some((
        8,
        "幽灵项目".to_string(),
        Some(ghost.to_string_lossy().into_owned()),
    )))
    .expect("有目录必须绑定")
    .expect("Some = 绑定四元组");
    assert!(
        repo_dir_ghost.is_absolute(),
        "目录缺席臂 repo 根仍须绝对: {repo_dir_ghost:?}"
    );
    assert_eq!(
        exec_root_ghost, repo_dir_ghost,
        "目录整体缺席同走 code/ 缺席回落臂: {exec_root_ghost:?}"
    );
    // 派生链钉死：loop id 与项目会话键都从数字 pid 单点产出（BUG
    // 2026-12-01 归因缺失的回归锁——曾因返回 "board-{pid}" 致 parse 必败、
    // 执行轮报文落 _no_session）。
    assert_eq!(board_loop_id(pid), "board-7");
    assert_eq!(
        crate::board::review::board_project_log_key(Some(pid)).as_deref(),
        Some("board:project:7")
    );

    // ①b code/ 在场臂（真实 tempdir）：执行根 = `<项目>/code/`，repo 根
    // 恒为项目目录。worker 的 loop 边界/写围栏随执行根，基线/捕获 diff
    // 看仓库根（git 管线是仓库根相对视图）。
    let td = tempfile::tempdir().expect("tempdir");
    let code = td.path().join("code");
    std::fs::create_dir_all(&code).expect("建 code/");
    let bound_code = board_execution_root(Some((
        9,
        "树形项目".to_string(),
        Some(td.path().to_string_lossy().into_owned()),
    )))
    .expect("有目录必须绑定")
    .expect("Some = 绑定四元组");
    let (_, _, repo_dir_code, exec_root_code) = bound_code;
    assert_eq!(
        exec_root_code,
        nemesis_path::paths::canonicalize_for_compare(&code),
        "code/ 在场时执行根必须 = <项目>/code/"
    );
    assert_eq!(
        repo_dir_code,
        nemesis_path::paths::canonicalize_for_compare(td.path()),
        "repo 根必须恒为项目目录（基线/捕获/锚点不变）"
    );

    // ② 目录缺失（None / 空串 / 纯空白）→ Err，绝不回落。
    for bad in [None, Some(String::new()), Some("   ".to_string())] {
        let r = board_execution_root(Some((7, "无目录项目".to_string(), bad)));
        let e = r.expect_err("目录缺失必须拒绝发车（执行根错位保护）");
        assert!(
            e.contains("未登记执行目录"),
            "拒绝文案必须点名目录缺失: {e}"
        );
        assert!(
            e.contains("执行根错位保护"),
            "拒绝文案必须说明保护语义: {e}"
        );
    }

    // ③ 无归属 → Ok(None)。
    assert!(
        board_execution_root(None).unwrap().is_none(),
        "无项目归属必须回落主持人 loop（Ok(None)）"
    );
}

/// board store 缺席裁决回归锁（BUG-20261202-001 契约消费侧）：降级运行
/// （board.db 打开失败 → ctx.board_store=None）时 resolve 链必须拒绝发车，
/// 绝不折叠成「无项目归属 → Ok(None) 回落主持人 loop」（归因失真 + 项目
/// 任务错落主 workspace 执行根）。Some 臂 = 真 BoardStore（tempdir）透传。
#[test]
fn board_store_absent_refuses_dispatch_not_moderator_fallback() {
    let err = match board_store_or_err(None) {
        Err(e) => e,
        Ok(_) => panic!("store 缺席必须拒绝发车，不得折叠 Ok(None) 回落主持人 loop"),
    };
    assert!(
        err.contains("board store 缺席"),
        "缺席归因必须可见（不得伪装成无项目归属）: {err}"
    );
    assert!(err.contains("降级运行"), "降级成因必须可见: {err}");
    assert!(err.contains("拒绝发车"), "拒绝语义必须显式: {err}");

    // 健康 store 透传：不得误拒（board.db 正常时裁决链照常可用）。
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(
        nemesis_board::BoardStore::open(&dir.path().join("board.db"), "NB")
            .expect("tempdir BoardStore 应可打开"),
    );
    assert!(
        board_store_or_err(Some(&store)).is_ok(),
        "健康 store 必须透传，不得误拒"
    );
}

// Fix 1 回归锁（占位回复误判）与 Lagged 记账锁已随总线捕获路径退役
//（B2：本地档改任务级独立 loop 直驱，不再上总线捕获回复）——接收链
// 语义由 `run_detached` 的 Done 提取替代，无需捕获面。
