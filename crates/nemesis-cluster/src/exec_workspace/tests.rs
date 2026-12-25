//! exec_workspace 单测（worker 侧档案工作副本）。
//!
//! 场景矩阵：非档案任务零接管 / 基线解包（收件箱消费+sidecar）/ 空树基线 /
//! prompt 附加段 / 全树 diff（增/改/删/未动）/ finish 全链（真 outbox 入队
//! + 变更集随行 + 工作副本清扫）/ 零差异纯记录 / 残留清扫。

use std::path::PathBuf;

use super::{
    BASELINE_SIDECAR_NAME, BaselineSidecar, assembling_marker_path, exec_dir_for,
    exec_root_in_workspace, finish_task_exec, sweep_exec_residual, write_sidecar,
};
use crate::changeset::{CHANGESET_DIR_NAME, read_changeset};
use crate::outbox::{TransferOutbox, TransferTransport};
use crate::transfer::{
    TRANSFER_KIND_EXECUTION_RECORDS, TRANSFER_KIND_PROJECT_BASELINE, TransferFileEntry, sha256_hex,
};

// ---------------------------------------------------------------------------

/// 本套件只测入队（磁盘形态），不驱动推送循环——transport 恒不该被调用。
struct NoopTransport;

#[async_trait::async_trait]
impl TransferTransport for NoopTransport {
    async fn call(
        &self,
        _peer: &str,
        _action: &str,
        _payload: serde_json::Value,
        _timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        panic!("exec_workspace 单测不得触发网络推送");
    }
}

// ---------------------------------------------------------------------------

struct Ws {
    root: PathBuf,
}

impl Ws {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("nmb-exec-ws-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn outbox(&self) -> TransferOutbox {
        TransferOutbox::new(
            &self.root,
            "node-w".into(),
            std::sync::Arc::new(NoopTransport),
            Box::new(|| 0),
        )
    }

