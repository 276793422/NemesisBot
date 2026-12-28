//! `FileCheckpointStore` — milestone 1b step 3.
//!
//! Directory layout (per CLAUDE.md plan):
//!   `{root}/checkpoints/{execution_id}/{checkpoint_id}.json`
//!
//! Each checkpoint is one JSON file. We deliberately scan the directory on
//! `latest()` / `list()` instead of maintaining an in-memory index — the OS
//! page cache makes this fast for the scales we care about, and we avoid the
//! cache-coherence bugs that an index would introduce across processes.
//!
//! Corrupt files (unparseable JSON) are quarantined to
//!   `{execution_id}/.corrupt/{checkpoint_id}.json`
//! so a single bad write doesn't poison `latest()` for the whole execution.

use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::Utc;
use tracing::warn;

use super::store::{CheckpointStore, StoreError};
use super::types::{Checkpoint, CheckpointMeta};

/// Filesystem-backed [`CheckpointStore`].
///
/// `root` is the parent directory; checkpoints live under
/// `{root}/checkpoints/`. Gateway points this at
/// `{home}/workspace/workflow/checkpoints/` so the layout becomes
/// `{home}/workspace/workflow/checkpoints/{exec}/{cp}.json`.
pub struct FileCheckpointStore {
    root: PathBuf,
}

impl FileCheckpointStore {
    /// Create the store, ensuring the `checkpoints/` subdirectory exists.
    pub fn new<P: AsRef<Path>>(root: P) -> Result<Self, StoreError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("checkpoints"))?;
        Ok(Self { root })
    }

    fn checkpoints_dir(&self) -> PathBuf {
        self.root.join("checkpoints")
    }

    fn exec_dir(&self, execution_id: &str) -> PathBuf {
        self.checkpoints_dir()
            .join(sanitize_path_component(execution_id))
    }

    fn checkpoint_path(&self, execution_id: &str, checkpoint_id: &str) -> PathBuf {
        self.exec_dir(execution_id)
            .join(format!("{}.json", sanitize_path_component(checkpoint_id)))
    }

    fn corrupt_dir(&self, execution_id: &str) -> PathBuf {
        self.exec_dir(execution_id).join(".corrupt")
    }

    /// Atomically write `bytes` to `final_path`。
    ///
    /// BUG-20261126-101：委托 `nemesis_utils::file::write_file_atomic`
    /// 单一出口（goals BUG-20261106-001 / BUG-20261109-024 同族收敛，
    /// 横向扫描补齐的最后一个漏收敛成员）。此前自制 tmp+rename 三缺口：
    /// ① 固定临时名 `final_path.with_extension(<id>.tmp)`——同 checkpoint
    ///    id 并发写（多实例同 workspace 双 gateway / 同 id 重试）交错在
    ///    同一 tmp 上，先完成者的 rename 可把另一方写到一半的半截 JSON
    ///    提交成正式 checkpoint（load 端 quarantine 只兜住可检出的损坏，
    ///    恢复目标仍丢该 checkpoint）；第二个写者 rename ENOENT 诚实失败
    ///    但 run 已被半截文件污染；
    /// ② 无 flush/sync_all 先于 rename——断电级只保进程崩溃语义；
    /// ③ 无失败清理——`fs::write` 中途失败残留 `.tmp` 垃圾（latest()
    ///    按 json 扩展名过滤不受污染，仅目录卫生问题）。
    /// 唯一临时名（pid+序数+nanos）+ create_new + sync_all + 失败清理
    /// 结构性消除该家族；unix 0o644（workspace 资产非凭据，goals/ziwei/
    /// plugins-wasm 同惯例）。
    fn atomic_write(final_path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
        nemesis_utils::file::write_file_atomic(&final_path.to_string_lossy(), bytes, 0o644)
            .map_err(|e| StoreError::Io(std::io::Error::other(e)))
    }

    /// Move an unparseable file to `{exec}/.corrupt/` so it stops breaking
    /// directory scans. Returns the moved path on success.
    fn quarantine_corrupt(&self, execution_id: &str, cp_path: &Path) -> Option<PathBuf> {
        let corrupt_dir = self.corrupt_dir(execution_id);
        let file_name = cp_path.file_name()?.to_string_lossy().to_string();
        let dest = corrupt_dir.join(file_name);
        match fs::create_dir_all(&corrupt_dir).and_then(|_| fs::rename(cp_path, &dest)) {
            Ok(_) => Some(dest),
            Err(e) => {
                warn!(
                    target: "nemesis_workflow::checkpoint::file_store",
                    execution_id = execution_id,
                    error = %e,
                    "failed to quarantine corrupt checkpoint; removing in place"
                );
                // 韧性删除（fsutil 删除纪律「删除旧文件失败=残留垃圾」类）：
                // 裸单发被瞬时句柄挡住 = 损坏检查点永久残留，每次 load 反复
                // parse 失败+告警；包装内退避重试吸收，耗尽 warn 留痕。
                let _ = nemesis_utils::fsutil::remove_file_resilient(cp_path);
                None
            }
        }
    }
}

