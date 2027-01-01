//! Compaction archiving (B51 root fix · B3): compaction changes from 「lossy」 to 「relocation」.
//!
//! At the compaction boundary (summary adoption, covers advancing), the tool-result
//! originals of the newly covered segment are archived whole under
//! `<workspace>/logs/compaction/<session>/` (one file per tool call) + an
//! append-style `index.md` (per-line: file path + tool and turn + first-line digest).
//! The summary side only carries the 「directory pointer + read-back convention」
//! section (host-side deterministic append, same pattern as the file/command
//! ledger sections); the read-back chain: summary → index.md → per-item files →
//! `read_file`/`grep` reads back the original.
//!
//! Value proposition: chat_log/session_log have always been lossless archives, but the
//! model must find needles in a big jsonl haystack; the archive gives the covered segment's
//! tool results a structured, directly index-addressable landing spot — the summarizer
//! cannot foresee 「which details will matter later」, so archiving guarantees every
//! detail remains individually recoverable.
//!
//! Semantics:
//! - Best-effort: an archive write failure never blocks summary adoption (compaction
//!   is the overflow rescue path; archiving is an enhancement) — failed entries are
//!   skipped individually, and on total failure the summary gets no section (never
//!   carry a pointer it cannot honor).
//! - Spill dedup: tool results already spilled (the projection carries a recorded
//!   locator) do not get bytes rewritten; the index line points directly at the
//!   existing spill file.
//! - No TTL: same retention philosophy as chat_log (lossless archive); spill's
//!   existing TTL cleanup is not extended here — archived files' readers are the
//!   model's read-backs across sessions, and deletion would silently sever that
//!   chain.
//! - Path safety: session keys / call ids are model-influenced strings; path
//!   segments are unified through the [`nemesis_utils::sanitize::sanitize_path_segment`]
//!   authority (same source as spill).

use std::io::Write;
use std::path::{Path, PathBuf};

/// Per-entry description width cap (chars): the index line's 「first-line digest」
/// beyond this is truncated with an ellipsis, so one huge single-line result
/// cannot bloat the index (the index itself must stay model-readable).
const INDEX_DIGEST_CHARS: usize = 80;

/// Archive segment outcome. `entries == 0` = nothing was archived (no tool
/// results in the segment / all writes failed) — the caller must not append
/// a section.
pub struct ArchiveOutcome {
    /// Absolute archive dir for THIS session (`<root>/<sanitized session>`).
    pub dir: PathBuf,
    /// Files (or spill-locator pointers) successfully recorded this round.
    pub entries: usize,
}

/// Archive dir for a session: `<root>/<sanitized session>`.
fn archive_dir(root: &Path, session_key: &str) -> PathBuf {
    root.join(nemesis_utils::sanitize::sanitize_path_segment(session_key))
}

/// Extract an existing spill locator path from a tool result's recorded
/// projection. Returns `Some(path_text)` when the projection carries the
/// spill locator (byte-level contract with [`crate::spill::SPILL_LOCATOR_MARK`];
/// the web tool's 「内容过大」variant also embeds the same mark, so extraction
/// covers both).
fn spill_locator_path(projection: &str) -> Option<String> {
    let start = projection
        .find(crate::spill::SPILL_LOCATOR_MARK)
        .map(|i| i + crate::spill::SPILL_LOCATOR_MARK.len())?;
    let rest = &projection[start..];
    let end = rest.find(crate::spill::SPILL_LOCATOR_PATH_END)?;
    let path = rest[..end].trim();
    (!path.is_empty()).then(|| path.to_string())
}

/// First-line digest of a tool result for the index line, capped at
/// [`INDEX_DIGEST_CHARS`] chars.
fn index_digest(content: &str) -> String {
    let first_line = content.lines().next().unwrap_or("").trim();
    let mut s: String = first_line.chars().take(INDEX_DIGEST_CHARS).collect();
    if first_line.chars().count() > INDEX_DIGEST_CHARS {
        s.push('…');
    }
    s
}

