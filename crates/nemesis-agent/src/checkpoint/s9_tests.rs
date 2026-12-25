//! 覆盖率批次：checkpoint.rs 剩余未覆盖行。
//! - 200（+198-203）：restore_code 的 Some(body) 写回臂——begin →
//!   snapshot(Modify)（读原内容）→ 改写文件 → restore 写回 + Create 分支
//!   删除新建文件。
//! - 254-255：truncate_from 的持久化目录清理循环收尾（真实 dir 下
//!   turn-N.json 文件的解析/删除路径）。
//! - 262：persist 的 to_vec_pretty 失败分支结构性不可达（纯
//!   String/usize/Option 结构，见报告豁免组）。

use super::*;

fn temp_root(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "nemesis_ckpt_s9_{}_{}_{}",
        tag,
        std::process::id(),
        line!()
    ))
}

/// restore_code：Modify 快照写回原文（198-203），Create 快照删除文件。
#[tokio::test]
async fn restore_code_writes_back_and_deletes_by_snapshot_kind() {
    let root = temp_root("restore");
    let ckpt_dir = root.join(".checkpoints").join("s9.ckpt");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "original").unwrap();

    let store = CheckpointStore::new(Some(ckpt_dir), root.clone());
    store.begin(1, "turn one");
    store
        .snapshot(&FileChange {
            path: "a.txt".to_string(),
            kind: FileChangeKind::Modify,
        })
        .await;
    store
        .snapshot(&FileChange {
            path: "made_up.txt".to_string(),
            kind: FileChangeKind::Create,
        })
        .await;

    // 轮内改动：a.txt 被改、made_up.txt 被建
    std::fs::write(root.join("a.txt"), "modified").unwrap();
    std::fs::write(root.join("made_up.txt"), "created during turn").unwrap();

    let report = store.restore_code(1).await;
    let written = report.written;
    let deleted = report.deleted;
    assert_eq!(written, vec!["a.txt".to_string()]);
    assert_eq!(deleted, vec!["made_up.txt".to_string()]);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "original"
    );
    assert!(!root.join("made_up.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261225-007：Windows 大小写不敏感卷上，同文件大小写变体声明
/// （`Config.TXT` vs `config.txt`）rel: 键保留声明侧大小写 → 键分裂 →
/// 第二变体 mid-turn 内容冒充第二份基线（BUG-20261110-047 同族：restore
/// 后写覆盖先写，rewind 恢复到错误版本）。修复 = dedup 键在 cfg(windows)
/// 下折叠大小写（identity 域；`repo_relative_path` 原值仍供 IO/树接口）。
/// POSIX 大小写敏感不折叠——两个声明是真两个文件，本钉不编译。
#[cfg(windows)]
#[tokio::test]
async fn case_variant_declarations_share_one_baseline_on_windows() {
    let root = temp_root("casevar");
    let ckpt_dir = root.join(".checkpoints").join("casevar.ckpt");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Config.TXT"), "v1").unwrap();

    let store = CheckpointStore::new(Some(ckpt_dir), root.clone());
    store.begin(1, "case variant turn");
    store
        .snapshot(&FileChange {
            path: "Config.TXT".to_string(),
            kind: FileChangeKind::Modify,
        })
        .await;
    // 轮内变更 + 大小写变体声明同一文件（Windows 卷上同一真实文件；
    // 键分裂时 v2 冒充第二份基线，restore 后写覆盖先写）。
    std::fs::write(root.join("Config.TXT"), "v2").unwrap();
    store
        .snapshot(&FileChange {
            path: "config.txt".to_string(),
            kind: FileChangeKind::Modify,
        })
        .await;

    let report = store.restore_code(1).await;
    assert!(
        report.failures.is_empty(),
        "no capture failures expected: {:?}",
        report.failures
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Config.TXT")).unwrap(),
        "v1",
        "rewind must bring back turn-start content v1 \
         (split keys let v2 masquerade as a second baseline and win the restore)"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// truncate_from：持久化目录里 turn-2.json 被删、turn-1.json 保留
/// （240-255 全路径，含解析与 remove_file）。
#[tokio::test]
async fn truncate_from_removes_persisted_turn_files() {
    let root = temp_root("trunc");
    let ckpt_dir = root.join(".checkpoints").join("s9.ckpt");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let store = CheckpointStore::new(Some(ckpt_dir.clone()), root.clone());
    // 新语义（空 turn 不落盘）：只有产生文件快照的 turn 才落盘。
    store.begin(1, "first");
    store
        .snapshot(&FileChange {
            path: "f1.txt".into(),
            kind: FileChangeKind::Modify,
        })
        .await;
    store.begin(2, "second");
    store
        .snapshot(&FileChange {
            path: "f2.txt".into(),
            kind: FileChangeKind::Modify,
        })
        .await;
    assert!(ckpt_dir.join("turn-1.json").exists());
    assert!(ckpt_dir.join("turn-2.json").exists());

    store.truncate_from(2);
    assert!(
        !ckpt_dir.join("turn-2.json").exists(),
        "turn-2 removed from disk"
    );
    assert!(ckpt_dir.join("turn-1.json").exists(), "turn-1 kept");
    let metas = store.list_meta();
    assert_eq!(metas.len(), 1, "only turn-1 remains in memory");
    assert_eq!(metas[0].turn, 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261224-011：`..` 形态声明路径双连失真。
/// 旧代码 safe_path/repo_relative_path 对含 `..` 路径一刀切 None：
/// ① 基线读不到（content=None → restore capture_failures，还原诚实失败）；
/// ② dedup 键按声明形态分裂（`sub/../x.txt` raw: vs `x.txt` rel:）→
/// 形态变体绕过去重，mid-turn 内容冒充最早基线（BUG-20261110-047 同族
/// 复发窗：restore「applied」写回的却是变更后内容 = 静默假还原）。
/// FS 级解析后同物同键、基线按实际落点 IO。
#[tokio::test]
async fn dotdot_declared_path_baseline_captured_and_restorable() {
    let root = temp_root("dotdot");
    let ckpt_dir = root.join(".checkpoints").join("dotdot.ckpt");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("x.txt"), "v1").unwrap();

    let store = CheckpointStore::new(Some(ckpt_dir), root.clone());
    store.begin(1, "dotdot turn");
    store
        .snapshot(&FileChange {
            path: "sub/../x.txt".to_string(),
            kind: FileChangeKind::Modify,
        })
        .await;
    // 轮内变更 + 第二形态声明同一文件（旧代码两键并存，v2 冒充基线）。
    std::fs::write(root.join("x.txt"), "v2").unwrap();
    store
        .snapshot(&FileChange {
            path: "x.txt".to_string(),
            kind: FileChangeKind::Modify,
        })
        .await;

    let report = store.restore_code(1).await;
    assert!(
        !report.written.is_empty(),
        "baseline must be captured and restored, failures={:?}",
        report.failures
    );
    assert!(
        report.failures.is_empty(),
        "no capture failures expected: {:?}",
        report.failures
    );
    assert_eq!(
        std::fs::read_to_string(root.join("x.txt")).unwrap(),
        "v1",
        "restore must bring back turn-start content v1 \
         (old code either honestly failed capture or silently wrote v2 back)"
    );
    let _ = std::fs::remove_dir_all(&root);
}
