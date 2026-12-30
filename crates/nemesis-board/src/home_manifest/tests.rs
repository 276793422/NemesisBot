//! home_manifest 单测（看板项目会话化批次 3）。
//!
//! 覆盖：init 三态（fresh 写入 / 已存在拒覆盖 / 损坏 fail-closed）、
//! record 幂等 upsert + 只增不删、缺席 manifest 记账 = Err、dossier 导出
//! 按 root 去重、dispatch 实态对账（与 store 一致 + 二次幂等 + 无目录跳过
//! 主引用 + 改名投影刷新）、README 渲染分节。

use super::*;
use crate::assignment::Actor;
use crate::models::NewIssue;
use crate::store::BoardStore;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// 唯一临时目录（crate 无 tempfile 依赖，与 store/tests.rs 同款）。
fn temp_root(name: &str) -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-hmtest-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn fixture_store(name: &str) -> BoardStore {
    let dir = temp_root(name);
    BoardStore::open(&dir.join("board.db"), "NB").expect("open store")
}

fn meta(pid: i64, name: &str, directory: Option<&str>) -> HomeProjectMeta {
    HomeProjectMeta {
        pid,
        name: name.into(),
        project_type: crate::PROJECT_TYPE_PROJECT_DEV.into(),
        directory: directory.map(|s| s.into()),
        created_at: 1_700_000_000,
        created_by_session: Some("agent:main:abc".into()),
    }
}

#[test]
fn init_fresh_writes_manifest_and_readme() {
    let home = temp_root("init-fresh");
    init_home_manifest(&home, meta(7, "仿生终端", Some("D:/proj/x"))).expect("init");
    let m = read_home_manifest(&home)
        .expect("读回")
        .expect("fresh init 后 manifest 必须在场");
    assert_eq!(m.version, MANIFEST_VERSION);
    assert_eq!(m.project.pid, 7);
    assert_eq!(m.project.name, "仿生终端");
    // A 类约定声明三件（llm/spill/dossiers）。
    let kinds: Vec<&str> = m.own_assets.iter().map(|a| a.kind.as_str()).collect();
    assert_eq!(kinds, vec!["llm", "spill", "dossiers"]);
    // 初稿无引用、无导出、未对账。
    assert!(m.references.is_empty());
    assert!(m.dossier_exports.is_empty());
    assert!(m.reconciled_at.is_none());
    // README 投影在场且含关键信息。
    let readme = std::fs::read_to_string(readme_path(&home)).expect("README 投影必须随 init 落盘");
    assert!(readme.contains("仿生终端"));
    assert!(readme.contains("board:project:7"));
    assert!(readme.contains("D:/proj/x"));
    assert!(readme.contains("自有资产"));
}

#[test]
fn init_rejects_existing_manifest() {
    let home = temp_root("init-exists");
    init_home_manifest(&home, meta(1, "first", None)).expect("首次 init");
    let err = init_home_manifest(&home, meta(2, "second", None)).expect_err("已存在必须拒绝覆盖");
    assert!(err.contains("拒绝初稿覆盖"), "报错要点名幂等纪律: {err}");
    // 原初稿原封不动（拒绝覆盖 = 不产生半写）。
    let m = read_home_manifest(&home).expect("读回").expect("在场");
    assert_eq!(m.project.name, "first");
}

#[test]
fn corrupt_manifest_fails_closed() {
    let home = temp_root("corrupt");
    init_home_manifest(&home, meta(3, "victim", None)).expect("init");
    std::fs::write(manifest_path(&home), b"{ not json").expect("写坏 manifest");
    // 读 = Err（不是 Ok(None)——损坏 ≠ 缺席）。
    let err = read_home_manifest(&home).expect_err("损坏必须 fail-closed");
    assert!(err.contains("fail-closed"), "报错要点名拒绝静默重建: {err}");
    // init 拒覆盖（绝不静默重建抹平历史）。
    assert!(init_home_manifest(&home, meta(4, "rebuild", None)).is_err());
    // record 拒记账（fail-closed 不掩盖损坏）。
    let r = record_reference(
        &home,
        ReferenceEntry {
            kind: "worker_dispatch".into(),
            key: "t".into(),
            location: None,
            note: None,
            recorded_at: String::new(),
        },
    );
    assert!(r.is_err(), "损坏态下记账必须 Err");
    // 对账同样拒。
    let store = fixture_store("corrupt-store");
    assert!(reconcile_dispatch_references(&home, &store, 3).is_err());
}

