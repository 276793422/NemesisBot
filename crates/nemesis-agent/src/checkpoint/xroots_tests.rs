//! 扩展根（extra_dirs）多根快照行为化测试（统一围栏批次 3，2026-12-24）。
//!
//! PLAN 三节清单的逐项钉死（完成后归档 REPORT，按名回查）：
//! 1. exec 型副作用 rewind 回退（批次 1 放开的执行面在回退安全网全覆盖）
//! 2. Added 臂：rewind 后扩展根内新出现文件被擦除
//! 3. writer 声明路径（hybrid 全文臂）与 tree 臂同根并存不冲突
//! 4. 旧索引（无 `extra_trees` 键）serde default 兼容：加载 + restore 行为不变
//! 5. 扩展根移除后 rewind：主根照常恢复、extra 进 failures 诚实
//! 6. 单根影子库失败 → 该根 degraded / failures，其余根照常
//! 7. 未声明嵌套 git 仓整体不进快照（目录形态条目回调 skip）：7a 扩展根
//!    内有 commit / 7b 扩展根内 unborn / 7c 主根内（同族坑回归锁）
//! 8. 落盘纪律：仅扩展根 tree 变化（主 tree 恒等）也触发落盘
//! 9. 扩展根恢复与主影子库可用性解耦（主库坏不连坐健康的扩展根）
//! 10. 跨模式回落（主仓 .git 消失）：扩展根无从恢复 → 逐根诚实 failures
//! 11. 冲突预检（scoped）：他会在扩展根的 in-window 未声明副作用进波及面
//!     （BUG-20261120-044 补闸的扩展根投影；路径带根前缀绝对形态）
//! 12. 冲突预检（scoped）：trailing turn 的声明路径不重复进 unchecked、
//!     begin 后未声明新文件可见（Added 臂进 unchecked_new_paths）
//! 13. 根注册与路径映射纯函数面：`set_extra_roots` 去重保序 /
//!     `xroot_shadow_path` 同根同库异根异库 / `xroot_relative` 拒绝面与
//!     canonicalize 兜底
//! 14. 注册闸（`set_extra_roots` 三条丢弃规则）：Bot 域内部根 / 自指根
//!     全剔除、主根内丢弃、嵌套去重保序
//! 15. 祖先形态扩展根：主根归主 tree 独占（常态嵌套仓 opaque + 已下钻
//!     形态显式 skip），rewind 两棵树互不连坐
//! 16. 扩展根套精简忽略表：通用构建产物（node_modules/）不进树、语境
//!     条目（images/）进树（2026-12-25 提交前复审拍板；词表单一真相源
//!     nemesis-path UNIVERSAL_IGNORED_DIRS）
//! 17. Windows 保留设备名文件（字面 `nul`，`\\?\` verbatim 旁路落盘）
//!     不打挂整根快照（2026-12-29 BUG 回归锁；跳过族语义 = 未纳管文件）
//!
//! 夹具模式借 d2_tests（真 git 仓 → 影子库后端）；xroots 的全部 git 操作
//! 复用主 op_lock，测试走 begin/restore 公共入口，不手工持锁。唯一例外
//! 是 15 的对照组：直开扩展根影子库做只读探测（单线程测试、index 不落
//! 盘；open 后按生产纪律 set_workdir 钉回清 bare 标志）。

use super::*;
use crate::r#loop::{FileChange, FileChangeKind};

/// 主根（真 git 仓 → 影子库形态）+ 单个扩展根目录。
fn xroot_fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    let extra = dir.path().join("extra");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&extra).unwrap();
    git2::Repository::init(&root).unwrap();
    (dir, root, extra)
}

fn store_for(root: &Path, ckpt: Option<&Path>, extras: &[&Path]) -> CheckpointStore {
    let store = CheckpointStore::new(ckpt.map(|p| p.to_path_buf()), root.to_path_buf());
    store.set_extra_roots(extras.iter().map(|p| p.to_path_buf()).collect());
    store
}

/// 在 repo 内 add_all + write_tree + commit 到 HEAD（造嵌套仓真实 HEAD）。
fn commit_all(repo: &git2::Repository, message: &str) {
    let mut index = repo.index().unwrap();
    index
        .add_all(["**"], git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree_oid = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_oid).unwrap();
    let sig = git2::Signature::now("checkpoint-test", "checkpoint@test.invalid").unwrap();
    let parents = repo
        .head()
        .ok()
        .and_then(|h| h.peel_to_commit().ok())
        .into_iter()
        .collect::<Vec<_>>();
    let parent_refs = parents.iter().collect::<Vec<_>>();
    repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parent_refs)
        .unwrap();
}

/// 1. exec 型副作用（不经 snapshot() 声明的纯 fs 写）在主根与扩展根同时
///    发生 → rewind 后两根都回退到 begin 前状态。
#[tokio::test]
async fn xroot_exec_side_effect_restored_on_rewind() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);
    assert_eq!(store.backend(), CheckpointBackend::Git);

    let main_f = root.join("code.txt");
    let extra_f = extra.join("build.log");
    std::fs::write(&main_f, "v1").unwrap();
    std::fs::write(&extra_f, "v1").unwrap();
    store.begin(1, "turn 1");

    // exec 型副作用：纯 fs 写，无 preview 声明（批次 1 放开的执行面）。
    std::fs::write(&main_f, "v2").unwrap();
    std::fs::write(&extra_f, "v2").unwrap();
    store.begin(2, "turn 2");

    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert!(
        report.written.iter().any(|p| p == "build.log"),
        "written={:?}",
        report.written
    );
    assert_eq!(std::fs::read_to_string(&main_f).unwrap(), "v1");
    assert_eq!(std::fs::read_to_string(&extra_f).unwrap(), "v1");
}

/// 2. Added 臂：begin 基线之后在扩展根新出现的文件（无基线）被物理擦除。
#[tokio::test]
async fn xroot_added_file_deleted_on_rewind() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(extra.join("keep.txt"), "v1").unwrap();
    store.begin(1, "turn 1");

    // exec 副作用：基线外新文件。
    std::fs::write(extra.join("stray.log"), "side effect").unwrap();
    store.begin(2, "turn 2");

    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert!(
        report.deleted.iter().any(|p| p == "stray.log"),
        "deleted={:?}",
        report.deleted
    );
    assert!(!extra.join("stray.log").exists(), "Added 文件应被擦除");
    assert_eq!(
        std::fs::read_to_string(extra.join("keep.txt")).unwrap(),
        "v1"
    );
}

