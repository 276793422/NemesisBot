//! Cycle store - JSONL persistence for learning cycle records.
//!
//! Each learning cycle produces a summary record that is appended to a JSONL
//! file organized by month: `learning/YYYYMM/YYYYMMDD.jsonl`. Only the summary
//! is stored, not the full skill drafts.
//!
//! Supports:
//! - `read_cycles(since)` - time-filtered reading
//! - `cleanup(max_age_days)` - remove expired files
//! - `load_latest_cycle()` - most recent cycle across all files

use std::path::PathBuf;

use tokio::io::AsyncWriteExt;

use nemesis_types::forge::LearningCycle;

/// A cycle store persists learning cycle summaries to JSONL files
/// organized by month directory.
///
/// Directory structure: `{base_dir}/YYYYMM/YYYYMMDD.jsonl`
pub struct CycleStore {
    base_dir: PathBuf,
}

impl CycleStore {
    /// Create a new cycle store rooted at `forge_dir/learning`.
    pub fn new(forge_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: forge_dir.into().join("learning"),
        }
    }

    /// Create from an explicit base directory (no "learning" suffix).
    pub fn from_base(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
        }
    }

    /// Append a cycle record to today's JSONL file (month-based directory).
    pub async fn append(&self, cycle: &LearningCycle) -> std::io::Result<()> {
        // Parse started_at to determine the date for file naming.
        // started_at 是 pub 自由 String（LearningCycle serde 契约），畸形值
        // 必须整体归一而非逐段防御：旧代码 `get(..10).unwrap_or` 只防了前
        // 10 字节越界/非边界，`[..6]` 在 clean 过短时仍越界 panic（如
        // "---------X" → clean "X" 仅 1 字节），且含 '/' 等字符时
        // join 会建出计划外嵌套目录。现要求 clean 恰为 8 位纯数字
        // （YYYYMMDD，RFC3339 写入链的产物形态），否则回落 19700101——
        // 与 get(..10) 既有 fallback 语义一致。
        let date_str = cycle.started_at.get(..10).unwrap_or("19700101");
        let date_str_clean = date_str.replace('-', "");
        let (month_part, day_part) =
            if date_str_clean.len() == 8 && date_str_clean.bytes().all(|b| b.is_ascii_digit()) {
                (&date_str_clean[..6], date_str_clean.as_str())
            } else {
                ("197001", "19700101")
            };

        let month_dir = self.base_dir.join(month_part);
        tokio::fs::create_dir_all(&month_dir).await?;

        let file_path = month_dir.join(format!("{}.jsonl", day_part));

        // 逐条撕裂尾修复撤除（BUG-20261222-019，chat_log BUG-20261222-012
        // 同判据）：cycle 日文件无锁多写者（gateway learning_engine 循环与
        // CLI forge reflect 跨进程并发 append），补尾的探测+写与他写者
        // write_all 半途不可区分，补出的 `\n` 劈行。崩溃残留尾行由读端
        // 逐行隔离兜底（read_all 走 decode_jsonl_lines，粘行只损失粘住
        // 那条）。
        let mut file = {
            let std_file = std::fs::OpenOptions::new()
                .read(true)
                .create(true)
                .append(true)
                .open(&file_path)?;
            tokio::fs::File::from_std(std_file)
        };

        let mut line = serde_json::to_string(cycle)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        line.push('\n');
        file.write_all(line.as_bytes()).await?;
        // 同 experience_store：write_all 不保证落盘，必须 flush 才满足 read-your-writes。
        file.flush().await?;
        Ok(())
    }

    /// Read all cycle records, optionally filtered by `since` timestamp.
    ///
    /// If `since` is `None`, returns all records. The filtering is done by
    /// checking the filename date (YYYYMMDD.jsonl) against the `since` date.
    pub async fn read_cycles(
        &self,
        since: Option<chrono::DateTime<chrono::Local>>,
    ) -> std::io::Result<Vec<LearningCycle>> {
        let mut results = Vec::new();

        if !self.base_dir.exists() {
            return Ok(results);
        }

        let since_date_str = since.map(|s| s.format("%Y%m%d").to_string());

        // 月份目录与文件枚举先排序再消费（NTFS 字典序 vs
        // ext4 哈希序，read_dir 顺序是平台实现细节）。不排序时返回序列
        // 跨平台不稳定——下游 load_latest_cycle 已自排序（F），但
        // learning_engine 聚合与 CLI 列表直接消费本序列。
        let mut month_names: Vec<String> = Vec::new();
        let mut month_entries = tokio::fs::read_dir(&self.base_dir).await?;
        while let Some(month_entry) = month_entries.next_entry().await? {
            if month_entry.file_type().await?.is_dir() {
                month_names.push(month_entry.file_name().to_string_lossy().to_string());
            }
        }
        month_names.sort();

        for month_name in &month_names {
            let month_path = self.base_dir.join(month_name);
            let mut file_names: Vec<String> = Vec::new();
            let mut file_entries = tokio::fs::read_dir(&month_path).await?;
            while let Some(file_entry) = file_entries.next_entry().await? {
                let name = file_entry.file_name();
                let name_str = name.to_string_lossy().to_string();
                if name_str.ends_with(".jsonl") {
                    file_names.push(name_str);
                }
            }
            file_names.sort();

            for name_str in &file_names {
                // Filter by since date using filename
                if let Some(ref since_str) = since_date_str {
                    let date_part = name_str.trim_end_matches(".jsonl");
                    if date_part < since_str.as_str() {
                        continue; // file is older than since
                    }
                }

                // 逐行解码（BUG-20261222-006）：单月文件撕裂尾只损失该行，
                // 不让一个坏月文件 Err 毒化全部历史读取。
                let raw = tokio::fs::read(month_path.join(name_str)).await?;
                let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
                for line in &lines {
                    if let Ok(cycle) = serde_json::from_str::<LearningCycle>(line) {
                        results.push(cycle);
                    }
                }
            }
        }

        Ok(results)
    }

    /// Read all cycle records from the JSONL files (convenience wrapper).
    pub async fn read_all(&self) -> std::io::Result<Vec<LearningCycle>> {
        self.read_cycles(None).await
    }

    /// Get the latest cycle record across all files.
    pub async fn load_latest_cycle(&self) -> std::io::Result<Option<LearningCycle>> {
        let mut cycles = self.read_cycles(None).await?;
        // read_dir order is unspecified — sort by started_at so `last()` is
        // the genuinely newest cycle (F-: the old code returned an arbitrary
        // one). BUG-20261118-140：started_at 产自 `to_rfc3339()`（带本地
        // offset），裸字符串字典序在混 offset 数据（跨 DST/时区变更后同批
        // 混存）上与真实时刻序不一致——与 pattern.rs/064 同源纪律，解析
        // 后比较；排序键单一真相源 rfc3339_order。
        cycles.sort_by(|a, b| crate::pattern::rfc3339_order(&a.started_at, &b.started_at));
        Ok(cycles.into_iter().last())
    }

    /// Get the latest cycle record (convenience alias).
    pub async fn get_latest(&self) -> std::io::Result<Option<LearningCycle>> {
        self.load_latest_cycle().await
    }

    /// Get the number of stored cycles.
    pub async fn count(&self) -> std::io::Result<usize> {
        let cycles = self.read_all().await?;
        Ok(cycles.len())
    }

    /// Remove cycle files older than `max_age_days`.
    ///
    /// Walks the month-based directory structure and deletes JSONL files
    /// whose filename date is older than the cutoff.
    pub async fn cleanup(&self, max_age_days: i64) -> std::io::Result<usize> {
        // 入口钳制（R735）：负值 cutoff 落未来 = 全删（钳到 0 收敛破坏面），
        // 巨值 Duration::days panic；上界单一真相源 time_bounds::MAX_AGE_DAYS。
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
                    // `?` 硬上浮 = 余下文件全部漏删且 caller 无感知。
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

        Ok(removed)
    }
}

#[cfg(test)]
mod tests;