/// Reduce an arbitrary ID to a path-safe single component (no slashes, no
/// `..`, no `:`). Anything outside `[A-Za-z0-9_.-]` becomes `_`.
/// 纯点串组件（`.`/`..`/空串）折叠为 `_`：`.` 在白名单内会逐字通过，
/// `..` 作为目录组件即逃出 checkpoints 目录（HTTP handler 直传 URL id
/// 可达，BUG-20261204-010）。
fn sanitize_path_component(id: &str) -> String {
    let sanitized: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.chars().all(|c| c == '.') {
        "_".to_string()
    } else {
        sanitized
    }
}

#[async_trait]
impl CheckpointStore for FileCheckpointStore {
    async fn save(&self, checkpoint: Checkpoint) -> Result<String, StoreError> {
        let id = checkpoint.id.clone();
        let path = self.checkpoint_path(&checkpoint.execution_id, &id);
        let bytes = serde_json::to_vec_pretty(&checkpoint)?;
        Self::atomic_write(&path, &bytes)?;
        Ok(id)
    }

    async fn load(
        &self,
        execution_id: &str,
        checkpoint_id: &str,
    ) -> Result<Checkpoint, StoreError> {
        let path = self.checkpoint_path(execution_id, checkpoint_id);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound {
                    execution_id: execution_id.to_string(),
                    checkpoint_id: checkpoint_id.to_string(),
                });
            }
            Err(e) => return Err(StoreError::Io(e)),
        };
        match serde_json::from_slice::<Checkpoint>(&bytes) {
            Ok(cp) => Ok(cp),
            Err(e) => {
                warn!(
                    target: "nemesis_workflow::checkpoint::file_store",
                    execution_id = execution_id,
                    checkpoint_id = checkpoint_id,
                    error = %e,
                    "corrupt checkpoint file; quarantining"
                );
                // BUG-20261207-003:隔离内含韧性删除,守卫 offload 不堵 worker。
                nemesis_utils::blocking::run_off_worker(|| {
                    self.quarantine_corrupt(execution_id, &path)
                });
                Err(StoreError::Corrupt(format!(
                    "checkpoint {checkpoint_id} for execution {execution_id}: {e}"
                )))
            }
        }
    }

    async fn latest(&self, execution_id: &str) -> Result<Option<Checkpoint>, StoreError> {
        let dir = self.exec_dir(execution_id);
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StoreError::Io(e)),
        };

        // tie-break 用 id 字典序（BUG-20261113-157）：read_dir 枚举序是平台
        // 实现细节（NTFS 字典序 / ext4 哈希序），saved_at 等值时（同毫秒
        // 连续 save，Windows 计时器粒度 ~15.6ms 下现实可发生）保留哪个
        // checkpoint 随平台漂移——恢复目标重启前后不一致。UUID 字典序最大
        // 者胜 = 同内容同盘恒定同结果（确定性优先于「任意选一个」）。
        let mut latest: Option<(Checkpoint, chrono::DateTime<Utc>, String)> = None;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            // Skip the.corrupt subdir and anything without.json extension.
            if path.is_dir() {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }

            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    warn!(
                        target: "nemesis_workflow::checkpoint::file_store",
                        path = %path.display(),
                        error = %e,
                        "failed to read checkpoint file during latest() scan; skipping"
                    );
                    continue;
                }
            };
            let cp: Checkpoint = match serde_json::from_slice(&bytes) {
                Ok(c) => c,
                Err(e) => {
                    warn!(
                        target: "nemesis_workflow::checkpoint::file_store",
                        path = %path.display(),
                        error = %e,
                        "corrupt checkpoint file during latest() scan; quarantining"
                    );
                    // BUG-20261207-003:隔离内含韧性删除,守卫 offload。
                    nemesis_utils::blocking::run_off_worker(|| {
                        self.quarantine_corrupt(execution_id, &path)
                    });
                    continue;
                }
            };
            match &latest {
                None => latest = Some((cp.clone(), cp.saved_at, cp.id.clone())),
                Some((_, ts, tie_id)) => {
                    if cp.saved_at > *ts || (cp.saved_at == *ts && cp.id > *tie_id) {
                        latest = Some((cp.clone(), cp.saved_at, cp.id.clone()));
                    }
                }
            }
        }
        Ok(latest.map(|(cp, _, _)| cp))
    }

    async fn list(&self, execution_id: &str) -> Result<Vec<CheckpointMeta>, StoreError> {
        let dir = self.exec_dir(execution_id);
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(StoreError::Io(e)),
        };

        let mut metas: Vec<CheckpointMeta> = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }

            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let cp: Checkpoint = match serde_json::from_slice(&bytes) {
                Ok(c) => c,
                Err(_) => {
                    // BUG-20261207-003:隔离内含韧性删除,守卫 offload。
                    nemesis_utils::blocking::run_off_worker(|| {
                        self.quarantine_corrupt(execution_id, &path)
                    });
                    continue;
                }
            };
            metas.push(CheckpointMeta::from(&cp));
        }
        // Oldest first (matches InMemoryCheckpointStore semantics).
        // sort_by_key's equal-key order = read_dir enumeration order
        // (platform-dependent); the id secondary key pins it deterministically
        // (BUG-20261113-157: stable sort keeps equal saved_at in id order).
        metas.sort_by(|a, b| a.saved_at.cmp(&b.saved_at).then_with(|| a.id.cmp(&b.id)));
        Ok(metas)
    }

    async fn delete(&self, execution_id: &str, checkpoint_id: &str) -> Result<(), StoreError> {
        let path = self.checkpoint_path(execution_id, checkpoint_id);
        match fs::remove_file(&path) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    async fn list_executions(&self) -> Result<Vec<String>, StoreError> {
        let root = self.checkpoints_dir();
        let entries = match fs::read_dir(&root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(StoreError::Io(e)),
        };

        let mut ids: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            // Skip hidden dirs like.corrupt (which live *under* execution dirs
            // anyway, but defend against future layout changes).
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            ids.push(name);
        }
        ids.sort();
        Ok(ids)
    }
}