/// 3. writer 声明路径（绝对形态 → hybrid 全文臂）与 exec 副作用（tree 臂）
///    在同一扩展根并存：双臂各写各的，恢复结果一致不冲突。
#[tokio::test]
async fn xroot_hybrid_declared_and_tree_coexist() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(extra.join("declared.txt"), "v1").unwrap();
    std::fs::write(extra.join("exec.txt"), "v1").unwrap();
    store.begin(1, "turn 1");

    // writer 声明（工作区外绝对路径 → hybrid 全文臂）+ exec 副作用（tree 臂）。
    store
        .snapshot(&FileChange {
            path: extra.join("declared.txt").to_string_lossy().to_string(),
            kind: FileChangeKind::Modify,
        })
        .await;
    std::fs::write(extra.join("declared.txt"), "v2").unwrap();
    std::fs::write(extra.join("exec.txt"), "v2").unwrap();
    store.begin(2, "turn 2");

    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert_eq!(
        std::fs::read_to_string(extra.join("declared.txt")).unwrap(),
        "v1",
        "hybrid 臂恢复"
    );
    assert_eq!(
        std::fs::read_to_string(extra.join("exec.txt")).unwrap(),
        "v1",
        "tree 臂恢复"
    );
}

/// 4. 旧索引兼容：盘上 turn-N.json 没有 `extra_trees` 键（旧版落盘形态）
///    → serde default 空载加载；restore 主根照常、无扩展根 failures、
///    扩展根文件不被触碰（旧行为逐字节不变）。
#[tokio::test]
async fn legacy_index_without_extra_trees_loads_and_restores() {
    let (_dir, root, extra) = xroot_fixture();
    let ckpt = _dir.path().join("ckpt");
    std::fs::create_dir_all(&ckpt).unwrap();
    let store = store_for(&root, Some(&ckpt), &[&extra]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(extra.join("build.log"), "v1").unwrap();
    store.begin(1, "turn 1");
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    std::fs::write(extra.join("build.log"), "v2").unwrap();
    store.begin(2, "turn 2");
    drop(store);

    // 模拟旧版索引：抹掉 extra_trees 键。
    for entry in std::fs::read_dir(&ckpt).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let raw = std::fs::read_to_string(&p).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let obj = v.as_object_mut().unwrap();
        let removed = obj.remove("extra_trees");
        assert!(
            removed.is_some(),
            "新代码落盘应带 extra_trees: {}",
            p.display()
        );
        std::fs::write(&p, serde_json::to_string(&v).unwrap()).unwrap();
    }

    // 旧索引 + 新代码：加载零迁移可用。
    let store2 = store_for(&root, Some(&ckpt), &[&extra]);
    let report = store2.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v1"
    );
    // 旧条目无扩展根快照 → 扩展根不被触碰（extra 保持 v2 = 旧行为）。
    assert_eq!(
        std::fs::read_to_string(extra.join("build.log")).unwrap(),
        "v2"
    );
}

/// 5. 扩展根整体移除（用户删除目录）后 rewind：主根照常恢复、extra 部分
///    进 failures 诚实（不静默跳过、不阻断主根）。
#[tokio::test]
async fn xroot_removed_root_reports_honest_failure() {
    let (_dir, root, extra) = xroot_fixture();
    let extra_str = extra.to_string_lossy().to_string();
    let store = store_for(&root, None, &[&extra]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(extra.join("build.log"), "v1").unwrap();
    store.begin(1, "turn 1");
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    store.begin(2, "turn 2");

    std::fs::remove_dir_all(&extra).unwrap();

    // 预检侧对同一状态保持安静（根已不在 = 预检信息缺失不误报；失败由
    // restore 侧诚实报，见下）。
    let scan = store.conflict_scan_scoped(1, None);
    assert!(
        scan.unchecked_paths.is_empty() && scan.unchecked_new_paths.is_empty(),
        "根已消失不得产生扩展根预检条目: {:?} / {:?}",
        scan.unchecked_paths,
        scan.unchecked_new_paths
    );

    let report = store.restore_code(1).await;
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v1",
        "主根照常恢复"
    );
    let hit = report
        .failures
        .iter()
        .find(|(p, w)| p == &extra_str && w.contains("扩展根目录已不存在"));
    assert!(hit.is_some(), "failures={:?}", report.failures);
}

/// 6. 单根影子库失败（人为破坏成非 repo 文件）→ 该根 degraded（begin 捕获
///    缺席）+ restore 诚实 failures；其余根捕获与恢复照常。
#[tokio::test]
async fn xroot_broken_shadow_degrades_single_root() {
    let (_dir, root, extra_a) = xroot_fixture();
    let extra_b = _dir.path().join("extra-b");
    std::fs::create_dir_all(&extra_b).unwrap();
    let a_str = extra_a.to_string_lossy().to_string();
    let b_str = extra_b.to_string_lossy().to_string();
    let store = store_for(&root, None, &[&extra_a, &extra_b]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(extra_a.join("a.log"), "v1").unwrap();
    std::fs::write(extra_b.join("b.log"), "v1").unwrap();
    store.begin(1, "turn 1");

    // 人为破坏 extra_a 影子库：目录替换为同名普通文件 → open/自愈重试恒败。
    let shadow_a = store.xroot_shadow_path(&extra_a);
    assert!(shadow_a.is_dir(), "begin 后影子库应已成形");
    std::fs::remove_dir_all(&shadow_a).unwrap();
    std::fs::write(&shadow_a, b"not a repo").unwrap();

    // begin2：extra_a 捕获 degraded 缺席，extra_b 照常。
    store.begin(2, "turn 2");
    {
        let guard = store.inner.lock();
        let t2 = guard
            .cur
            .get(&None)
            .filter(|c| c.turn == 2)
            .expect("turn2 条目应在进行中桶");
        assert!(
            t2.extra_trees
                .iter()
                .all(|t| !CheckpointStore::extra_root_matches(&t.root, &a_str)),
            "extra_a 应缺席: {:?}",
            t2.extra_trees
        );
        assert!(
            t2.extra_trees
                .iter()
                .any(|t| CheckpointStore::extra_root_matches(&t.root, &b_str)),
            "extra_b 应照常捕获: {:?}",
            t2.extra_trees
        );
    }

    std::fs::write(root.join("code.txt"), "v2").unwrap();
    store.begin(3, "turn 3");

    let report = store.restore_code(1).await;
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v1",
        "主根照常恢复"
    );
    assert_eq!(
        std::fs::read_to_string(extra_b.join("b.log")).unwrap(),
        "v1",
        "其余根照常恢复"
    );
    let hit = report.failures.iter().find(|(p, w)| {
        CheckpointStore::extra_root_matches(p, &a_str) && w.contains("扩展根影子库不可用")
    });
    assert!(hit.is_some(), "failures={:?}", report.failures);
}

