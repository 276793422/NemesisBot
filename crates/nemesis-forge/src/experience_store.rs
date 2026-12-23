//! Experience store - JSONL persistence for collected experiences.
//!
//! Provides read/write access to the experience JSONL file used by the
//! reflector for statistical analysis (flat `experiences.jsonl`, plus
//! date-based cleanup).
//!
//! 注：聚合读写面（`AggregatedExperience` / `read_aggregated` /
//! `get_top_patterns` 家族 / 每日限额）2026-10-22 整体移除——全链零生产
//! 调用，是 write-only 死数据（审计 -a）。经验分析消费 `read_all` /
//! `read_recent`。

use std::path::PathBuf;

use tokio::io::AsyncWriteExt;

use crate::types::CollectedExperience;

/// An experience store persisting to the flat `experiences.jsonl` file.
/// `cleanup` additionally sweeps legacy per-month `YYYYMM/YYYYMMDD.jsonl`
/// subdirectories left by the pre-F- date-based layout.
/// 平文件（`experiences.jsonl`）写入互斥（BUG-20261125-004 同族横向修复）：
/// 追加族（collector 持久化 `collector.rs::append_jsonl` + `append`）与
/// 整文件写回族（`cleanup` 平文件修剪 / `clear`）共用。锁是**模块级静态**
/// 而非实例字段——ExperienceStore 各调用点现场新建（forge.rs 反思/清理
/// 周期、forge_tools、CLI），实例锁串不起不同实例；collector 又是另一个
/// 结构体，写同一个文件。RMW 全程持锁：重写读在锁外时，读→写窗内并发
/// append 的行不在快照里，整文件写回即静默丢失采集经验。tokio Mutex
/// （guard Send，临界区含 await）。
pub(crate) static EXPERIENCES_FLAT_WRITE_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

pub struct ExperienceStore {
    base_dir: PathBuf,
}