    /// 造 worker 侧执行记录（cluster_logs/<source>/<ts>_<task>/log.md）。
    fn seed_logs(&self, task_id: &str) {
        let dev = nemesis_path::resolve_cluster_logs_dir_in_workspace(&self.root).join("node-a");
        let dir = dev.join(format!("2026-09-14_00-00-00-000_{task_id}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("log.md"), b"execution log").unwrap();
    }

    /// 造收件箱基线档（transfer.end 落地形态）。
    fn seed_baseline_inbox(&self, task_id: &str, files: &[(&str, &[u8])]) {
        let inbox = nemesis_path::cluster_dir_in_workspace(&self.root)
            .join("inbox")
            .join(task_id);
        let files_root = inbox.join("files");
        std::fs::create_dir_all(&files_root).unwrap();
        let mut entries = Vec::new();
        for (rel, data) in files {
            let dest = files_root.join(rel);
            if let Some(p) = dest.parent() {
                std::fs::create_dir_all(p).unwrap();
            }
            std::fs::write(&dest, data).unwrap();
            entries.push(TransferFileEntry {
                path: rel.to_string(),
                size: data.len() as u64,
                sha256: sha256_hex(data),
            });
        }
        let begin = crate::transfer::TransferBegin {
            transfer_id: format!("{task_id}-x"),
            task_id: task_id.to_string(),
            kind: TRANSFER_KIND_PROJECT_BASELINE.into(),
            source_node: "node-a".into(),
            total_bytes: entries.iter().map(|e| e.size).sum(),
            chunk_size: 1024,
            chunk_count: 1,
            files: entries,
            content_hash: "hash".into(),
        };
        std::fs::write(
            inbox.join("manifest.json"),
            serde_json::to_string_pretty(&begin).unwrap(),
        )
        .unwrap();
        std::fs::write(
            inbox.join("landed.json"),
            serde_json::json!({ "kind": TRANSFER_KIND_PROJECT_BASELINE }).to_string(),
        )
        .unwrap();
    }

    fn payload_with_baseline(commit: &str) -> serde_json::Value {
        serde_json::json!({ "content": "task", "_baseline_commit": commit })
    }
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// ---------------------------------------------------------------------------

/// 非档案任务（payload 无 `_baseline_commit`）零接管。
#[test]
fn non_archive_payload_is_noop() {
    let ws = Ws::new("noop");
    let hook = super::ExecReceiveHook::new(&ws.root);
    assert!(
        hook.receive("t-noop-1", &serde_json::json!({ "content": "x" }))
            .is_none()
    );
    assert!(!exec_dir_for(&ws.root, "t-noop-1").exists());
}

/// 基线解包：收件箱 → 工作副本 + sidecar + prompt 附加段；收件箱被消费。
#[test]
fn unpack_baseline_consumes_inbox_and_writes_sidecar() {
    let ws = Ws::new("unpack");
    ws.seed_baseline_inbox("t-unpack-1", &[("src/a.h", b"alpha\n" as &[u8])]);
    let hook = super::ExecReceiveHook::new(&ws.root);
    let appendix = hook
        .receive("t-unpack-1", &Ws::payload_with_baseline("c0ffee"))
        .expect("_baseline_commit 在场必须产出 prompt 附加段");
    assert!(
        appendix.contains("Working Directory"),
        "附加段必须含工作目录段: {appendix}"
    );
    assert!(
        appendix.contains("t-unpack-1")
            || appendix.contains(
                exec_dir_for(&ws.root, "t-unpack-1")
                    .to_string_lossy()
                    .as_ref()
            )
    );

    let exec = exec_dir_for(&ws.root, "t-unpack-1");
    assert_eq!(std::fs::read(exec.join("src/a.h")).unwrap(), b"alpha\n");
    assert!(exec.join(BASELINE_SIDECAR_NAME).exists());
    assert!(
        !nemesis_path::cluster_dir_in_workspace(&ws.root)
            .join("inbox")
            .join("t-unpack-1")
            .exists(),
        "解包成功必须消费收件箱"
    );
}

/// 空树基线：收件箱无档（master NothingToSend 形态）→ 空工作副本 + 空 sidecar。
#[test]
fn empty_baseline_tree_gets_empty_sidecar() {
    let ws = Ws::new("emptytree");
    let hook = super::ExecReceiveHook::new(&ws.root);
    let appendix = hook
        .receive("t-emptytree-1", &Ws::payload_with_baseline("cafe01"))
        .expect("空树基线同样产出附加段");
    assert!(appendix.contains("0 个文件"));
    let exec = exec_dir_for(&ws.root, "t-emptytree-1");
    let sidecar_raw = std::fs::read_to_string(exec.join(BASELINE_SIDECAR_NAME)).unwrap();
    let sidecar: BaselineSidecar = serde_json::from_str(&sidecar_raw).unwrap();
    assert_eq!(sidecar.baseline_commit, "cafe01");
    assert!(sidecar.files.is_empty());
}

/// finish：非档案任务（无 exec 目录）= Ok(false)，调用方走既有纯记录路径。
#[test]
fn finish_without_exec_dir_is_not_archive() {
    let ws = Ws::new("finish-no");
    let ob = ws.outbox();
    assert!(
        !finish_task_exec(&ws.root, &ob, "t-fn-1", "node-a").unwrap(),
        "无 exec 目录必须返回 Ok(false)"
    );
}

/// finish 全链：改动文件 → 变更集随行入队 + 工作副本清扫。
#[test]
fn finish_builds_changeset_and_cleans_up() {
    let ws = Ws::new("finish-yes");
    let task = "t-fy-1";
    ws.seed_logs(task);

    // 工作副本：基线 a.h(改) + b.h(未动) + c.h(新)；基线里的 d.h 被删。
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(exec.join("src")).unwrap();
    std::fs::write(exec.join("src/a.h"), b"alpha-v2\n").unwrap();
    std::fs::write(exec.join("src/b.h"), b"beta\n").unwrap();
    std::fs::write(exec.join("src/c.h"), b"gamma\n").unwrap();
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "base123".into(),
            files: vec![
                TransferFileEntry {
                    path: "src/a.h".into(),
                    size: 8,
                    sha256: sha256_hex(b"alpha-v1"),
                },
                TransferFileEntry {
                    path: "src/b.h".into(),
                    size: 5,
                    sha256: sha256_hex(b"beta\n"),
                },
                TransferFileEntry {
                    path: "src/d.h".into(),
                    size: 5,
                    sha256: sha256_hex(b"delta"),
                },
            ],
        },
    )
    .unwrap();

    let ob = ws.outbox();
    assert!(
        finish_task_exec(&ws.root, &ob, task, "node-a").unwrap(),
        "档案管线 finish 必须返回 Ok(true)"
    );
    assert!(!exec.exists(), "终结后工作副本必须清扫");
    // 变更集暂存目录同样清理。
    assert!(
        !exec_root_in_workspace(&ws.root)
            .join(format!(".cs-{task}"))
            .exists()
    );

    // outbox 载荷内：执行记录 + 变更集同行；diff 结果正确（a 改 / c 新 / d 删）。
    let payload = ob.outbox_root().join(task).join("payload");
    assert!(payload.join("log.md").exists(), "执行记录必须随行");
    let (manifest, contents) = read_changeset(&payload)
        .expect("变更集必须随载荷在场")
        .expect("变更集必须合法");
    assert_eq!(manifest.base_commit, "base123");
    let paths: Vec<&str> = manifest.upserts.iter().map(|u| u.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["src/a.h", "src/c.h"],
        "改动+新增入 upsert，b 未动不入"
    );
    assert_eq!(manifest.deletions, vec!["src/d.h"]);
    assert_eq!(
        contents
            .iter()
            .find(|c| c.path == "src/a.h")
            .unwrap()
            .content,
        b"alpha-v2\n"
    );
    assert!(
        payload
            .join(CHANGESET_DIR_NAME)
            .join("files/src/a.h")
            .exists(),
        "变更集文件内容必须落载荷 files/"
    );
}

/// finish 零差异：不产变更集（纯记录交付），工作副本仍清扫。
#[test]
fn finish_untouched_tree_skips_changeset() {
    let ws = Ws::new("finish-clean");
    let task = "t-fc-1";
    ws.seed_logs(task);
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(&exec).unwrap();
    std::fs::write(exec.join("same.h"), b"same\n").unwrap();
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "b".into(),
            files: vec![TransferFileEntry {
                path: "same.h".into(),
                size: 5,
                sha256: sha256_hex(b"same\n"),
            }],
        },
    )
    .unwrap();

    let ob = ws.outbox();
    assert!(
        finish_task_exec(&ws.root, &ob, task, "node-a").unwrap(),
        "零差异 finish 必须返回 Ok(true)"
    );
    let payload = ob.outbox_root().join(task).join("payload");
    assert!(payload.join("log.md").exists());
    assert!(read_changeset(&payload).is_none(), "零差异不得产变更集");
    assert!(!exec.exists());
}