/// 7a. 嵌套 `.git` 边界（嵌套仓有 commit）：libgit2 add_all 对「含 `.git`
///     的子目录」产**目录形态条目**（尾斜杠 `nested/`）交回调裁决——
///     `is_directory_form` skip = 嵌套仓整体不进快照树（内容 opaque）；
///     放行会被 index 路径校验拒绝（`invalid path: 'nested/'`，探针实测
///     证据）→ add_all 整体失败。回退对嵌套仓不复活、不触碰。extra root
///     自身顶层 `.git` 是 workdir 元数据，恒不在扫描面。普通文件照常
///     tracked。影子树形态直核钉死（实测机制）。
#[tokio::test]
async fn xroot_nested_dotgit_boundary_is_opaque() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);
    let nested = extra.join("nested");
    let nested_repo = git2::Repository::init(&nested).unwrap();
    std::fs::write(nested.join("inner.txt"), "opaque content").unwrap();
    commit_all(&nested_repo, "init");
    std::fs::write(nested.join(".git").join("marker"), "inner repo internals").unwrap();
    std::fs::write(extra.join("sibling.txt"), "v1").unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    store.begin(1, "turn 1");

    // 影子树形态直核：树应只含普通文件——嵌套仓目录形态条目被 skip
    // （无 nested 条目、无嵌套路径），顶层 `.git` 不在扫描面，捕获成功。
    {
        let (tree_hex, snap_root) = {
            let guard = store.inner.lock();
            let cp = guard.cur.get(&None).expect("turn1 条目应在进行中桶");
            let snap = cp.extra_trees.first().expect("扩展根快照应在场");
            (snap.tree.clone(), snap.root.clone())
        };
        let shadow = store.xroot_shadow_path(Path::new(&snap_root));
        let repo = git2::Repository::open(&shadow).unwrap();
        let tree = repo
            .find_tree(git2::Oid::from_str(&tree_hex).unwrap())
            .unwrap();
        let names: Vec<String> = tree.iter().map(|e| e.name().unwrap().to_string()).collect();
        assert_eq!(
            names,
            vec!["sibling.txt".to_string()],
            "树应只含普通文件：嵌套仓 opaque、顶层 .git 不在扫描面"
        );
    }

    // exec 副作用：tracked 面修改 + opaque 面内容同时消失。
    std::fs::write(extra.join("sibling.txt"), "v2").unwrap();
    std::fs::remove_file(nested.join("inner.txt")).unwrap();
    std::fs::remove_file(nested.join(".git").join("marker")).unwrap();
    store.begin(2, "turn 2");

    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert_eq!(
        std::fs::read_to_string(extra.join("sibling.txt")).unwrap(),
        "v1",
        "普通文件照常恢复"
    );
    assert!(
        !nested.join("inner.txt").exists(),
        "嵌套仓内容 opaque：回退不复活"
    );
    assert!(
        !nested.join(".git").join("marker").exists(),
        "嵌套 .git 内部不进快照：回退不复活"
    );
}

/// 7b. 嵌套仓 HEAD 未出生（init 后零 commit）：目录形态 skip 与 commit
///     与否无关——捕获照常成功（此前 write_tree 拒绝全零 gitlink 的假设
///     不成立；真实根因 = 目录形态条目放行撞 index 路径校验，见 7a）。
///     钉住：捕获成功、主根不受影响、rewind 对嵌套仓零触碰。
#[tokio::test]
async fn xroot_unborn_nested_repo_degrades_honestly() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);
    let nested = extra.join("nested");
    git2::Repository::init(&nested).unwrap();
    std::fs::write(nested.join("unborn.txt"), "x").unwrap();
    std::fs::write(extra.join("sibling.txt"), "v1").unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    store.begin(1, "turn 1");

    {
        let guard = store.inner.lock();
        let cp = guard.cur.get(&None).expect("turn1 条目应在进行中桶");
        assert!(
            !cp.extra_trees.is_empty(),
            "unborn 嵌套仓应照常捕获成功（目录形态 skip）: {:?}",
            cp.extra_trees
        );
        assert!(cp.tree.is_some(), "主根捕获不受影响");
    }

    std::fs::write(root.join("code.txt"), "v2").unwrap();
    store.begin(2, "turn 2");

    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v1"
    );
    assert_eq!(
        std::fs::read_to_string(extra.join("sibling.txt")).unwrap(),
        "v1",
        "扩展根 tracked 面照常恢复"
    );
}

/// 7c. 主根同族坑回归锁：主工作区内**未声明**的嵌套仓（真实主仓 index
///     无 gitlink 条目）与 7a 同以目录形态条目到回调——skip 挂在两形态
///     回调上，主 tree 捕获照常成功（修复前：放行撞 index 路径校验，
///     整 turn 捕获失败）、嵌套仓不进树、同根普通文件照常 tracked、
///     rewind 对嵌套仓零触碰。夹具带空目录一并钉住：不影响捕获。
#[tokio::test]
async fn xroot_main_undeclared_nested_repo_capture_survives() {
    let (_dir, root, _extra) = xroot_fixture();
    let store = store_for(&root, None, &[]);
    let nested = root.join("nested");
    let nested_repo = git2::Repository::init(&nested).unwrap();
    std::fs::write(nested.join("inner.txt"), "opaque content").unwrap();
    commit_all(&nested_repo, "init");
    std::fs::create_dir_all(root.join("emptydir")).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    store.begin(1, "turn 1");

    let (main_hex, shadow) = {
        let guard = store.inner.lock();
        let cp = guard.cur.get(&None).expect("turn1 条目应在进行中桶");
        // 修复前：目录形态条目放行 = add_all 整体失败 = 主 tree 捕获失败。
        let main_hex = cp.tree.clone().expect("主 tree 捕获应成功");
        (main_hex, store.shadow.clone())
    };
    let repo = git2::Repository::open(&shadow).unwrap();
    let tree = repo
        .find_tree(git2::Oid::from_str(&main_hex).unwrap())
        .unwrap();
    let names: Vec<String> = tree.iter().map(|e| e.name().unwrap().to_string()).collect();
    assert_eq!(
        names,
        vec!["code.txt".to_string()],
        "主树应只含普通文件：未声明嵌套仓 opaque、空目录不进树"
    );

    // exec 副作用：tracked 面修改 + 嵌套仓内文件被删。
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    std::fs::remove_file(nested.join("inner.txt")).unwrap();
    store.begin(2, "turn 2");

    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v1"
    );
    assert!(
        !nested.join("inner.txt").exists(),
        "嵌套仓 opaque：回退不复活"
    );
}