#[test]
fn record_reference_upserts_idempotently_and_never_deletes() {
    let home = temp_root("record");
    init_home_manifest(&home, meta(5, "grow", None)).expect("init");
    let mk = |kind: &str, key: &str, note: &str| ReferenceEntry {
        kind: kind.into(),
        key: key.into(),
        location: Some("loc".into()),
        note: Some(note.into()),
        recorded_at: String::new(),
    };
    record_reference(&home, mk("worker_dispatch", "t1", "第一")).expect("记 t1");
    record_reference(&home, mk("worker_dispatch", "t2", "第二")).expect("记 t2");
    record_reference(&home, mk("turn_wal", "w1", "轮账")).expect("记 w1");
    // 同 (kind,key) 再记 = 更新不新增。
    record_reference(&home, mk("worker_dispatch", "t1", "更新后")).expect("更新 t1");
    let m = read_home_manifest(&home).expect("读回").expect("在场");
    assert_eq!(m.references.len(), 3, "同键 upsert 不得新增行");
    let t1 = m
        .references
        .iter()
        .find(|r| r.kind == "worker_dispatch" && r.key == "t1")
        .expect("t1 仍在");
    assert_eq!(t1.note.as_deref(), Some("更新后"));
    assert!(!t1.recorded_at.is_empty(), "upsert 刷新 recorded_at");
    // 其余条目原样（只增不删）。
    assert!(
        m.references
            .iter()
            .any(|r| r.kind == "worker_dispatch" && r.key == "t2")
    );
    assert!(m.references.iter().any(|r| r.kind == "turn_wal"));
}

#[test]
fn record_requires_manifest_present() {
    let home = temp_root("no-manifest");
    let r = record_reference(
        &home,
        ReferenceEntry {
            kind: "worker_dispatch".into(),
            key: "t".into(),
            location: None,
            note: None,
            recorded_at: String::new(),
        },
    );
    let err = r.expect_err("缺席 manifest 必须先 init");
    assert!(err.contains("先 init"), "报错要点名补初稿: {err}");
}

#[test]
fn dossier_export_dedupes_by_root() {
    let home = temp_root("dossier");
    init_home_manifest(&home, meta(6, "exported", None)).expect("init");
    let mk = |root: &str| DossierExportEntry {
        root: root.into(),
        scope: "whole_project".into(),
        exported_at: String::new(),
    };
    record_dossier_export(&home, mk("home/dossiers/1")).expect("第一次导出");
    record_dossier_export(&home, mk("home/dossiers/1")).expect("同 root 幂等");
    record_dossier_export(&home, mk("D:/out/custom")).expect("自定义落点");
    let m = read_home_manifest(&home).expect("读回").expect("在场");
    assert_eq!(m.dossier_exports.len(), 2, "同 root 只记一行");
    assert!(m.dossier_exports.iter().all(|e| !e.exported_at.is_empty()));
}