/// finish 入队失败（无执行记录）= Err 且现场保留（清扫可重试）。
#[test]
fn finish_enqueue_failure_preserves_scene() {
    let ws = Ws::new("finish-err");
    let task = "t-fe-1";
    // 故意不造 cluster_logs 记录 → enqueue 失败。
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(&exec).unwrap();
    std::fs::write(exec.join("x.h"), b"x\n").unwrap();
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "b".into(),
            files: vec![],
        },
    )
    .unwrap();

    let ob = ws.outbox();
    assert!(finish_task_exec(&ws.root, &ob, task, "node-a").is_err());
    assert!(exec.exists(), "入队失败必须保留工作副本现场");
}

/// （T-MRG-1 吞变更集）：装配标记生命周期——Err 出口
/// （现场保留）不留残标（残标会让 master 兜底永久观望，下轮兜底须
/// 能按旧语义重推）；Ok 出口 exec 连同标记一起清扫；标记在 exec 树外，
/// 绝不进 diff（零差异不得因标记变非零差异）。
#[test]
fn finish_assembling_marker_cleared_on_all_exits() {
    // Err 路径：无执行记录 → enqueue 失败，现场保留但标记必须清。
    let ws = Ws::new("finish-marker");
    let task = "t-fm-1";
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(&exec).unwrap();
    std::fs::write(exec.join("x.h"), b"x\n").unwrap();
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "b".into(),
            files: vec![],
        },
    )
    .unwrap();
    let marker = assembling_marker_path(&exec_root_in_workspace(&ws.root), task);
    let ob = ws.outbox();
    assert!(finish_task_exec(&ws.root, &ob, task, "node-a").is_err());
    assert!(exec.exists(), "入队失败必须保留工作副本现场");
    assert!(
        !marker.exists(),
        "Err 出口必须清装配标记（残标 = master 兜底永久观望）"
    );

    // Ok 路径：补上执行记录后重跑 → 入队成功，exec 连同标记一起清扫。
    ws.seed_logs(task);
    assert!(finish_task_exec(&ws.root, &ob, task, "node-a").unwrap());
    assert!(!exec.exists(), "终结后工作副本必须清扫");
    assert!(!marker.exists());
}