/// 8. 落盘纪律：仅扩展根 tree 变化（主根字节不变 → 主 tree 恒等）也触发
///    落盘；零变化 turn 不留壳（既有纪律不受影响）。
#[tokio::test]
async fn xroot_change_alone_triggers_persist() {
    let (_dir, root, extra) = xroot_fixture();
    let ckpt = _dir.path().join("ckpt");
    std::fs::create_dir_all(&ckpt).unwrap();
    let store = store_for(&root, Some(&ckpt), &[&extra]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    store.begin(1, "turn 1");
    assert!(ckpt.join("turn-1.json").exists(), "首 touch 落盘");

    // 只动扩展根：主 tree 恒等，扩展根 tree 变化。
    std::fs::write(extra.join("late.log"), "written between turns").unwrap();
    store.begin(2, "turn 2");
    assert!(
        ckpt.join("turn-2.json").exists(),
        "扩展根 tree 变化但主 tree 未变——仍应落盘"
    );

    // 无任何变化 → 不落壳。
    store.begin(3, "turn 3");
    assert!(!ckpt.join("turn-3.json").exists(), "零变化不应留壳");
}

/// 9. 扩展根恢复与主影子库可用性**解耦**：主影子库被破坏（open 恒败）
///    时，健康的扩展根库照常恢复，不被连坐静默跳过（修复前扩展根恢复
///    嵌在主库 open 成功分支内）。主根本身 = 既有语义（主库不可用 →
///    工作区内恢复 no-op、保持现状，不在本批改动面）。
#[tokio::test]
async fn xroot_restore_independent_of_main_shadow_health() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(extra.join("build.log"), "v1").unwrap();
    store.begin(1, "turn 1");
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    std::fs::write(extra.join("build.log"), "v2").unwrap();
    store.begin(2, "turn 2");

    // 破坏主影子库：目录替换为同名普通文件 → 主库 open 恒败；扩展根库不动。
    let main_shadow = store.shadow.clone();
    assert!(main_shadow.is_dir(), "begin 后主影子库应已成形");
    std::fs::remove_dir_all(&main_shadow).unwrap();
    std::fs::write(&main_shadow, b"not a repo").unwrap();

    let report = store.restore_code(1).await;
    assert!(
        report.written.iter().any(|p| p == "build.log"),
        "扩展根应照常恢复: written={:?} failures={:?}",
        report.written,
        report.failures
    );
    assert_eq!(
        std::fs::read_to_string(extra.join("build.log")).unwrap(),
        "v1"
    );
    // 既有主库语义：不可用 = 工作区内恢复 no-op（code.txt 保持 v2）。
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v2"
    );
}

