//! Conversation memory: manages context window sizing and message summarization.
//!
//! Two memory systems:
//! - `ConversationMemory`: in-memory LLM context window with token-based truncation.
//! - `MemoryStore`: file-based persistent memory (MEMORY.md + daily notes).

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::types::ConversationTurn;

/// Configuration for conversation memory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    /// Maximum estimated token count before truncation is applied.
    pub max_tokens: usize,
    /// Number of tokens to keep after summarization (the most recent ones).
    pub keep_tokens: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            max_tokens: 32000,
            keep_tokens: 16000,
        }
    }
}

/// Manages conversation context window with token-based truncation.
pub struct ConversationMemory {
    /// Stored conversation turns.
    turns: Vec<ConversationTurn>,
    /// Memory configuration.
    config: MemoryConfig,
}

impl ConversationMemory {
    /// Create a new conversation memory with the given configuration.
    pub fn new(config: MemoryConfig) -> Self {
        Self {
            turns: Vec::new(),
            config,
        }
    }

    /// Create memory with default configuration.
    pub fn with_defaults() -> Self {
        Self::new(MemoryConfig::default())
    }

    /// Add a conversation turn to memory.
    pub fn add(&mut self, turn: ConversationTurn) {
        self.turns.push(turn);
        self.check_truncation();
    }

    /// Get the current conversation context as a list of turns.
    pub fn get_context(&self) -> &[ConversationTurn] {
        &self.turns
    }

    /// Get the total estimated token count for all stored turns.
    pub fn estimated_tokens(&self) -> usize {
        self.turns.iter().map(|t| estimate_tokens(&t.content)).sum()
    }

    /// Truncate old messages to bring the context within limits.
    ///
    /// Returns the number of turns that were removed.
    pub fn summarize(&mut self) -> usize {
        let original_len = self.turns.len();
        if original_len == 0 {
            return 0;
        }

        let target_tokens = self.config.keep_tokens;

        // Walk from the end backwards, accumulating tokens until we exceed target.
        let mut accumulated = 0usize;
        let mut keep_from = self.turns.len();
        for (i, turn) in self.turns.iter().enumerate().rev() {
            accumulated += estimate_tokens(&turn.content);
            if accumulated >= target_tokens {
                keep_from = i;
                break;
            }
        }

        // Always keep at least the first turn (system prompt).
        keep_from = keep_from.max(1);

        let removed = keep_from - 1;
        if removed > 0 {
            debug!(
                "Summarizing: removing {} old turns, keeping {}",
                removed,
                self.turns.len() - keep_from
            );
            // Keep turns from keep_from onward, plus turn 0 (system).
            let system = self.turns.first().cloned();
            let remaining: Vec<ConversationTurn> = self.turns.drain(keep_from..).collect();
            self.turns.truncate(1);
            self.turns.extend(remaining);
            // Edge case: if we didn't have a system prompt, don't keep an empty slot.
            if system.is_none() && self.turns.first().is_some_and(|t| t.role != "system") {
                // no-op
            }
        }

        original_len - self.turns.len()
    }

    /// Search turns by keyword match (case-insensitive).
    ///
    /// Returns all turns whose content contains the given keyword.
    pub fn search(&self, keyword: &str) -> Vec<&ConversationTurn> {
        let keyword_lower = keyword.to_lowercase();
        self.turns
            .iter()
            .filter(|t| t.content.to_lowercase().contains(&keyword_lower))
            .collect()
    }

    /// Returns the number of stored turns.
    pub fn len(&self) -> usize {
        self.turns.len()
    }

    /// Returns true if there are no stored turns.
    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Check if truncation is needed and apply it.
    fn check_truncation(&mut self) {
        if self.estimated_tokens() > self.config.max_tokens {
            self.summarize();
        }
    }
}

/// Estimate the token count for a string——委托
/// [`crate::session::estimate_tokens`] 单一真相源（五桶折算+密集补收，
/// 2026-11-09 收编：此前是 chars×2/5 独立副本，公式换代会与本体的
/// 双真相源漂移）。
fn estimate_tokens(text: &str) -> usize {
    crate::session::estimate_tokens(text)
}

// ---------------------------------------------------------------------------
// File-based persistent memory store (matches Go MemoryStore)
// ---------------------------------------------------------------------------