/// Archive the tool-result originals of a covered segment (best-effort).
///
/// - `segment`: the newly covered turns `history[from..to]` (caller-owned
///   slice; `from` rides into file names as the turn anchor).
/// - Writes one file per non-empty tool turn whose original is not already
///   spilled: `<dir>/<stamp>_t<idx>_<sanitized call_id>.txt` — content is the
///   ORIGINAL (history keeps originals; this is the lossless copy).
/// - Appends one index line per recorded entry to `<dir>/index.md`
///   (created with a header on first write).
/// - Spilled turns (projection carries a locator) record an index line
///   pointing at the existing spill file — no byte duplication.
pub fn archive_segment(
    root: &Path,
    session_key: &str,
    stamp: &str,
    segment: &[&crate::types::ConversationTurn],
    from: usize,
) -> ArchiveOutcome {
    let dir = archive_dir(root, session_key);
    let mut entries = 0usize;
    let mut lines = String::new();
    for (i, turn) in segment.iter().enumerate() {
        if turn.role != "tool" {
            continue;
        }
        let call_id = turn
            .tool_call_id
            .clone()
            .unwrap_or_else(|| format!("t{}", from + i));
        let tool = turn.tool_name.clone().unwrap_or_else(|| "tool".to_string());
        let turn_anchor = format!("turn{}", from + i);
        // Spill dedup: recorded locator ⇒ the original already lives in the
        // spill tree; index it, do not rewrite bytes. Extraction failure
        // falls through to a fresh archive copy (honest default = copy).
        let line = if let Some(projection) = turn.tool_result_projection.as_deref()
            && let Some(spill_path) = spill_locator_path(projection)
        {
            Some(format!(
                "- {spill_path} — {tool} @{turn_anchor} — {}\n",
                index_digest(&turn.content)
            ))
        } else if turn.content.is_empty() {
            None
        } else {
            let file_name = format!(
                "{}_t{}_{}.txt",
                nemesis_utils::sanitize::sanitize_path_segment(stamp),
                from + i,
                nemesis_utils::sanitize::sanitize_path_segment(&call_id)
            );
            let path = dir.join(&file_name);
            if write_whole(&path, &turn.content) {
                Some(format!(
                    "- {} — {tool} @{turn_anchor} — {}\n",
                    path.display(),
                    index_digest(&turn.content)
                ))
            } else {
                None
            }
        };
        if let Some(line) = line {
            lines.push_str(&line);
            entries += 1;
        }
    }
    if entries == 0 {
        return ArchiveOutcome { dir, entries: 0 };
    }
    if append_index(&dir, &lines) {
        ArchiveOutcome { dir, entries }
    } else {
        // Index is the addressing layer — without it the per-item files are
        // undiscoverable, so the round counts as failed (no section).
        ArchiveOutcome { dir, entries: 0 }
    }
}

/// Summary-side 「directory pointer + read-back convention」 section (host-side
/// deterministic append; byte-level contract: the heading lives in
/// `nemesis_prompts::COMPACTION_ARCHIVE_HEADING`, and the agent-side strip
/// of model echoes derives its matcher from the same const).
/// `None` when nothing was archived — never a section without an archive.
pub fn render_archive_section(outcome: &ArchiveOutcome) -> Option<String> {
    if outcome.entries == 0 {
        return None;
    }
    Some(format!(
        "{}\n\n本摘要覆盖前的工具结果原文已存档至 {}（本轮 {} 条，逐条索引见同目录 index.md，每行为：文件路径 — 工具与轮次 — 首行摘要）。需要完整原文时，用 read_file/grep 按索引回读对应文件。\n",
        crate::prompt::COMPACTION_ARCHIVE_HEADING,
        outcome.dir.display(),
        outcome.entries
    ))
}

/// Whole-file write with create-dir-all; any failure = `false` (best-effort).
fn write_whole(path: &Path, content: &str) -> bool {
    let dir = match path.parent() {
        Some(d) => d,
        None => return false,
    };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let mut file = match std::fs::File::create(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    file.write_all(content.as_bytes()).is_ok()
}

/// Append lines to `<dir>/index.md`, creating it with the header on first
/// write. Returns `false` on any filesystem failure.
fn append_index(dir: &Path, lines: &str) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let index = dir.join("index.md");
    if !index.exists()
        && write_whole(
            &index,
            "# 压缩档案索引\n\n每行：文件路径 — 工具与轮次 — 首行摘要。按行内路径用 read_file/grep 回读原文。\n\n",
        )
    {
        // First-write races between two concurrent compactions of the same
        // session are impossible in-process (compaction runs on the loop);
        // cross-process duplicates would only double the header — harmless.
    }
    let mut file = match std::fs::OpenOptions::new().append(true).open(&index) {
        Ok(f) => f,
        Err(_) => return false,
    };
    file.write_all(lines.as_bytes()).is_ok()
}

#[cfg(test)]
mod tests;