/// 10. 跨模式回落（会话曾以 git 模式记录，主仓 `.git` 消失 → JSON 形态
///     加载 git 时代索引）：扩展根无从恢复时逐根诚实进 failures，不静默
///     （无 git 后端 = 无 op_lock 可依，不冒险无锁恢复）。
#[tokio::test]
async fn xroot_cross_mode_fallback_reports_extra_failures() {
    let (_dir, root, extra) = xroot_fixture();
    let ckpt = _dir.path().join("ckpt");
    std::fs::create_dir_all(&ckpt).unwrap();
    let store = store_for(&root, Some(&ckpt), &[&extra]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(extra.join("build.log"), "v1").unwrap();
    store.begin(1, "turn 1");
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    std::fs::write(extra.join("build.log"), "v2").unwrap();
    store.begin(2, "turn 2");
    drop(store);

    // 主仓 .git 消失 → JSON 形态加载 git 时代索引。
    std::fs::remove_dir_all(root.join(".git")).unwrap();

    let store2 = store_for(&root, Some(&ckpt), &[&extra]);
    assert_eq!(store2.backend(), CheckpointBackend::Json);
    let report = store2.restore_code(1).await;
    let extra_str = extra.to_string_lossy().to_string();
    let hit = report
        .failures
        .iter()
        .find(|(p, w)| p == &extra_str && w.contains("影子库后端不可用"));
    assert!(hit.is_some(), "failures={:?}", report.failures);
    // 无后端：扩展根不被触碰（保持 v2），但失败对调用方可见。
    assert_eq!(
        std::fs::read_to_string(extra.join("build.log")).unwrap(),
        "v2"
    );
}

/// 声明用变更（相对路径 = 主根；绝对路径 = 扩展根 hybrid 全文臂）。
fn modify(path: impl Into<String>) -> FileChange {
    FileChange {
        path: path.into(),
        kind: FileChangeKind::Modify,
    }
}

/// 11. 冲突预检（scoped——生产入口 = rewind_from_cut 的
///     `conflict_scan_scoped`）：B 的 turn 内在扩展目录产生的未声明 exec
///     副作用，session-a 的回退跨过 B 的 turn 时必须进
///     `other_session_paths`（默认拒绝、force 可强过）——BUG-20261120-044
///     补闸的扩展根投影（声明面收集不到 exec 副作用，只能靠各根影子库的
///     窗口树归因）。路径带根前缀（绝对形态）；一条路径一个判定；不得再
///     以 unchecked 身份重复。两个扩展根各自独立归因。
#[tokio::test]
async fn xroot_conflict_scan_gates_other_session_side_effect() {
    let (_dir, root, extra_a) = xroot_fixture();
    let extra_b = _dir.path().join("extra-b");
    std::fs::create_dir_all(&extra_b).unwrap();
    let store = store_for(&root, None, &[&extra_a, &extra_b]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    store.begin_for_session(1, "A t1", Some("session-a"));
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    store
        .snapshot_for_session(&modify("code.txt"), Some("session-a"))
        .await;
    store.seal_turn(1);
    store.begin_for_session(2, "B t2", Some("session-b"));
    // B turn 内未声明 exec 副作用：两个扩展根各一个。
    std::fs::write(extra_a.join("b_side.log"), "B shell noise").unwrap();
    std::fs::write(extra_b.join("b_side.log"), "B shell noise").unwrap();
    store.begin_for_session(3, "A t3", Some("session-a"));

    let report = store.conflict_scan_scoped(1, Some("session-a"));
    assert!(
        report.conflicts.is_empty(),
        "code.txt 已封印指纹 = 现盘，零冲突: {:?}",
        report.conflicts
    );
    for extra in [&extra_a, &extra_b] {
        let p = extra.join("b_side.log").to_string_lossy().to_string();
        assert!(
            report.other_session_paths.contains(&p),
            "B 的扩展根 in-window 副作用必须进波及面（默认拒绝）: {:?}",
            report.other_session_paths
        );
        assert_eq!(
            report
                .other_session_paths
                .iter()
                .filter(|x| **x == p)
                .count(),
            1,
            "一条路径一个判定，不得重复: {:?}",
            report.other_session_paths
        );
        assert!(
            !report.unchecked_paths.contains(&p),
            "已进波及面的路径不得再以 unchecked 身份出现: {:?}",
            report.unchecked_paths
        );
    }
    assert_eq!(
        report.other_session_paths.len(),
        2,
        "波及面只有两条扩展根路径: {:?}",
        report.other_session_paths
    );
}

/// 12. 冲突预检（scoped）：trailing turn 的**声明路径**（writer，绝对
///     形态 → hybrid 全文臂）已由指纹面以 unchecked（未封印诚实跳过）
///     上报——扩展根树面 diff 必须按声明集排除，不得把同一路径再塞一遍
///     （一份路径一个判定）；begin 之后出现的**未声明新文件**（exec 副
///     作用）必须可见：进 unchecked_paths 且进 unchecked_new_paths
///     （Added 臂——restore 会物理擦除，「空闲期诞生的外部文件」保护面）。
#[tokio::test]
async fn xroot_conflict_scan_declared_not_duplicated_and_new_file_visible() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(extra.join("declared.txt"), "v1").unwrap();
    std::fs::write(extra.join("keep.txt"), "v1").unwrap();

    store.begin_for_session(1, "A t1", Some("session-a"));
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    store
        .snapshot_for_session(&modify("code.txt"), Some("session-a"))
        .await;
    store.seal_turn(1);
    store.begin_for_session(2, "A t2", Some("session-a"));
    // trailing turn（未封印）：声明路径改写 + 未声明新文件。
    std::fs::write(extra.join("declared.txt"), "v2").unwrap();
    store
        .snapshot_for_session(
            &modify(extra.join("declared.txt").to_string_lossy().to_string()),
            Some("session-a"),
        )
        .await;
    std::fs::write(extra.join("stray.log"), "shell noise").unwrap();

    let report = store.conflict_scan_scoped(2, Some("session-a"));
    let declared_abs = extra.join("declared.txt").to_string_lossy().to_string();
    let stray_abs = extra.join("stray.log").to_string_lossy().to_string();
    assert!(
        report.conflicts.is_empty(),
        "trailing turn 未封印 = 诚实跳过，不冒充冲突: {:?}",
        report.conflicts
    );
    assert_eq!(
        report.unchecked_paths,
        vec![declared_abs.clone(), stray_abs.clone()],
        "声明路径一份判定 + 未声明新文件可见"
    );
    assert_eq!(
        report.unchecked_new_paths,
        vec![stray_abs],
        "begin 后出现的未声明新文件 = Added 臂单列"
    );
    assert!(
        report.other_session_paths.is_empty(),
        "本会话自己的扩展根变更 = 回退本意，不得闸: {:?}",
        report.other_session_paths
    );
}

/// 13. 根注册与路径映射的纯函数面（零 git）：`set_extra_roots` 去重保序
///     （同路径双注册 / 分隔符差异按归一形态判重；大小写差异仅 Windows
///     判重——Linux 大小写敏感，case 变体是真实不同根，BUG-20261226-008）；
///     `xroot_shadow_path` 同根不同形态 → 同一库、异根 → 异库、落在主影子
///     库旁 `xroots/<8 hex>.git`；`xroot_relative` 的拒绝面（`..` / 相对
///     输入 / 根自身 / 界外 / 前缀相近的兄弟目录）与 canonicalize 兜底
///     （大小写漂移的在盘文件）。注册闸丢弃规则见 14。
#[test]
fn xroot_registration_dedup_and_path_mapping() {
    let (_dir, root, extra) = xroot_fixture();
    let extra_str = extra.to_string_lossy().to_string();
    // 大小写漂移形态（注册表 / 目标条目跨会话形态漂移的代理）。
    let upper = PathBuf::from(extra_str.to_uppercase());
    // Windows 分隔符漂移形态（`\` ↔ `/`；Unix 上反斜杠是合法文件名字符，
    // 不构成漂移）。
    let roots: Vec<PathBuf> = if cfg!(windows) {
        vec![
            extra.clone(),
            upper.clone(),
            PathBuf::from(extra_str.replace('\\', "/")),
        ]
    } else {
        vec![extra.clone(), upper.clone()]
    };
    let store = CheckpointStore::new(None, root.clone());
    store.set_extra_roots(roots);
    // BUG-20261226-008：判重折叠口径与 path_key 同源（仅 Windows）——
    // Windows 上 case 变体是形态漂移（去重合并）；Linux 大小写敏感，
    // case 变体是真实不同根（保留；无条件折叠会在注册闸静默吞掉后到根
    // = 快照盲区）。
    if cfg!(windows) {
        assert_eq!(
            store.extra_roots(),
            vec![extra.clone()],
            "去重保序：首个形态留档"
        );
    } else {
        assert_eq!(
            store.extra_roots(),
            vec![extra.clone(), upper.clone()],
            "Linux 大小写敏感：case 变体 = 不同根，不判重合并"
        );
    }

    let shadow = store.xroot_shadow_path(&extra);
    let base = store.shadow.parent().unwrap().join("xroots");
    assert_eq!(
        shadow.parent(),
        Some(base.as_path()),
        "扩展根影子库落在主影子库旁的 xroots/ 下"
    );
    let name = shadow.file_name().unwrap().to_string_lossy().to_string();
    let hex = name.strip_suffix(".git").expect("库名以 .git 结尾");
    assert!(
        hex.len() == 8
            && hex
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "库名 = sha256 前 8 位小写 hex: {name}"
    );
    if cfg!(windows) {
        assert_eq!(
            store.xroot_shadow_path(&upper),
            shadow,
            "同根不同形态 → 同一库（归一键 = norm + 仅 Windows 折叠）"
        );
    } else {
        assert_ne!(
            store.xroot_shadow_path(&upper),
            shadow,
            "Linux case 变体 = 不同根 → 异库"
        );
    }
    assert_ne!(
        store.xroot_shadow_path(&_dir.path().join("other")),
        shadow,
        "异根 → 异库"
    );
    assert_eq!(
        CheckpointStore::extra_root_matches(&extra_str, &upper.to_string_lossy()),
        cfg!(windows),
        "matches 判重折叠口径与注册闸同源（仅 Windows 折叠）"
    );
    assert!(!CheckpointStore::extra_root_matches(
        &extra_str,
        &root.to_string_lossy()
    ));

    let file = extra.join("sub").join("declared.txt");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "x").unwrap();
    let file_str = file.to_string_lossy().to_string();
    assert_eq!(
        store.xroot_relative(&extra, &file_str),
        Some("sub/declared.txt".to_string()),
        "词法剥根"
    );
    #[cfg(windows)]
    {
        let mixed = format!("{}\\sub/declared.txt", extra.to_string_lossy());
        assert_eq!(
            store.xroot_relative(&extra, &mixed),
            Some("sub/declared.txt".to_string()),
            "混合分隔符归一"
        );
        assert_eq!(
            store.xroot_relative(&extra, &file_str.to_uppercase()),
            Some("sub/declared.txt".to_string()),
            "大小写漂移：词法剥根 miss → canonicalize 兜底"
        );
    }
    assert_eq!(
        store.xroot_relative(&extra, &format!("{extra_str}/../x.txt")),
        None,
        "`..` 拒绝"
    );
    assert_eq!(
        store.xroot_relative(&extra, "sub/declared.txt"),
        None,
        "相对输入恒指主根 → 拒绝"
    );
    assert_eq!(
        store.xroot_relative(&extra, &extra_str),
        None,
        "根自身 → 拒绝"
    );
    assert_eq!(
        store.xroot_relative(&extra, &root.join("code.txt").to_string_lossy()),
        None,
        "界外 → 拒绝"
    );
    assert_eq!(
        store.xroot_relative(&extra, &format!("{extra_str}_sibling/x.txt")),
        None,
        "前缀相近的兄弟目录 → 拒绝（不得按字符串前缀误剥）"
    );
}