/// File-based persistent memory store.
///
/// - Long-term memory: `memory/MEMORY.md`
/// - Daily notes: `memory/YYYYMM/YYYYMMDD.md`
///
/// 写串行锁（横扫六期记档）：本结构当前无生产接线（仅测试
/// 保活；生产记忆写走 nemesis-memory 的 jsonl append 链），但
/// append_today 是读→拼接→写的 RMW——一旦接线，主 loop/项目 loop/集群
/// B 端并发调 memory 工具即互相丢笔记。锁取在写函数内，未来接线者
/// 结构性安全。
static MEMORY_FILE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 记忆注入面读取帽（BUG-20261229-007 整读族）：MEMORY.md/今日笔记是
/// memory_store 可写面且经 get_memory_context 每轮注入，1 MiB 与
/// pipe_cap 家族帽/lint 帽同值；截尾保头 + 文末诚实标记。**RMW 读腿
/// read_daily_note_leg 刻意不封顶**（截尾读+拼接回写 = 笔记尾部销毁）。
const MEMORY_READ_CAP: usize = 1024 * 1024;

pub struct MemoryStore {
    #[allow(dead_code)] // Reserved for future workspace-relative operations
    workspace: PathBuf,
    memory_dir: PathBuf,
    memory_file: PathBuf,
}

impl MemoryStore {
    /// Create a new MemoryStore for the given workspace.
    ///
    /// Ensures the `memory/` directory exists.
    pub fn new(workspace: &str) -> Self {
        let workspace = PathBuf::from(workspace);
        let memory_dir = workspace.join("memory");
        let memory_file = memory_dir.join("MEMORY.md");

        // Ensure memory directory exists.
        let _ = fs::create_dir_all(&memory_dir);

        info!(
            "[MemoryStore] Initialized, memory_dir={}",
            memory_dir.display()
        );

        Self {
            workspace,
            memory_dir,
            memory_file,
        }
    }

    /// Return the path to today's daily note file (`memory/YYYYMM/YYYYMMDD.md`).
    fn today_file(&self) -> PathBuf {
        let today = Local::now().format("%Y%m%d").to_string(); // YYYYMMDD
        let month_dir = &today[..6]; // YYYYMM
        self.memory_dir
            .join(month_dir)
            .join(format!("{}.md", today))
    }