#[test]
fn reconcile_matches_store_state_and_is_idempotent() {
    let store = fixture_store("reconcile");
    let project_dir = temp_root("reconcile-proj-dir");
    let project = store
        .create_project(
            "对账项目",
            "",
            None,
            "",
            "",
            Some(project_dir.to_str().unwrap()),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("建项目");
    let i1 = store
        .create_issue(NewIssue {
            title: "子任务一".into(),
            description: String::new(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .expect("建单1");
    let i2 = store
        .create_issue(NewIssue {
            title: "子任务二".into(),
            description: String::new(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .expect("建单2");
    // 三行派发：i1 两行（多代历史）+ i2 一行。
    store
        .insert_dispatch("task-a1", i1.id, "Node-A", &Actor::system("test"))
        .expect("派发行");
    store
        .insert_dispatch("task-a2", i1.id, "Node-B", &Actor::system("test"))
        .expect("派发行");
    store
        .insert_dispatch("task-b1", i2.id, "Node-A", &Actor::system("test"))
        .expect("派发行");

    let home = temp_root("reconcile-home");
    init_home_manifest(
        &home,
        meta(project.id, "对账项目", Some(project_dir.to_str().unwrap())),
    )
    .expect("init");
    let n = reconcile_dispatch_references(&home, &store, project.id).expect("对账");
    // 1 条 project_directory + 3 条 worker_dispatch。
    assert_eq!(n, 4, "目录主引用 + 每行派发一条");
    let m = read_home_manifest(&home).expect("读回").expect("在场");
    let dir_ref = m
        .references
        .iter()
        .find(|r| r.kind == "project_directory")
        .expect("目录主引用在场");
    assert_eq!(
        dir_ref.location.as_deref(),
        Some(project_dir.to_str().unwrap())
    );
    for (task, worker) in [
        ("task-a1", "Node-A"),
        ("task-a2", "Node-B"),
        ("task-b1", "Node-A"),
    ] {
        let r = m
            .references
            .iter()
            .find(|r| r.kind == "worker_dispatch" && r.key == task)
            .unwrap_or_else(|| panic!("worker_dispatch {task} 必须在场"));
        assert_eq!(r.location.as_deref(), Some(worker));
        assert!(r.note.as_deref().unwrap_or_default().contains("子任务"));
    }
    assert!(m.reconciled_at.is_some(), "对账后必须盖章");
    // 二次对账幂等：条数不涨（只刷 note/recorded_at）。
    let n2 = reconcile_dispatch_references(&home, &store, project.id).expect("二账");
    assert_eq!(n2, 4, "幂等对账不得新增重复行");
    // 单子项目的 README 含派发条目。
    let readme = std::fs::read_to_string(readme_path(&home)).expect("README");
    assert!(readme.contains("task-a1"));
    assert!(readme.contains("Node-B"));
}

#[test]
fn reconcile_without_directory_skips_project_directory_ref() {
    let store = fixture_store("reconcile-nodir");
    let project = store
        .create_project(
            "无目录项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("建项目");
    let home = temp_root("reconcile-nodir-home");
    init_home_manifest(&home, meta(project.id, "无目录项目", None)).expect("init");
    let n = reconcile_dispatch_references(&home, &store, project.id).expect("对账");
    assert_eq!(n, 0, "无目录无派发 = 空引用清单");
    let m = read_home_manifest(&home).expect("读回").expect("在场");
    assert!(m.references.is_empty());
    assert!(m.reconciled_at.is_some(), "空对账也盖章（诚实标注时刻）");
}

/// 改名对账刷新：ProjectPatch.name 可变 → 对账点刷新 manifest 投影 +
/// README 同步 + 引用条目不受影响（幂等只增不删）。
#[test]
fn reconcile_refreshes_renamed_project_name() {
    let store = fixture_store("reconcile-rename");
    let project_dir = temp_root("reconcile-rename-dir");
    let project = store
        .create_project(
            "旧名项目",
            "",
            None,
            "",
            "",
            Some(project_dir.to_str().unwrap()),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("建项目");
    let home = temp_root("reconcile-rename-home");
    init_home_manifest(
        &home,
        meta(project.id, "旧名项目", Some(project_dir.to_str().unwrap())),
    )
    .expect("init");
    store
        .update_project(
            project.id,
            &crate::models::ProjectPatch {
                name: Some("新名项目".into()),
                ..Default::default()
            },
        )
        .expect("改名");
    reconcile_dispatch_references(&home, &store, project.id).expect("对账");
    let m = read_home_manifest(&home).expect("读回").expect("在场");
    assert_eq!(m.project.name, "新名项目", "对账点刷新改名投影");
    assert!(
        m.references.iter().any(|r| r.kind == "project_directory"),
        "改名不影响引用条目"
    );
    let readme = std::fs::read_to_string(readme_path(&home)).expect("README");
    assert!(readme.contains("新名项目"), "README 投影同步新名");
    assert!(!readme.contains("旧名项目"), "旧名不残留");
    // 幂等：再对账一次引用条数不涨。
    let n2 = reconcile_dispatch_references(&home, &store, project.id).expect("二账");
    assert_eq!(n2, 1, "幂等对账不得新增重复行");
}

#[test]
fn render_readme_sections() {
    let m = HomeManifest {
        version: MANIFEST_VERSION,
        project: meta(9, "渲染项目", Some("/tmp/r")),
        own_assets: builtin_own_assets(),
        references: vec![ReferenceEntry {
            kind: "worker_dispatch".into(),
            key: "tk-1".into(),
            location: Some("Node-A".into()),
            note: Some("issue NB-2 派发实态 running".into()),
            recorded_at: "2026-12-01T00:00:00+08:00".into(),
        }],
        dossier_exports: vec![DossierExportEntry {
            root: "home/dossiers/x".into(),
            scope: "whole_project".into(),
            exported_at: "2026-12-01T00:00:00+08:00".into(),
        }],
        reconciled_at: Some("2026-12-01T00:00:00+08:00".into()),
    };
    let readme = render_readme(&m);
    assert!(readme.contains("# 看板项目会话资产：渲染项目"));
    assert!(readme.contains("board:project:9"));
    assert!(readme.contains("创建来源会话"));
    assert!(readme.contains("## 自有资产（物理收拢）"));
    assert!(readme.contains("## 外部引用（指针，不搬运）"));
    assert!(readme.contains("[worker_dispatch] tk-1 @ `Node-A`"));
    assert!(readme.contains("## 档案导出记录"));
    assert!(readme.contains("最近对账"));
    // 纯函数：同 manifest 同字节。
    assert_eq!(render_readme(&m), readme);
    // 空引用清单渲染占位提示。
    let mut empty = m.clone();
    empty.references.clear();
    assert!(render_readme(&empty).contains("尚无"));
}

#[test]
fn render_readme_folds_newlines_in_record_lines() {
    // BUG-20261230-025：项目名 / 引用键 / 节点 id / 注记（内嵌 issue 标题）
    // 携带换行会把记录行拆成正文行——渲染点只折行（非表格行），代码跨度
    // 内管道保持字面。
    let dirty = HomeManifest {
        version: MANIFEST_VERSION,
        project: HomeProjectMeta {
            directory: Some("/tmp/a\nb".into()),
            created_by_session: Some("agent:main\r\nx".into()),
            ..meta(11, "项目\n伪造行", None)
        },
        own_assets: Vec::new(),
        references: vec![ReferenceEntry {
            kind: "worker_dispatch".into(),
            key: "cluster_rpc:Node\r\nB/tk-9".into(),
            location: Some("Node\r\nB|injector".into()),
            note: Some("issue NB-3（标题\n- 伪造条目）派发实态 delivered".into()),
            recorded_at: "2026-12-30T00:00:00+08:00".into(),
        }],
        dossier_exports: vec![DossierExportEntry {
            root: "home/dossiers/x\ny".into(),
            scope: "whole_project".into(),
            exported_at: "2026-12-30T00:00:00+08:00".into(),
        }],
        reconciled_at: None,
    };
    let readme = render_readme(&dirty);
    let count = |needle: &str| readme.matches(needle).count();

    assert_eq!(count("# 看板项目会话资产："), 1, "{readme}");
    assert!(
        readme.contains("# 看板项目会话资产：项目 伪造行\n"),
        "{readme}"
    );
    assert!(readme.contains("- 项目：项目 伪造行（pid=11"), "{readme}");
    assert!(
        readme.contains("- 项目目录（交付树）：`/tmp/a b`"),
        "{readme}"
    );
    assert!(
        readme.contains("- 创建来源会话：`agent:main  x`"),
        "{readme}"
    );
    // 引用行恒一条：键 / 节点 id / 注记全部折行，代码跨度内管道字面保留。
    assert_eq!(count("- [worker_dispatch] "), 1, "{readme}");
    assert!(
        readme.contains(
            "- [worker_dispatch] cluster_rpc:Node  B/tk-9 @ `Node  B|injector`—— issue NB-3（标题 - 伪造条目）派发实态 delivered\n"
        ),
        "{readme}"
    );
    assert!(
        !readme.contains("\n- 伪造条目"),
        "注记换行不得伪造出新列表项: {readme}"
    );
    assert!(
        readme.contains("- `home/dossiers/x y`（whole_project"),
        "{readme}"
    );
    // 行数守恒：与同内容「已折行」形态逐行等价（换行攻击不增行）。
    let mut clean = dirty.clone();
    clean.project.name = "项目 伪造行".into();
    clean.project.directory = Some("/tmp/a b".into());
    clean.project.created_by_session = Some("agent:main  x".into());
    clean.references[0].key = "cluster_rpc:Node  B/tk-9".into();
    clean.references[0].location = Some("Node  B|injector".into());
    clean.references[0].note = Some("issue NB-3（标题 - 伪造条目）派发实态 delivered".into());
    clean.dossier_exports[0].root = "home/dossiers/x y".into();
    assert_eq!(
        readme,
        render_readme(&clean),
        "换行折空格后应与净形逐字节一致"
    );
}