/// 14. 注册闸（`set_extra_roots` 三条丢弃规则，零 git）。背景：首版装配
///     曾把 `boundary.extra_roots` 全量喂进 checkpoint——项目 loop 下那是
///     `agent_home` ∪ `<ws>/agents/` ∪ 用户 extra_dirs ∪ 知识库根，Bot 域
///     内部根裹挟进快照（含 store 自身 = 自指 → 逐 turn 自变永不收敛；
///     rewind 连坐他会话资产）。夹具照生产项目 loop 常规布局（store 落
///     `agent_home/checkpoints/`）钉 store 级防线落点。降级布局（store 落
///     `<ws>/logs/project_checkpoints/`）下 `<ws>/agents/` 不含 store，
///     store 级防线挡不住——那一路靠装配正向派生 + nemesisbot 侧装配测试。
#[test]
fn xroot_set_extra_roots_registration_rules() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let project_dir = dir.path().join("proj");
    let agent_home = nemesis_path::resolve_agent_home_in_workspace(&ws, "p1");
    let cp_dir = agent_home.join("checkpoints");
    std::fs::create_dir_all(&cp_dir).unwrap();
    let store = CheckpointStore::new_with_shadow(
        Some(cp_dir.clone()),
        project_dir.clone(),
        cp_dir.join("repo.git"),
    );
    let user_extra = dir.path().join("user-extra");
    let kb_info = dir.path().join("kb-info");
    std::fs::create_dir_all(&user_extra).unwrap();
    std::fs::create_dir_all(&kb_info).unwrap();

    // (a) 首版装配形态全量喂入：自指根逐个剔除，用户根与知识库根保留。
    store.set_extra_roots(vec![
        agent_home.clone(),
        nemesis_path::resolve_agents_root_in_workspace(&ws),
        dir.path().to_path_buf(),
        cp_dir.clone(),
        cp_dir.join("repo.git"),
        user_extra.clone(),
        kb_info.clone(),
    ]);
    assert_eq!(
        store.extra_roots(),
        vec![user_extra.clone(), kb_info.clone()],
        "Bot 域内部根 / 含 store 的祖先 / store 自身 / 主影子库全剔除"
    );

    // (b) 等于/位于主根内 → 丢弃（主 tree 已覆盖）；相对输入 join 主根后
    //     恒落主根内，同归此条。
    store.set_extra_roots(vec![
        project_dir.clone(),
        project_dir.join("src"),
        PathBuf::from("rel-extra"),
        user_extra.clone(),
    ]);
    assert_eq!(store.extra_roots(), vec![user_extra.clone()]);

    // (c) 嵌套：外层根后到 → 取代内层、占首个内层的位（与输入顺序无关）；
    //     前缀相近的兄弟目录不互相吞。
    let kb_sub = kb_info.join("sub");
    store.set_extra_roots(vec![kb_sub.clone(), user_extra.clone(), kb_info.clone()]);
    assert_eq!(
        store.extra_roots(),
        vec![kb_info.clone(), user_extra.clone()],
        "外层后到：占首个内层的位"
    );
    store.set_extra_roots(vec![kb_info.clone(), kb_sub, user_extra.clone()]);
    assert_eq!(
        store.extra_roots(),
        vec![kb_info.clone(), user_extra.clone()],
        "外层先到：内层丢弃"
    );
    let kb_info2 = dir.path().join("kb-info2");
    store.set_extra_roots(vec![kb_info.clone(), kb_info2.clone()]);
    assert_eq!(
        store.extra_roots(),
        vec![kb_info.clone(), kb_info2.clone()],
        "前缀相近的兄弟目录都保留"
    );

    // (d) 重注册整体替换；空 = 多根面静默。
    store.set_extra_roots(vec![user_extra.clone()]);
    assert_eq!(store.extra_roots(), vec![user_extra.clone()]);
    store.set_extra_roots(Vec::new());
    assert!(store.extra_roots().is_empty());
}