    /// Read the long-term memory file (`MEMORY.md`).
    ///
    /// Returns an empty string if the file does not exist.
    ///
    /// BUG-20261125-079：NotFound（尚未建文件）是合法空串；其他读错误
    /// （Windows AV/索引器瞬时句柄、权限、盘错误——项目文档明示瞬时句柄
    /// 是常态）不能与「没有记忆」无痕混淆——WARN 留痕后仍空串返回（行为
    /// 兼容，可观测性补齐：记忆静默消失至少能在日志里定性）。
    ///
    /// BUG-20261229-007：整读族封顶（截尾保头 + 文末诚实标记）——MEMORY.md
    /// 经 memory_store 可写且本函数供 get_memory_context 每轮注入。
    pub fn read_long_term(&self) -> String {
        match nemesis_utils::fsutil::read_text_capped(&self.memory_file, MEMORY_READ_CAP) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                warn!(
                    "[MemoryStore] MEMORY.md 读取失败（按空记忆降级）: {} ({})",
                    self.memory_file.display(),
                    e
                );
                String::new()
            }
        }
    }

    /// Write content to the long-term memory file.
    ///
    /// 原子落盘走 `write_file_atomic`（BUG-20261114-022）：MEMORY.md 是
    /// 用户长期记忆，直写撕裂 = 记忆正文截断丢失。helper 自带
    /// mkdir/唯一临时名/sync_all 先于 rename/失败清理。
    pub fn write_long_term(&self, content: &str) -> std::io::Result<()> {
        debug!(
            "[MemoryStore] Writing long-term memory, {} bytes",
            content.len()
        );
        let _g = MEMORY_FILE_WRITE_LOCK
            .lock()
            .map_err(|_| std::io::Error::other("memory file write lock poisoned"))?;
        nemesis_utils::write_file_atomic(
            &self.memory_file.to_string_lossy(),
            content.as_bytes(),
            0o600,
        )
        .map_err(std::io::Error::other)
    }

    /// Read today's daily note.
    ///
    /// Returns an empty string if the file does not exist.
    ///
    /// 同 `read_long_term`（BUG-20261125-079）：非 NotFound 读错误 WARN
    /// 留痕，不与「今天没写过」无痕混淆。
    ///
    /// BUG-20261229-007：整读族封顶（同 read_long_term——LLM 可写面）。
    pub fn read_today(&self) -> String {
        let path = self.today_file();
        match nemesis_utils::fsutil::read_text_capped(&path, MEMORY_READ_CAP) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                warn!(
                    "[MemoryStore] 今日笔记读取失败（按空降级）: {} ({})",
                    path.display(),
                    e
                );
                String::new()
            }
        }
    }

    /// Append content to today's daily note.
    ///
    /// If the file does not exist yet, it is created with a date header.
    pub fn append_today(&self, content: &str) -> std::io::Result<()> {
        debug!(
            "[MemoryStore] Appending to today's daily note, {} bytes",
            content.len()
        );
        let path = self.today_file();

        // Ensure month directory exists.
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        // 读→拼接→写全程持锁（RMW：并发 append 各读同一基线会互丢笔记）。
        // 落盘走 `write_file_atomic`（BUG-20261114-022）：直写撕裂 = 当日
        // 笔记整体截断；同锁内读旧-写新，原子替换不影响 RMW 语义。
        let _g = MEMORY_FILE_WRITE_LOCK
            .lock()
            .map_err(|_| std::io::Error::other("memory file write lock poisoned"))?;
        let existing = Self::read_daily_note_leg(&path)?;

        let new_content = if existing.is_empty() {
            format!("# {}\n\n{}", Local::now().format("%Y-%m-%d"), content)
        } else {
            format!("{}\n{}", existing, content)
        };

        nemesis_utils::write_file_atomic(&path.to_string_lossy(), new_content.as_bytes(), 0o600)
            .map_err(std::io::Error::other)
    }

    /// RMW 读腿（BUG-20261122-046）：NotFound = 文件不存在 = 合法首写
    /// （空默认走建头分支）；**其他读失败诚实上抛**——按空默认会误走建头
    /// 分支，`write_file_atomic` 整文件替换 = 当日已有笔记静默清空
    /// （Windows AV/索引器瞬时句柄是常态，读失败与写成功之间存在真实窗口）。
    ///
    /// BUG-20261229-007 刻意**不封顶**：本函数是 append 的 RMW 读腿——
    /// 截尾读 + 拼接回写会把当日笔记尾部静默销毁（比无帽读更糟）。
    /// 帽只上注入消费面（read_long_term/read_today/get_recent_daily_notes）。
    fn read_daily_note_leg(path: &Path) -> std::io::Result<String> {
        match fs::read_to_string(path) {
            Ok(s) => Ok(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e),
        }
    }

    /// Return daily notes from the last `days` days, joined with `---`.
    pub fn get_recent_daily_notes(&self, days: usize) -> String {
        let mut notes = Vec::new();
        let today = Local::now().date_naive();

        for i in 0..days {
            let date = today - chrono::Duration::days(i as i64);
            let date_str = date.format("%Y%m%d").to_string();
            let month_dir = &date_str[..6];
            let path = self
                .memory_dir
                .join(month_dir)
                .join(format!("{}.md", date_str));

            // BUG-20261229-007：整读族封顶（注入消费面，同 read_long_term）。
            if let Ok(data) = nemesis_utils::fsutil::read_text_capped(&path, MEMORY_READ_CAP) {
                notes.push(data);
            }
        }

        notes.join("\n\n---\n\n")
    }

    /// Return formatted memory context suitable for injection into the agent prompt.
    ///
    /// Includes long-term memory and recent daily notes (last 3 days).
    pub fn get_memory_context(&self) -> String {
        let mut parts = Vec::new();

        let long_term = self.read_long_term();
        if !long_term.is_empty() {
            parts.push(format!("## Long-term Memory\n\n{}", long_term));
        }

        let recent_notes = self.get_recent_daily_notes(3);
        if !recent_notes.is_empty() {
            parts.push(format!("## Recent Daily Notes\n\n{}", recent_notes));
        }

        if parts.is_empty() {
            return String::new();
        }

        format!("# Memory\n\n{}", parts.join("\n\n---\n\n"))
    }

    /// Return the memory directory path.
    pub fn memory_dir(&self) -> &Path {
        &self.memory_dir
    }

    /// Return the long-term memory file path.
    pub fn memory_file(&self) -> &Path {
        &self.memory_file
    }
}

#[cfg(test)]
mod tests;

// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;