/// 残留清扫：带 sidecar 的 exec 目录重新入队并清理。
#[test]
fn sweep_residual_reenqueues_and_cleans() {
    let ws = Ws::new("sweep");
    let task = "t-sw-1";
    ws.seed_logs(task);
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(&exec).unwrap();
    std::fs::write(exec.join("w.h"), b"w\n").unwrap();
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "b".into(),
            files: vec![],
        },
    )
    .unwrap();

    let ob = ws.outbox();
    assert_eq!(sweep_exec_residual(&ws.root, &ob, &|_| false), 1);
    assert!(!exec.exists());
    assert!(
        ob.outbox_root()
            .join(task)
            .join("payload")
            .join("changeset")
            .exists()
    );
}

/// 静态保障：执行记录与基线 kind 常量不漂移（wire 契约）。
#[test]
fn transfer_kinds_stable() {
    assert_eq!(TRANSFER_KIND_EXECUTION_RECORDS, "execution_records");
    assert_eq!(TRANSFER_KIND_PROJECT_BASELINE, "project_baseline");
}

// ---------------------------------------------------------------------------
// （机制加固）：`_debug/` 调试产物双向排除
// ---------------------------------------------------------------------------

/// `is_debug_artifact` 边界：根级 `_debug` 与 `_debug/` 前缀算；形近名
/// （`debug`、`_debugger`）与子目录内的 `_debug`（`src/_debug/x`）不算——
/// 语义钉死为「工作副本根级 `_debug/` 目录」。
#[test]
fn is_debug_artifact_boundary() {
    assert!(super::is_debug_artifact("_debug"));
    assert!(super::is_debug_artifact("_debug/probe.txt"));
    assert!(super::is_debug_artifact("_debug/a/b/c.txt"));
    assert!(!super::is_debug_artifact("debug"));
    assert!(!super::is_debug_artifact("debug/x"));
    assert!(!super::is_debug_artifact("_debugger"), "形近名不算");
    assert!(
        !super::is_debug_artifact("src/_debug/x"),
        "子目录内的 _debug 不在根级语义内"
    );
}

/// diff_tree 双向排除：工作副本 `_debug/probe.txt` 不进 upserts；基线残留
/// `_debug/old.txt` 缺失不进 deletions；普通文件改动照常进变更集。
#[test]
fn diff_tree_excludes_debug_artifacts_both_ways() {
    let ws = Ws::new("debugdiff");
    let exec = exec_dir_for(&ws.root, "t-dbg-1");
    std::fs::create_dir_all(exec.join("_debug")).unwrap();
    std::fs::write(exec.join("_debug/probe.txt"), b"probe output\n").unwrap();
    std::fs::create_dir_all(exec.join("src")).unwrap();
    std::fs::write(exec.join("src/a.h"), b"alpha-v2\n").unwrap();

    let baseline = vec![
        TransferFileEntry {
            path: "src/a.h".into(),
            size: 8,
            sha256: sha256_hex(b"alpha-v1"),
        },
        // 基线里残留的历史调试产物，工作副本已不存在——不报删除。
        TransferFileEntry {
            path: "_debug/old.txt".into(),
            size: 4,
            sha256: sha256_hex(b"oldd"),
        },
    ];
    let (upserts, contents, deletions, _skipped) = super::diff_tree(&exec, &baseline).unwrap();
    let paths: Vec<&str> = upserts.iter().map(|u| u.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["src/a.h"],
        "调试产物不得进 upserts，普通改动照常: {paths:?}"
    );
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0].path, "src/a.h");
    assert!(
        deletions.is_empty(),
        "基线残留调试产物缺失不得报删除: {deletions:?}"
    );
}