/// 递归列出影子树全部非目录条目路径（repo 相对，正斜杠）。
fn tree_paths(repo: &git2::Repository, tree_hex: &str) -> Vec<String> {
    fn walk(repo: &git2::Repository, tree: &git2::Tree, prefix: &str, out: &mut Vec<String>) {
        for entry in tree.iter() {
            let name = entry.name().unwrap().to_string();
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if entry.kind() == Some(git2::ObjectType::Tree) {
                let sub = repo.find_tree(entry.id()).unwrap();
                walk(repo, &sub, &path, out);
            } else {
                out.push(path);
            }
        }
    }
    let tree = repo
        .find_tree(git2::Oid::from_str(tree_hex).unwrap())
        .unwrap();
    let mut out = Vec::new();
    walk(repo, &tree, "", &mut out);
    out
}

/// 取当前进行中条目（`turn`）的扩展根快照：(tree hex, 根串)。
fn extra_tree_of(store: &CheckpointStore, turn: usize) -> (String, String) {
    let guard = store.inner.lock();
    let cp = guard
        .cur
        .get(&None)
        .filter(|c| c.turn == turn)
        .unwrap_or_else(|| panic!("turn{turn} 条目应在进行中桶"));
    let snap = cp
        .extra_trees
        .first()
        .unwrap_or_else(|| panic!("turn{turn} 扩展根快照应在场"));
    (snap.tree.clone(), snap.root.clone())
}

/// 往扩展根影子库 index 预置一条主根前缀条目（模拟「已下钻」形态：库 index
/// 里已有主根路径前缀）。`main_dir` = 主根在扩展根下的目录名（盘上原样
/// 大小写）。
fn seed_main_root_prefix(shadow: &Path, main_dir: &str) {
    let repo = git2::Repository::open(shadow).unwrap();
    let blob = repo.blob(b"seed").unwrap();
    let mut index = repo.index().unwrap();
    index
        .add(&git2::IndexEntry {
            ctime: git2::IndexTime::new(0, 0),
            mtime: git2::IndexTime::new(0, 0),
            dev: 0,
            ino: 0,
            mode: 0o100644,
            uid: 0,
            gid: 0,
            file_size: 4,
            id: blob,
            flags: 0,
            flags_extended: 0,
            path: format!("{main_dir}/seed.txt").into_bytes(),
        })
        .unwrap();
    index.write().unwrap();
}

/// 15. 祖先形态扩展根（扩展根是主根的父目录；store 落主根外 → 合法保留）：
///     主根归主 tree 独占。(a) 常态：主根有 `.git/` → libgit2 以嵌套仓
///     目录形态条目交回调、不下钻，扩展树只含兄弟文件；(b) 已下钻形态：
///     扩展根影子 index 里已有主根前缀条目时 libgit2 无视 `.git` 继续下钻
///     （`contains_oitem` 先于 `.git` 检查，diff_generate.c:1068-1075）——
///     对照组直证该形态下主根文件确实到回调，随后钉 `under` 显式 skip 兜
///     底。没有它，主根文件从此进两棵树：跨该时刻 rewind 时先行的主根
///     恢复刚还原的文件，会被随后的扩展根恢复当「Added」物理删除；(c)
///     rewind 落在已下钻形态上：兄弟文件走扩展树回退、主根文件走主树
///     回退、互不连坐。
///
/// 夹具主根目录名刻意带大写（`MyProject`，2026-12-25 提交前复审补齐）：
/// add_all 回调拿到的是盘上原样大小写的相对路径，而排除键两侧是
/// `path_key` 形态（Windows 已折叠大小写）——路径段不按同口径折叠时，
/// 真实项目目录（几乎恒带大写）下 `under` 恒 false、排除整体失效；目录名
/// 全小写的旧夹具把它掩盖成绿。
#[tokio::test]
async fn xroot_ancestor_extra_root_skips_main_root() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    let root = work.join("MyProject");
    std::fs::create_dir_all(&root).unwrap();
    git2::Repository::init(&root).unwrap();
    // store 落主根外（项目 loop 布局形态）：祖先根 `work` 不含 store。
    let cp_dir = dir.path().join("bot").join("checkpoints");
    std::fs::create_dir_all(&cp_dir).unwrap();
    let store = CheckpointStore::new_with_shadow(
        Some(cp_dir.clone()),
        root.clone(),
        cp_dir.join("repo.git"),
    );
    store.set_extra_roots(vec![work.clone()]);
    assert_eq!(
        store.extra_roots(),
        vec![work.clone()],
        "祖先形态合法保留：store 不在扩展根内"
    );
    assert_eq!(store.backend(), CheckpointBackend::Git);

    // (a) 常态。
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(work.join("sibling.txt"), "s1").unwrap();
    store.begin(1, "turn 1");
    let shadow = store.xroot_shadow_path(&work);
    {
        let (hex, snap_root) = extra_tree_of(&store, 1);
        assert!(
            CheckpointStore::extra_root_matches(&snap_root, &work.to_string_lossy()),
            "快照根 = 祖先扩展根: {snap_root}"
        );
        let repo = git2::Repository::open(&shadow).unwrap();
        assert_eq!(
            tree_paths(&repo, &hex),
            vec!["sibling.txt".to_string()],
            "常态：主根（含 .git/）对祖先扩展根是嵌套仓，opaque 不下钻"
        );
    }

    // (b) 已下钻形态：预置主根前缀 index 条目。
    seed_main_root_prefix(&shadow, "MyProject");
    // 对照组（只读探测，index 不落盘）：该形态下主根文件到不到回调。
    // open 重读盘上 config `core.bare=true`（生产 init 的 set_workdir 不落
    // config，只清内存标志）→ add_all 需按生产 ensure_workdir 同款纪律钉
    // 回 workdir 清 bare 标志（内存态，不落盘）。
    let mut reached = Vec::new();
    {
        let mut repo = git2::Repository::open(&shadow).unwrap();
        repo.set_workdir(&work, false).unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(
                ["**"],
                git2::IndexAddOption::DEFAULT,
                Some(&mut |path: &Path, _spec: &[u8]| {
                    reached.push(path.to_string_lossy().to_string());
                    1 // 全 skip：探测不改 index
                }),
            )
            .unwrap();
        // 不 write：盘上 index 保持预置形态。
    }
    assert!(
        reached.iter().any(|p| p == "MyProject/code.txt"),
        "对照组：index 已有主根前缀时 libgit2 无视 .git 下钻主根（否则下方的 skip 断言是空转）: {reached:?}"
    );

    std::fs::write(root.join("code.txt"), "v2").unwrap();
    std::fs::write(work.join("sibling.txt"), "s2").unwrap();
    store.begin(2, "turn 2");
    {
        let (hex, _) = extra_tree_of(&store, 2);
        let repo = git2::Repository::open(&shadow).unwrap();
        let paths = tree_paths(&repo, &hex);
        assert!(
            paths.contains(&"sibling.txt".to_string()),
            "兄弟文件照常进扩展树: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p == "MyProject/code.txt"),
            "已下钻形态：主根下路径仍被显式 skip，主根归主 tree 独占: {paths:?}"
        );
    }

    // (c) rewind 落在已下钻形态上（恢复前的现状树同样走 skip）。
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    std::fs::write(work.join("sibling.txt"), "s3").unwrap();
    seed_main_root_prefix(&shadow, "MyProject");
    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v1",
        "主根文件走主树回退，且不被扩展根恢复当 Added 删除"
    );
    assert_eq!(
        std::fs::read_to_string(work.join("sibling.txt")).unwrap(),
        "s1",
        "兄弟文件走扩展树回退"
    );
}

