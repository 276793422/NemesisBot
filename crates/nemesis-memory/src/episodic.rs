//! Episodic memory store for conversation episodes.
//!
//! An "episode" is a single message within a conversation session.
//! `FileEpisodicStore` persists episodes as JSONL (one JSON object per line)
//! inside a directory organised by session key.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::io::AsyncWriteExt;

// ---------------------------------------------------------------------------
// Episode data type
// ---------------------------------------------------------------------------

/// A single conversation episode (one message in a session).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Episode {
    /// Unique identifier (UUID v4).
    pub id: String,
    /// Session key grouping related episodes together.
    pub session_key: String,
    /// Message role: "user", "assistant", "system", etc.
    pub role: String,
    /// Message content.
    pub content: String,
    /// When this episode was created.
    pub timestamp: DateTime<Local>,
    /// Arbitrary metadata.
    /// BTreeMap：Episode 直接 `serde_json::to_string` 落盘 jsonl，HashMap
    /// 每进程随机种子 → 行内键序随实例漂移（BUG-20261122-045）。
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Free-form tags.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl Episode {
    /// Create a new episode with auto-generated ID and current timestamp.
    pub fn new(session_key: String, role: String, content: String) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            session_key,
            role,
            content,
            timestamp: Local::now(),
            metadata: BTreeMap::new(),
            tags: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Async interface for an episodic memory backend.
#[async_trait]
pub trait EpisodicStore: Send + Sync {
    /// Append an episode to the store.
    async fn append(&self, episode: Episode) -> Result<String, String>;

    /// Retrieve all episodes for a given session, ordered by timestamp.
    async fn get_session(&self, session_key: &str) -> Result<Vec<Episode>, String>;

    /// Get the most recent N episodes for a session.
    async fn get_recent(&self, session_key: &str, limit: usize) -> Result<Vec<Episode>, String>;

    /// Search episodes by text query across all sessions.
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<Episode>, String>;

    /// Delete all episodes for a session. Returns count of deleted episodes.
    async fn delete_session(&self, session_key: &str) -> Result<usize, String>;

    /// Delete a single episode by ID across all sessions. Returns true if found.
    async fn delete_by_id(&self, id: &str) -> Result<bool, String>;

    /// Remove episodes older than the given number of days. Returns count removed.
    async fn cleanup(&self, older_than_days: usize) -> Result<usize, String>;

    /// List known session keys.
    async fn list_sessions(&self) -> Result<Vec<String>, String>;

    /// Return the number of sessions stored.
    async fn session_count(&self) -> Result<usize, String>;

    /// Return the total number of episodes across all sessions.
    async fn episode_count(&self) -> Result<usize, String>;
}

// ---------------------------------------------------------------------------
// FileEpisodicStore
// ---------------------------------------------------------------------------

/// JSONL-backed episodic store. Each session is a separate `.jsonl` file
/// inside the configured `data_dir`.
pub struct FileEpisodicStore {
    data_dir: PathBuf,
    /// 实例级写互斥（BUG-20261130-070 F2）：`append` / `delete_session` /
    /// `delete_by_id` / `cleanup` 全是「读文件快照 → 改 → 整文件重写」
    /// 或追加写，零锁形态下两个并发调用交错 = 删除复活（T1 重写
    /// [B,C] 后 T2 用旧快照重写回 [A,C]，两调用都报成功）/ 追加丢失
    /// （重写快照取在新 episode 落盘前）。必须是 tokio Mutex 而非
    /// parking_lot：方法体内有 `.await`（tokio fs），std/parking_lot
    /// 守卫跨 await 既不 Send 也会阻塞执行线程。`get_session` /
    /// `list_sessions` 只读不锁：重写走 `write_file_atomic`
    /// （temp+rename），并发读到旧或新整文件，无撕裂面。
    io_lock: tokio::sync::Mutex<()>,
}

impl FileEpisodicStore {
    /// Create a new store rooted at `data_dir`. The directory is created
    /// lazily on first write.
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            data_dir: data_dir.as_ref().to_path_buf(),
            io_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Sanitise a session key so it can be used as a file name.
    ///
    /// D-1（复核）：刻意**不迁** `nemesis_utils::sanitize::sanitize_path_segment`
    /// （SAN-05 真相源）——白名单会把本 store 既有文件名里的空格/非 ASCII/`@`
    /// 等字符映射成 `_`，直接迁移 = 已落盘的 `.jsonl` 文件名对不上（记忆数据
    /// 「消失」，比规则分歧严重）。本 9 字符 blacklist 保留面更宽但已稳定运行；
    /// 与真相源统一的前置是带旧名 fallback 的读路径（新名优先、旧名兜底），
    /// 需要时再做。本形态也不在 check-sanitize-discipline.sh 的 grep 覆盖内
    /// （该脚本只守单字符/前缀冒号形态，见其头部注释）。
    ///
    /// 保留设备名补丁（BUG-20261112-087）：9 字符黑名单不覆盖 Windows
    /// 保留设备名——`CON.jsonl` 在 Win32 路径语义里解析成设备，append
    /// 直接失败（该会话从未在 Windows 上落盘成功）。命中即前缀 `_`
    /// 合法化（复用真相源名单 [`nemesis_utils::sanitize::is_windows_reserved_device_base`]）；
    /// Windows 上旧形态本就写不进去，无既有文件失配面。
    fn session_file(&self, session_key: &str) -> PathBuf {
        let safe_name = session_key.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
        let base = safe_name.split('.').next().unwrap_or("");
        let safe_name = if nemesis_utils::sanitize::is_windows_reserved_device_base(base) {
            format!("_{safe_name}")
        } else {
            safe_name
        };
        self.data_dir.join(format!("{safe_name}.jsonl"))
    }

    /// 读会话文件 → (按时间排序的 episodes, 解析失败行留档)。文件不存在 =
    /// 空会话；读取失败（IO 错误）= Err。
    async fn read_session(&self, session_key: &str) -> Result<(Vec<Episode>, Vec<String>), String> {
        let path = self.session_file(session_key);
        if !path.exists() {
            return Ok((Vec::new(), Vec::new()));
        }

        let bytes = fs::read(&path)
            .await
            .map_err(|e| format!("Failed to read session file: {e}"))?;
        // 逐行解码（BUG-20261222-006）：撕裂尾劈中多字节字符只损失该行。
        let (lines, invalid) = nemesis_utils::file::decode_jsonl_lines(&bytes);
        if invalid > 0 {
            tracing::warn!(
                path = %path.display(),
                invalid,
                "[EpisodicStore] session file has non-UTF-8 lines (kept on disk, skipped)"
            );
        }

        let mut episodes = Vec::new();
        let mut kept = Vec::new();
        for line in &lines {
            match serde_json::from_str::<Episode>(line) {
                Ok(ep) => episodes.push(ep),
                // 留档返回（BUG-20261222-005）：重写路径把解析失败行写回磁盘。
                Err(_) => kept.push(line.clone()),
            }
        }
        episodes.sort_by_key(|e| e.timestamp);
        Ok((episodes, kept))
    }

    /// `delete_session` 的无锁内核：供已持 `io_lock` 的调用方
    ///（`delete_by_id` / `cleanup`）内部复用——tokio Mutex 不可重入，
    /// 锁内再锁即死锁。
    async fn delete_session_inner(&self, session_key: &str) -> Result<usize, String> {
        let path = self.session_file(session_key);
        if !path.exists() {
            return Ok(0);
        }

        let (episodes, kept) = self.read_session(session_key).await?;
        let count = episodes.len() + kept.len();

        fs::remove_file(&path)
            .await
            .map_err(|e| format!("Failed to delete session file: {e}"))?;

        Ok(count)
    }
}

#[async_trait]
impl EpisodicStore for FileEpisodicStore {
    async fn append(&self, episode: Episode) -> Result<String, String> {
        // 写互斥（io_lock 文档注释）：追加写与并发重写交错 = 新 episode
        // 被旧快照重写抹掉。
        let _io = self.io_lock.lock().await;
        // Ensure directory exists.
        fs::create_dir_all(&self.data_dir)
            .await
            .map_err(|e| format!("Failed to create episodic dir: {e}"))?;

        let path = self.session_file(&episode.session_key);
        // 撕裂尾修复（BUG-20261222-006）：append 前补齐上次写失败/崩溃留下的
        // 无换行尾巴，否则本条直接拼接其后成同一行、两条逐行解析全丢。
        // 句柄 read+append 并申请（append 句柄在 Windows 上无读权限）。
        let mut file = {
            let mut std_file = std::fs::OpenOptions::new()
                .read(true)
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|e| format!("Failed to open episode file: {e}"))?;
            let _ = nemesis_utils::file::repair_torn_tail(&mut std_file);
            fs::File::from_std(std_file)
        };

        let mut line = serde_json::to_string(&episode)
            .map_err(|e| format!("Failed to serialize episode: {e}"))?;
        line.push('\n');

        file.write_all(line.as_bytes())
            .await
            .map_err(|e| format!("Failed to write episode: {e}"))?;

        file.flush()
            .await
            .map_err(|e| format!("Flush failed: {e}"))?;

        Ok(episode.id)
    }

    async fn get_session(&self, session_key: &str) -> Result<Vec<Episode>, String> {
        self.read_session(session_key)
            .await
            .map(|(episodes, _kept)| episodes)
    }

    async fn delete_session(&self, session_key: &str) -> Result<usize, String> {
        // 写互斥（io_lock 文档注释）：外部入口加锁；cleanup / delete_by_id
        // 的内部复用走 delete_session_inner（tokio Mutex 不可重入，已在
        // 锁内的调用方再锁即死锁）。
        let _io = self.io_lock.lock().await;
        self.delete_session_inner(session_key).await
    }

    async fn delete_by_id(&self, id: &str) -> Result<bool, String> {
        // 写互斥（io_lock 文档注释）：读快照 → 过滤 → 原子重写全程持锁，
        // 并发同族调用交错 = 删除复活（旧快照重写回已删条目）。
        let _io = self.io_lock.lock().await;
        let sessions = self.list_sessions().await?;
        for session_key in &sessions {
            let (episodes, kept) = self.read_session(session_key).await?;
            let mut remaining = Vec::new();
            let mut found = false;
            for ep in &episodes {
                if ep.id == id {
                    found = true;
                } else {
                    remaining.push(ep.clone());
                }
            }
            if found {
                if remaining.is_empty() && kept.is_empty() {
                    // 已持锁：走无锁内核（delete_session 外部入口会重入死锁）。
                    self.delete_session_inner(session_key).await?;
                } else {
                    let path = self.session_file(session_key);
                    let mut out = String::new();
                    // 留档行先行写回（BUG-20261222-005）：改写只作用于解析出的
                    // 条目，解析失败行不因同会话删除从磁盘消失。
                    for line in &kept {
                        out.push_str(line);
                        out.push('\n');
                    }
                    for ep in &remaining {
                        out.push_str(&serde_json::to_string(ep).unwrap_or_default());
                        out.push('\n');
                    }
                    // 原子重写（旧 fs::write 截断原地写，
                    // 崩溃窗口丢整段会话；同族漏修兄弟）。
                    nemesis_utils::file::write_file_atomic(
                        &path.to_string_lossy(),
                        out.as_bytes(),
                        0o644,
                    )
                    .map_err(|e| format!("Failed to rewrite session file: {e}"))?;
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn get_recent(&self, session_key: &str, limit: usize) -> Result<Vec<Episode>, String> {
        let mut episodes = self.get_session(session_key).await?;
        let limit = if limit == 0 { 10 } else { limit };
        if episodes.len() > limit {
            let start = episodes.len() - limit;
            episodes = episodes.split_off(start);
        }
        Ok(episodes)
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<Episode>, String> {
        let limit = if limit == 0 { 20 } else { limit };
        let query_lower = query.to_lowercase();
        let mut results = Vec::new();

        let sessions = self.list_sessions().await?;
        for session_key in &sessions {
            let episodes = self.get_session(session_key).await?;
            for ep in &episodes {
                if ep.content.to_lowercase().contains(&query_lower) {
                    results.push(ep.clone());
                    if results.len() >= limit {
                        return Ok(results);
                    }
                }
            }
        }

        // Also search tags if we haven't hit the limit yet
        if results.len() < limit {
            let mut seen_ids: std::collections::HashSet<String> =
                results.iter().map(|e| e.id.clone()).collect();
            for session_key in &sessions {
                let episodes = self.get_session(session_key).await?;
                for ep in &episodes {
                    if seen_ids.contains(&ep.id) {
                        continue;
                    }
                    if ep
                        .tags
                        .iter()
                        .any(|t| t.to_lowercase().contains(&query_lower))
                    {
                        results.push(ep.clone());
                        seen_ids.insert(ep.id.clone());
                        if results.len() >= limit {
                            return Ok(results);
                        }
                    }
                }
            }
        }

        Ok(results)
    }

    async fn cleanup(&self, older_than_days: usize) -> Result<usize, String> {
        // 写互斥（io_lock 文档注释）：逐会话「读快照 → 过滤 → 重写」全程
        // 持锁，与并发 append / delete_by_id 交错 = 新 episode 被旧快照
        // 抹掉 / 已删条目复活。
        let _io = self.io_lock.lock().await;
        // 上界钳制（R735）：usize→i64 回绕负值 = cutoff 落未来（全删），
        // 巨值 = Duration::days panic；单一真相源 time_bounds::MAX_AGE_DAYS。
        let cutoff = chrono::Local::now()
            - chrono::Duration::days(
                older_than_days.min(nemesis_utils::time_bounds::MAX_AGE_DAYS as usize) as i64,
            );

        let sessions = self.list_sessions().await?;
        let mut total_removed = 0;

        for session_key in &sessions {
            let (episodes, kept) = self.read_session(session_key).await?;
            let mut remaining = Vec::new();
            for ep in &episodes {
                if ep.timestamp > cutoff {
                    remaining.push(ep.clone());
                }
            }

            let removed = episodes.len() - remaining.len();
            if removed > 0 {
                total_removed += removed;
                if remaining.is_empty() && kept.is_empty() {
                    // Delete the whole session file
                    // 已持锁：走无锁内核（delete_session 外部入口会重入死锁）。
                    self.delete_session_inner(session_key).await?;
                } else {
                    // Rewrite the session file with remaining episodes
                    let path = self.session_file(session_key);
                    let mut content = String::new();
                    // 留档行先行写回（BUG-20261222-005，同 delete_by_id）。
                    for line in &kept {
                        content.push_str(line);
                        content.push('\n');
                    }
                    for ep in &remaining {
                        let line = serde_json::to_string(ep)
                            .map_err(|e| format!("Failed to serialize episode: {e}"))?;
                        content.push_str(&line);
                        content.push('\n');
                    }
                    // 原子重写（同 delete_by_id，
                    // 同族漏修兄弟）。
                    nemesis_utils::file::write_file_atomic(
                        &path.to_string_lossy(),
                        content.as_bytes(),
                        0o644,
                    )
                    .map_err(|e| format!("Failed to rewrite session file: {e}"))?;
                }
            }
        }

        Ok(total_removed)
    }

    async fn session_count(&self) -> Result<usize, String> {
        let sessions = self.list_sessions().await?;
        Ok(sessions.len())
    }

    async fn episode_count(&self) -> Result<usize, String> {
        let sessions = self.list_sessions().await?;
        let mut total = 0;
        for session_key in &sessions {
            let episodes = self.get_session(session_key).await?;
            total += episodes.len();
        }
        Ok(total)
    }

    async fn list_sessions(&self) -> Result<Vec<String>, String> {
        if !self.data_dir.exists() {
            return Ok(Vec::new());
        }

        let mut entries = fs::read_dir(&self.data_dir)
            .await
            .map_err(|e| format!("Failed to read episodic dir: {e}"))?;

        let mut sessions = Vec::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| format!("Dir entry error: {e}"))?
        {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                sessions.push(stem.to_string());
            }
        }

        sessions.sort();
        Ok(sessions)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