/// BUG-20261124-031：围栏拒绝的文件（8.3 形态名，Windows/Linux 均可创建；
/// 裸 `CON` 在 Win32 盘上不可创建无法作夹具）进 skipped 申报而非静默蒸发
/// ——master 验收能看到注记，普通文件照常进变更集。
#[test]
fn diff_tree_reports_fenced_path_in_skipped() {
    let ws = Ws::new("fencediff");
    let exec = exec_dir_for(&ws.root, "t-fence-1");
    std::fs::create_dir_all(&exec).unwrap();
    std::fs::write(exec.join("abcdef~1.txt"), b"fenced\n").unwrap();
    std::fs::write(exec.join("keep.txt"), b"kept\n").unwrap();

    let baseline: Vec<TransferFileEntry> = Vec::new(); // 全是新增
    let (upserts, contents, deletions, skipped) = super::diff_tree(&exec, &baseline).unwrap();
    let paths: Vec<&str> = upserts.iter().map(|u| u.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["keep.txt"],
        "围栏拒绝文件不得进 upserts: {paths:?}"
    );
    assert_eq!(contents.len(), 1);
    assert!(deletions.is_empty());
    assert_eq!(skipped.len(), 1, "围栏拒绝必须申报 skipped: {skipped:?}");
    assert!(
        skipped[0].contains("abcdef~1.txt") && skipped[0].contains("围栏拒绝"),
        "申报须指名文件并注明围栏拒绝: {skipped:?}"
    );
}

/// 端到端钉死：只写 `_debug/` 的工作副本 = 零差异交付（纯记录，不产
/// 变更集）——过滤在 finish 生产路径生效，不只是孤立函数。
#[test]
fn finish_debug_only_tree_is_zero_diff() {
    let ws = Ws::new("finish-dbgonly");
    let task = "t-fdb-1";
    ws.seed_logs(task);
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(exec.join("_debug")).unwrap();
    std::fs::write(exec.join("_debug/probe.txt"), b"probe\n").unwrap();
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "b".into(),
            files: vec![],
        },
    )
    .unwrap();

    let ob = ws.outbox();
    assert!(finish_task_exec(&ws.root, &ob, task, "node-a").unwrap());
    let payload = ob.outbox_root().join(task).join("payload");
    assert!(payload.join("log.md").exists());
    assert!(read_changeset(&payload).is_none(), "纯调试产物不得产变更集");
}

/// is_build_artifact 边界：只排顶层 `target/`（含深层内容）；形近名
/// （targets/、target_dir）不算；子目录内的同名不排（S-「无争议名」
/// 纪律的有实证收窄发生在管线层，不动通用剪枝语义）。
#[test]
fn is_build_artifact_boundary() {
    assert!(super::is_build_artifact("target"));
    assert!(super::is_build_artifact("target/debug/x.pdb"));
    assert!(super::is_build_artifact("target/release/lib.d"));
    assert!(!super::is_build_artifact("targets"), "形近名不算");
    assert!(!super::is_build_artifact("target_dir/x"), "形近名不算");
    assert!(
        !super::is_build_artifact("src/target/data.bin"),
        "子目录内的同名不在顶层语义内"
    );
}