/// 16. 扩展根套精简忽略表（2026-12-25 提交前复审拍板）：通用构建产物
///     （node_modules/）不进树——turn 内改动 rewind 不触碰；主 workspace
///     语境条目（images/）**进树**——对挂载目录它们是内容，静默忽略 =
///     rewind 盲区换位置。词表单一真相源 nemesis-path
///     `UNIVERSAL_IGNORED_DIRS`（与主根全表 `WORKSPACE_IGNORED_DIRS` 的
///     刻意差异，见 write_tree_impl 分模式注释）。
#[tokio::test]
async fn xroot_extra_mode_uses_universal_ignore_table() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);

    std::fs::create_dir_all(extra.join("node_modules")).unwrap();
    std::fs::create_dir_all(extra.join("images")).unwrap();
    let nm = extra.join("node_modules").join("lib.js");
    let img = extra.join("images").join("sprite.png");
    let note = extra.join("notes.txt");
    std::fs::write(&nm, "v1").unwrap();
    std::fs::write(&img, "v1").unwrap();
    std::fs::write(&note, "v1").unwrap();
    store.begin(1, "turn 1");

    // turn 内三处改动：构建产物 / 语境内容 / 普通内容。
    std::fs::write(&nm, "v2").unwrap();
    std::fs::write(&img, "v2").unwrap();
    std::fs::write(&note, "v2").unwrap();
    store.begin(2, "turn 2");

    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert_eq!(
        std::fs::read_to_string(&note).unwrap(),
        "v1",
        "对照臂：普通内容走扩展树回退，恢复真实发生"
    );
    assert_eq!(
        std::fs::read_to_string(&img).unwrap(),
        "v1",
        "images 是主 workspace 语境条目，扩展根模式不忽略（进树可回退）"
    );
    assert_eq!(
        std::fs::read_to_string(&nm).unwrap(),
        "v2",
        "node_modules 命中精简表不进树，rewind 不触碰构建产物改动"
    );
}

/// 17. Windows 保留设备名文件（字面 `nul`，`\\?\` verbatim 旁路落盘——
///     普通 Win32 API 建不出来但 WSL 等旁路能留下）不打挂整根快照。
///     2026-12-29 BUG 回归锁：此前 add_all 回调无保留名族，libgit2
///     index 路径校验 `invalid path: 'tools/McpTest/nul'; class=Index`
///     整体 Err → 扩展根整根 degraded + 横幅。跳过族语义 = 未纳管文件：
///     其余文件照常进树可回退，nul 本体不被触碰（不删不改名；两轮树里
///     都没有它，rewind 的 diff 不产生该条目，也不会被 Added 臂误擦）。
#[cfg(windows)]
#[tokio::test]
async fn xroot_windows_reserved_name_skips_without_failing_root() {
    let (_dir, root, extra) = xroot_fixture();
    let store = store_for(&root, None, &[&extra]);

    let nul = extra.join("tools").join("McpTest").join("nul");
    std::fs::create_dir_all(nul.parent().unwrap()).unwrap();
    // canonicalize 返回 `\\?\` verbatim 形态，经 NT 命名空间旁路 DOS
    // 设备名解析真造一个（正是事故文件的落盘方式）。
    let nul_verbatim = std::fs::canonicalize(nul.parent().unwrap())
        .unwrap()
        .join("nul");
    std::fs::write(&nul_verbatim, b"reserved").unwrap();

    let note = extra.join("notes.txt");
    std::fs::write(&note, "v1").unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    store.begin(1, "turn 1");

    std::fs::write(&note, "v2").unwrap();
    store.begin(2, "turn 2");

    // 修复前：begin(1) 的扩展根快照 add_all 整体 Err → 该根 tree 缺席，
    // restore 报 failures；修复后：nul 跳过、其余照常进树。
    let report = store.restore_code(1).await;
    assert!(report.ok(), "failures={:?}", report.failures);
    assert_eq!(
        std::fs::read_to_string(&note).unwrap(),
        "v1",
        "nul 在场不得拖垮整根快照：普通文件必须照常进树可回退"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v1",
        "主根照常（同库不同根，nul 只在扩展根）"
    );
    assert_eq!(
        std::fs::read(&nul_verbatim).unwrap(),
        b"reserved",
        "保留名文件本体必须原样保留（bot 不动用户文件）"
    );
    // 显式 verbatim 删除防 tempdir Drop 卡保留名。
    std::fs::remove_file(&nul_verbatim).unwrap();
}