impl ExperienceStore {
    /// Create a new experience store rooted at the given directory.
    ///
    /// Records live in the flat file `{base_dir}/experiences.jsonl`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: path.into(),
        }
    }

    /// Create an experience store from a forge directory (adds "experiences" subdirectory).
    pub fn from_forge_dir(forge_dir: &std::path::Path) -> Self {
        Self {
            base_dir: forge_dir.join("experiences"),
        }
    }

    /// Append a collected experience (simple mode) to the JSONL file.
    pub async fn append(&self, exp: &CollectedExperience) -> std::io::Result<()> {
        if let Some(parent) = self.base_dir.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::create_dir_all(&self.base_dir).await?;

        let file_path = self.base_dir.join("experiences.jsonl");
        // 与 cleanup 平文件修剪/clear 同锁（见静态锁文档）。
        let _w = EXPERIENCES_FLAT_WRITE_LOCK.lock().await;
        // 撕裂尾修复（BUG-20261222-006）：append 前补齐上次写失败/崩溃留下
        // 的无换行尾巴；句柄 read+append 并申请（append 句柄 Windows 无读权限）。
        let mut file = {
            let mut std_file = std::fs::OpenOptions::new()
                .read(true)
                .create(true)
                .append(true)
                .open(&file_path)?;
            let _ = nemesis_utils::file::repair_torn_tail(&mut std_file);
            tokio::fs::File::from_std(std_file)
        };

        let mut line = serde_json::to_string(exp)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        line.push('\n');
        file.write_all(line.as_bytes()).await?;
        file.flush().await?;
        Ok(())
    }

    /// Remove experience files older than the specified number of days.
    pub async fn cleanup(&self, max_age_days: i64) -> std::io::Result<usize> {
        // 入口钳制（R735）：负值（u64→i64 回绕产物）cutoff 落未来 = 全删，
        // 钳到 0（cutoff=今天，破坏面收敛为「删今日以前」）；巨值钳到
        // time_bounds::MAX_AGE_DAYS 防 Duration::days panic。
        let max_age_days = max_age_days.clamp(0, nemesis_utils::time_bounds::MAX_AGE_DAYS);
        let cutoff = chrono::Local::now() - chrono::Duration::days(max_age_days);
        let cutoff_str = cutoff.format("%Y%m%d").to_string();
        let mut removed = 0usize;

        if !self.base_dir.exists() {
            return Ok(0);
        }

        let mut month_entries = tokio::fs::read_dir(&self.base_dir).await?;
        while let Some(month_entry) = month_entries.next_entry().await? {
            if !month_entry.file_type().await?.is_dir() {
                continue;
            }
            let mut file_entries = tokio::fs::read_dir(month_entry.path()).await?;
            while let Some(file_entry) = file_entries.next_entry().await? {
                let name = file_entry.file_name();
                let name_str = name.to_string_lossy();
                if !name_str.ends_with(".jsonl") {
                    continue;
                }
                // Extract date from filename (YYYYMMDD.jsonl)
                let date_part = name_str.trim_end_matches(".jsonl");
                if date_part < cutoff_str.as_str() {
                    // BUG-20261118-145：单文件删除失败不中断整个 sweep
                    //（Windows AV/索引器瞬时句柄是常态不是异常）。旧代码
                    // `?` 硬上浮 = 本轮余下文件全部漏删，平文件 trim 被
                    // 整体跳过，caller 静默吞 Err——清理永久失效零可观测。
                    // BUG-20261205-071：裸单发删除换 fsutil 韧性包装
                    //（BUG-20261201-128 同族收敛——128 横扫锚 std::fs
                    // 形态漏掉本 tokio::fs 位点）；失败 WARN 由包装
                    // 内部落，逐文件跳过语义不变。
                    if nemesis_utils::fsutil::remove_file_resilient_async(file_entry.path()).await {
                        removed += 1;
                    }
                }
            }
        }

        // Also trim the flat experiences.jsonl by age. The loop above only
        // descends YYYYMM/ subdirs (is_dir gate at the top), so the flat file
        // at base_dir — where the live collector actually writes — was never
        // cleaned and grew unbounded. Trim old CollectedExperience entries by
        // timestamp and atomically rewrite. Unparseable lines (e.g. legacy
        // aggregate pollution from before F-) are dropped during the
        // rewrite. (F-)
        let flat = self.base_dir.join("experiences.jsonl");
        if flat.exists() {
            // RMW 全程持锁（BUG-20261125-004 同族横向修复）：读在锁外时，
            // 读→写窗内 collector/store 并发 append 的行不在快照里，写回
            // 即静默丢失采集经验。
            let _w = EXPERIENCES_FLAT_WRITE_LOCK.lock().await;
            let cutoff_dt = chrono::Local::now() - chrono::Duration::days(max_age_days);
            if let Ok(content) = tokio::fs::read_to_string(&flat).await {
                let total: usize = content.lines().filter(|l| !l.trim().is_empty()).count();
                let mut kept = 0usize;
                let mut new_content = String::new();
                for line in content.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    // Non-JSON lines (legacy aggregate pollution) are dropped.
                    if let Ok(ce) = serde_json::from_str::<CollectedExperience>(line) {
                        let young = chrono::DateTime::parse_from_rfc3339(&ce.experience.timestamp)
                            .map(|t| t.with_timezone(&chrono::Local) >= cutoff_dt)
                            .unwrap_or(true); // unparseable ts → keep (don't lose data)
                        if young {
                            new_content.push_str(line);
                            new_content.push('\n');
                            kept += 1;
                        }
                    }
                }
                // Atomic rewrite (temp + rename) so a crash can't truncate the
                // file.：唯一临时名权威 helper——旧固定
                // `experiences.jsonl.tmp` 与 Collector 对同一活文件的 append
                // 共享目录，双写者同名互踩可产损坏内容被 rename 进活文件；
                // 且旧名被残留垃圾占用时重写被静默吞掉。清理是 best-effort：
                // 失败 warn 不上浮（与整个 cleanup 的容忍姿态一致）。
                if let Err(e) = nemesis_utils::file::write_file_atomic(
                    &flat.to_string_lossy(),
                    new_content.as_bytes(),
                    0o644,
                ) {
                    tracing::warn!(error = %e, "[ExperienceStore] flat trim rewrite failed");
                }
                removed += total.saturating_sub(kept);
            }
        }

        Ok(removed)
    }

    /// Read all experiences from the simple JSONL file (flat format).
    pub async fn read_all(&self) -> std::io::Result<Vec<CollectedExperience>> {
        let file_path = self.base_dir.join("experiences.jsonl");
        if !file_path.exists() {
            return Ok(Vec::new());
        }

        // 逐行解码（BUG-20261222-006）：撕裂尾劈中多字节字符只损失该行，
        // 不整文件 Err 毒化学习分析读取面。
        let raw = tokio::fs::read(&file_path).await?;
        let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
        let mut experiences = Vec::new();
        for line in &lines {
            if let Ok(exp) = serde_json::from_str::<CollectedExperience>(line) {
                experiences.push(exp);
            }
        }
        Ok(experiences)
    }

    /// Read up to the `limit` most-recent experiences from the flat file.
    /// Reads the file once but **parses only the last `limit` lines**, bounding
    /// parse cost regardless of file size. Used by the reflection cycle so a
    /// large (age-bounded) file doesn't make each 6h tick increasingly slow.
    /// (F-)
    pub async fn read_recent(&self, limit: usize) -> std::io::Result<Vec<CollectedExperience>> {
        let file_path = self.base_dir.join("experiences.jsonl");
        if !file_path.exists() {
            return Ok(Vec::new());
        }
        // 逐行解码（BUG-20261222-006，read_all 同款）：撕裂尾只损失自身。
        let raw = tokio::fs::read(&file_path).await?;
        let (decoded, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
        let lines: Vec<&str> = decoded.iter().map(|s| s.as_str()).collect();
        let start = lines.len().saturating_sub(limit.max(1));
        let mut experiences = Vec::new();
        for line in &lines[start..] {
            if let Ok(exp) = serde_json::from_str::<CollectedExperience>(line) {
                experiences.push(exp);
            }
        }
        Ok(experiences)
    }

    /// Count the number of stored experiences (simple format).
    pub async fn count(&self) -> std::io::Result<usize> {
        let exps = self.read_all().await?;
        Ok(exps.len())
    }

    /// Remove all experiences from the store.
    pub async fn clear(&self) -> std::io::Result<()> {
        let file_path = self.base_dir.join("experiences.jsonl");
        // 与 cleanup 写回同锁（BUG-20261125-004 同族横向修复）：否则
        // cleanup 持旧快照 → clear 删文件 → cleanup 写回 = 已清空内容复活。
        let _w = EXPERIENCES_FLAT_WRITE_LOCK.lock().await;
        if file_path.exists() {
            // BUG-20261208-060：瞬时句柄单发删除假失败，走 fsutil 重试内核。
            nemesis_utils::fsutil::remove_file_retry_async(&file_path).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