/// 终态执行 checkpoint 目录按龄清扫（横扫五轮，2026-11-06）。
///
/// 生产写方：scheduler 每层 hook 与 run/cancel/resume 收尾各存一次
/// checkpoint（`Checkpoint.terminal` 旗标 = 执行状态 ∈ 终态）；`restore_
/// incomplete_executions` 明确跳过 terminal checkpoint——终态执行的
/// checkpoint 目录此后零消费，而 store 的 `delete` API 全仓零生产调用，
/// 目录随完成数单调增长。
///
/// 删除条件（同时满足）：目录内最新 checkpoint（按 `saved_at`）带
/// `terminal=true` 旗标 **且** `saved_at`（缺省回落目录 mtime）早于
/// `max_age`。`terminal=false`（Pending/Running/Waiting——human_review
/// 可挂起任意久）**永不删**，restore 恢复链依赖它。可信清单内无可解析
/// checkpoint（空 / 全部损坏已被隔离进 `.corrupt`）时回落目录 mtime
/// 闸——没有任何可恢复数据可丢，`.corrupt` 隔离件随之清走。内层清单枚举不可信（打开失败/中途
/// Err）= 该目录本轮**不判不删**（fail-closed，BUG-20261223-043——活
/// checkpoint 可能藏在读不出的条目里）。非目录
/// 条目与隐藏目录不碰；扫描期损坏文件只跳过不隔离（清扫面不产生
/// 读之外的写副作用）。删除走 fsutil 韧性包装（尽力而为，残留交
/// 下轮）。返回清除目录数。
pub fn sweep_stale_checkpoint_dirs(root: &Path, max_age: std::time::Duration) -> usize {
    let checkpoints_dir = root.join("checkpoints");
    let Ok(entries) = fs::read_dir(&checkpoints_dir) else {
        return 0;
    };
    sweep_stale_checkpoint_dirs_in(entries, std::time::SystemTime::now(), max_age)
}