/// diff_tree 双向排除顶层 `target/`：worker 构建产物不进 upserts；基线
/// 残留产物缺失不报删除；`src/target` 深层同名不受牵连照常进变更集
/// （68MB/405 文件构建垃圾进变更集）。
#[test]
fn diff_tree_excludes_top_level_target_both_ways() {
    let ws = Ws::new("targetdiff");
    let exec = exec_dir_for(&ws.root, "t-tgt-1");
    std::fs::create_dir_all(exec.join("target").join("debug")).unwrap();
    std::fs::write(exec.join("target/debug/app.exe"), b"MZfake").unwrap();
    std::fs::create_dir_all(exec.join("src/target")).unwrap();
    std::fs::write(exec.join("src/target/data.bin"), b"deep-v2\n").unwrap();
    std::fs::create_dir_all(exec.join("src")).unwrap();
    std::fs::write(exec.join("src/a.h"), b"alpha-v2\n").unwrap();

    let baseline = vec![
        TransferFileEntry {
            path: "src/a.h".into(),
            size: 8,
            sha256: sha256_hex(b"alpha-v1"),
        },
        // 基线里残留的历史构建产物，工作副本已不存在——不报删除。
        TransferFileEntry {
            path: "target/debug/old.pdb".into(),
            size: 5,
            sha256: sha256_hex(b"oldpd"),
        },
    ];
    let (upserts, contents, deletions, _skipped) = super::diff_tree(&exec, &baseline).unwrap();
    let paths: Vec<&str> = upserts.iter().map(|u| u.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["src/a.h", "src/target/data.bin"],
        "顶层 target/ 双向排除、深层同名照常: {paths:?}"
    );
    assert_eq!(contents.len(), 2);
    assert!(
        deletions.is_empty(),
        "基线残留构建产物缺失不得报删除: {deletions:?}"
    );
}

/// 只写 `target/` 的工作副本 = 零差异交付（纯记录，不产变更集）——顶层
/// 排除在 finish 生产路径生效（镜像 finish_debug_only_tree_is_zero_diff）。
#[test]
fn finish_target_only_tree_is_zero_diff() {
    let ws = Ws::new("finish-tgtonly");
    let task = "t-ftgt-1";
    ws.seed_logs(task);
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(exec.join("target/debug")).unwrap();
    std::fs::write(exec.join("target/debug/app.exe"), b"MZfake").unwrap();
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "b".into(),
            files: vec![],
        },
    )
    .unwrap();

    let ob = ws.outbox();
    assert!(finish_task_exec(&ws.root, &ob, task, "node-a").unwrap());
    let payload = ob.outbox_root().join(task).join("payload");
    assert!(payload.join("log.md").exists());
    assert!(read_changeset(&payload).is_none(), "纯构建产物不得产变更集");
}

// ---------------------------------------------------------------------------
// BUG-：残留进程清扫（A）+ 不可读文件韧性跳过（B）+
// 周期兜底护栏（D）
// ---------------------------------------------------------------------------

/// 短/畸形任务标识不触发清扫（护栏：防误伤 + 测试环境零子进程 spawn）。
#[test]
fn kill_leftover_short_needle_is_noop() {
    assert_eq!(super::kill_task_leftover_processes("short-id"), 0);
    assert_eq!(super::kill_task_leftover_processes(""), 0);
}

/// 真实进程清扫：命令行含任务标识的探针进程被强杀（Windows 走 PowerShell
/// CIM 查询；unix 走 /proc 扫描）。
#[cfg(windows)]
#[test]
fn kill_leftover_processes_kills_real_process() {
    let needle = "nbkilltest-0123456789abcdef";
    let mut child = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!("Start-Sleep -Seconds 30 # {needle}"),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn 探针进程");
    // 等进程出现在进程表（PS 启动 ~1-2s）。
    std::thread::sleep(std::time::Duration::from_millis(2500));
    let killed = super::kill_task_leftover_processes(needle);
    assert!(killed >= 1, "探针进程必须被清扫: {killed}");
    for _ in 0..50 {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(200)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("探针进程未被清扫（kill 谎报成功）");
}

#[cfg(unix)]
#[test]
fn kill_leftover_processes_kills_real_process() {
    let needle = "nbkilltest-0123456789abcdef";
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("sleep 30 # {needle}"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn 探针进程");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let killed = super::kill_task_leftover_processes(needle);
    assert!(killed >= 1, "探针进程必须被清扫: {killed}");
    for _ in 0..50 {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(200)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("探针进程未被清扫（kill 谎报成功）");
}

/// B 根修：被锁文件（独占句柄）不再废掉整个变更集——该文件进
/// manifest.skipped 申报，其余文件照常入队合并。
#[cfg(windows)]
#[test]
fn finish_tolerates_locked_file_via_skipped_manifest() {
    use std::os::windows::fs::OpenOptionsExt;

    let ws = Ws::new("finish-locked");
    let task = "t-lock-1";
    ws.seed_logs(task);
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(exec.join("db")).unwrap();
    std::fs::write(exec.join("db/data.bin"), b"v2").unwrap();
    std::fs::write(exec.join("src.h"), b"changed\n").unwrap();
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "b".into(),
            files: vec![
                TransferFileEntry {
                    path: "db/data.bin".into(),
                    size: 2,
                    sha256: sha256_hex(b"v1"),
                },
                TransferFileEntry {
                    path: "src.h".into(),
                    size: 8,
                    sha256: sha256_hex(b"original"),
                },
            ],
        },
    )
    .unwrap();

    // 独占句柄持锁（share_mode 0）——模拟浏览器对工作副本内 profile 库的锁。
    let _lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(exec.join("db/data.bin"))
        .unwrap();

    let ob = ws.outbox();
    assert!(
        finish_task_exec(&ws.root, &ob, task, "node-a").unwrap(),
        "单文件锁不得阻断档案管线"
    );
    let payload = ob.outbox_root().join(task).join("payload");
    let (manifest, contents) = read_changeset(&payload)
        .expect("变更集必须照常入队")
        .expect("变更集必须可读");
    assert_eq!(
        manifest.upserts.len(),
        1,
        "仅未锁文件进 upserts: {:?}",
        manifest.upserts
    );
    assert_eq!(manifest.upserts[0].path, "src.h");
    assert_eq!(contents.len(), 1);
    assert_eq!(manifest.skipped.len(), 1, "{:?}", manifest.skipped);
    assert!(
        manifest.skipped[0].starts_with("db/data.bin"),
        "跳过注记必须点名文件: {:?}",
        manifest.skipped
    );
}

/// B 根修（unix 臂）：chmod 000 文件跳过进 manifest.skipped，其余照常。
#[cfg(unix)]
#[test]
fn finish_tolerates_unreadable_file_via_skipped_manifest() {
    use std::os::unix::fs::PermissionsExt;

    let ws = Ws::new("finish-unreadable");
    let task = "t-unread-1";
    ws.seed_logs(task);
    let exec = exec_dir_for(&ws.root, task);
    std::fs::create_dir_all(exec.join("db")).unwrap();
    std::fs::write(exec.join("db/data.bin"), b"v2").unwrap();
    std::fs::write(exec.join("src.h"), b"changed\n").unwrap();
    std::fs::set_permissions(
        exec.join("db/data.bin"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    // 环境探针（trivial probe）：root 语境（CAP_DAC_OVERRIDE）可读 0o000
    // 文件，不可读注入失效——诚实跳过而非假红；权限就地恢复。
    if std::fs::File::open(exec.join("db/data.bin")).is_ok() {
        std::fs::set_permissions(
            exec.join("db/data.bin"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        return;
    }
    write_sidecar(
        &exec,
        &BaselineSidecar {
            baseline_commit: "b".into(),
            files: vec![
                TransferFileEntry {
                    path: "db/data.bin".into(),
                    size: 2,
                    sha256: sha256_hex(b"v1"),
                },
                TransferFileEntry {
                    path: "src.h".into(),
                    size: 8,
                    sha256: sha256_hex(b"original"),
                },
            ],
        },
    )
    .unwrap();

    let ob = ws.outbox();
    assert!(finish_task_exec(&ws.root, &ob, task, "node-a").unwrap());
    let payload = ob.outbox_root().join(task).join("payload");
    let (manifest, _) = read_changeset(&payload)
        .expect("变更集必须照常入队")
        .expect("变更集必须可读");
    assert_eq!(manifest.upserts.len(), 1);
    assert_eq!(manifest.upserts[0].path, "src.h");
    assert_eq!(manifest.skipped.len(), 1);
    assert!(manifest.skipped[0].starts_with("db/data.bin"));
}

/// D 护栏：skip_running 命中的任务不触碰（工作副本原样），其余照常入队。
#[test]
fn sweep_skips_running_task() {
    let ws = Ws::new("sweep-running");
    for (task, body) in [("t-run-1", b"aaa\n" as &[u8]), ("t-run-2", b"bbb\n")] {
        ws.seed_logs(task);
        let exec = exec_dir_for(&ws.root, task);
        std::fs::create_dir_all(&exec).unwrap();
        std::fs::write(exec.join("w.h"), body).unwrap();
        write_sidecar(
            &exec,
            &BaselineSidecar {
                baseline_commit: "b".into(),
                files: vec![],
            },
        )
        .unwrap();
    }

    let done = sweep_exec_residual(&ws.root, &ws.outbox(), &|id| id == "t-run-1");
    assert_eq!(done, 1, "仅非活跃任务被清扫");
    assert!(
        exec_dir_for(&ws.root, "t-run-1").exists(),
        "活跃任务的工作副本不可触碰"
    );
    assert!(!exec_dir_for(&ws.root, "t-run-2").exists());
}

// ---------------------------------------------------------------------------
// BUG-20261226-011 回归锁：变更集收集条目流中途 Err = 整体 Err（残缺清单
// 照常成档 = 截断清单把仍在场基线文件申报成 deletions（master 合并会删
// 项目里仍在场的文件）/ 把真实改动静默漏出变更集）。故障拼接注入（std
// ReadDir 两平台均无真 OS 确定性中途失败触发形态）。
// ---------------------------------------------------------------------------

#[test]
fn diff_walk_fault_is_wholesale_err() {
    let root = std::env::temp_dir().join(format!("nmb-diff-walk-fault-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("b.txt"), b"b").unwrap();

    let entries = |fault: Option<usize>| -> Vec<std::io::Result<std::fs::DirEntry>> {
        let mut list: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.map_err(|err| std::io::Error::new(err.kind(), err.to_string())))
            .collect();
        list.sort_by_key(|e| match e {
            Ok(en) => en.file_name(),
            Err(_) => std::ffi::OsString::new(),
        });
        if let Some(i) = fault {
            list.insert(
                i,
                Err(std::io::Error::other("injected mid-iteration fault")),
            );
        }
        list
    };

    // 健康对照：两文件全收，零 skipped。
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    super::diff_walk_in(
        entries(None).into_iter(),
        &root,
        &root,
        &mut out,
        &mut skipped,
    )
    .expect("可信清单必须 Ok");
    assert_eq!(out.len(), 2, "健康清单两文件全收: {out:?}");
    assert!(skipped.is_empty(), "{skipped:?}");

    // 故障注入：中途 Err → 整体 Err（调用方 ? 丢弃半档，diff_tree 不产
    // 残缺变更集）。
    let mut out2 = Vec::new();
    let mut skipped2 = Vec::new();
    let err = super::diff_walk_in(
        entries(Some(1)).into_iter(),
        &root,
        &root,
        &mut out2,
        &mut skipped2,
    )
    .expect_err("截断清单必须 Err");
    assert!(err.contains("清单不可信"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

/// NotFound 分两义锁：子目录消失 = 合法缺席（skipped 申报，其余照常）；
/// 根目录消失 = 现场不一致（Err 上抛——照旧成档会把全部基线文件申报成
/// 假删除）。
#[test]
fn diff_walk_notfound_split_semantics() {
    let root = std::env::temp_dir().join(format!("nmb-diff-walk-nf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();

    // 子目录 NotFound：合法缺席，Ok + skipped 申报。
    let ghost_sub = root.join("ghost");
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    super::diff_walk(&root, &ghost_sub, &mut out, &mut skipped).expect("子目录合法缺席必须 Ok");
    assert!(out.is_empty() && skipped.len() == 1, "{out:?} {skipped:?}");
    assert!(skipped[0].contains("合法缺席"), "{skipped:?}");

    // 根目录 NotFound：Err，不走 skipped 申报（防全量假删除清单成档）。
    let ghost_root = root.join("ghost-root");
    let mut out2 = Vec::new();
    let mut skipped2 = Vec::new();
    let err = super::diff_walk(&ghost_root, &ghost_root, &mut out2, &mut skipped2)
        .expect_err("根目录消失必须 Err");
    assert!(err.contains("清单不可信"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}