/// 上者的条目流注入核（回归锁经故障拼接条目流——BUG-20261223-043：std
/// ReadDir 两平台均无真 OS 确定性中途失败触发形态）。内层清单枚举不可信
/// （打开失败 / 中途 Err）的执行目录**本轮不判不删**（fail-closed）——
/// `terminal=false`（Pending/Running/Waiting）快照可能恰好藏在读不出的
/// 条目里，restore 恢复链依赖它，「永不删」自述优先于清扫收益；下轮
/// 重扫自愈。旧形态读失败/截断落「无可解析 checkpoint」→ 目录 mtime 闸
/// → 活 checkpoint 目录可被误删（本 BUG 破坏面）。
fn sweep_stale_checkpoint_dirs_in(
    entries: impl Iterator<Item = std::io::Result<fs::DirEntry>>,
    now: std::time::SystemTime,
    max_age: std::time::Duration,
) -> usize {
    let mut removed = 0usize;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                warn!(
                    error = %e,
                    "[checkpoint-sweep] checkpoints 根枚举中断——清单可能不全，\
                     按已枚举部分收尾（漏扫目录下轮重扫）"
                );
                break;
            }
        };
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() || name.starts_with('.') {
            continue;
        }
        // 最新 checkpoint：只读扫描 *.json，按 saved_at 取最大；损坏文件
        // 跳过（不隔离——清扫面零写副作用，交 latest()/list() 既有路径处理）。
        let latest = match latest_checkpoint_in(&path) {
            Ok(v) => v,
            Err(e) => {
                warn!(
                    dir = %path.display(),
                    error = %e,
                    "[checkpoint-sweep] 执行目录枚举不可信——本轮跳过该目录 \
                     （terminal=false 快照可能藏在读不出的条目里，永不赌删）"
                );
                continue;
            }
        };
        let expired = match latest {
            Some((cp, saved_at)) => {
                if !cp.terminal {
                    continue;
                }
                stale_anchor(
                    Some(std::time::SystemTime::from(saved_at)),
                    &path,
                    now,
                    max_age,
                )
            }
            // 可信清单下无可解析 checkpoint：回落目录 mtime 闸。
            None => stale_anchor(None, &path, now, max_age),
        };
        if expired && nemesis_utils::fsutil::remove_dir_all_resilient(&path) {
            removed += 1;
        }
    }
    removed
}

/// 执行目录内最新可解析 checkpoint（按 `saved_at`，同刻 tie 按 id 字典序
/// ——BUG-20261113-157 同一不变量）。枚举不可信（打开失败 / 中途 Err）=
/// `Err` 上抛，调用方 fail-closed 跳过该目录（BUG-20261223-043）。
fn latest_checkpoint_in(
    path: &Path,
) -> std::io::Result<Option<(Checkpoint, chrono::DateTime<chrono::Utc>)>> {
    latest_checkpoint_in_entries(fs::read_dir(path)?)
}

/// 上者的条目流注入核。
fn latest_checkpoint_in_entries(
    entries: impl Iterator<Item = std::io::Result<fs::DirEntry>>,
) -> std::io::Result<Option<(Checkpoint, chrono::DateTime<chrono::Utc>)>> {
    let mut latest: Option<(Checkpoint, chrono::DateTime<chrono::Utc>)> = None;
    for file in entries {
        let file = file?;
        let fp = file.path();
        if fp.is_dir() || fp.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&fp) else {
            continue;
        };
        if let Ok(cp) = serde_json::from_slice::<Checkpoint>(&bytes) {
            match &latest {
                None => latest = Some((cp.clone(), cp.saved_at)),
                Some((best, ts)) => {
                    // BUG-20261228-096：saved_at 同刻 tie 用 id 字典序裁决
                    // （157 同一不变量；同文件 latest() 已裁决，本清扫核漏接）。
                    if cp.saved_at > *ts || (cp.saved_at == *ts && cp.id > best.id) {
                        latest = Some((cp.clone(), cp.saved_at));
                    }
                }
            }
        }
    }
    Ok(latest)
}

/// 锚点按龄判定：锚点缺席回落目录 mtime；无锚点或未来时间戳（时钟
/// 偏斜）保守视为新鲜。
fn stale_anchor(
    anchor: Option<std::time::SystemTime>,
    dir: &Path,
    now: std::time::SystemTime,
    max_age: std::time::Duration,
) -> bool {
    let fresh = match anchor {
        Some(t) => now.duration_since(t).ok().map(|age| age < max_age),
        None => dir
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .map(|age| age < max_age),
    };
    !fresh.unwrap_or(true)
}

#[cfg(test)]
mod tests;
