//! Tool-result spill storage.
//!
//! Results too large even for the pruned inline form (see `prune.rs` for the
//! smaller tier) are written whole to a session-scoped file under
//! `<home>/logs/spill/…`; the conversation keeps only a bounded preview plus
//! the file locator and a retrieval hint, so the model can `read_file` the
//! spill back with offset/limit or `grep` it when it actually needs the full
//! text. Shape kept minimal: no backend abstraction yet — local std-fs only,
//! per the goal's no-new-dependencies constraint.
//!
//! Path safety: session keys and call ids are model-influenced strings, so
//! they are sanitized to a conservative filename character set BEFORE they
//! become path segments (a `session_key` of `../../etc` must not escape the
//! spill root). Timestamps come from the caller.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Results at or above this many chars spill to disk instead of being kept
/// (pruned) inline. Must be >= `crate::prune::MAX_TOOL_RESULT_INLINE_CHARS`
/// so the two tiers compose: <=8192 inline, 8193..65535 pruned inline,
/// >=65536 spilled (and the spill REPLACES the inline text entirely with a
/// > short preview + locator).
pub const SPILL_THRESHOLD_CHARS: usize = 65_536;

/// Locator path marker (byte-level contract): the spill replacement text embeds
/// the full-text path right after this marker. Consumers (compaction archiving
/// B3 spill dedup) use it to extract the existing spill path — do not change
/// a single character; if changed, the consumer-side extraction must be updated in
/// the same batch.
pub const SPILL_LOCATOR_MARK: &str = "已完整保存到：";

/// Spill replacement text tail marker (used together with [`SPILL_LOCATOR_MARK`]
/// to delimit the path segment: path runs from the marker to the first `。`).
pub const SPILL_LOCATOR_PATH_END: char = '。';

/// Preview budget (chars) kept in-conversation for a spilled result.
const SPILL_PREVIEW_CHARS: usize = 2000;

/// Conservative filename charset for path segments derived from
/// model-influenced ids: ASCII alphanumerics, `-`, `_`, and `.` only when it
/// follows an alphanumeric (so `..`, `./`, `a..` collapse). Everything else
/// collapses to `_`; a segment that sanitizes to empty (or to a dot-form)
/// becomes `_`.
///
/// SAN-05：本函数曾是仓内唯一的白名单消毒器（金标准），已晋升为
/// `nemesis_utils::sanitize::sanitize_path_segment` 单一权威定义；此处保留
/// 薄包装维持模块内调用点与测试不动。
fn sanitize_segment(raw: &str) -> String {
    nemesis_utils::sanitize::sanitize_path_segment(raw)
}

/// Where a spill file lands: `<spill_root>/<sanitized session>/<stamp>_<sanitized call_id>.txt`.
/// Exposed for tests.
fn spill_path(spill_root: &Path, session_key: &str, stamp: &str, call_id: &str) -> PathBuf {
    spill_root.join(sanitize_segment(session_key)).join(format!(
        "{}_{}.txt",
        sanitize_segment(stamp),
        sanitize_segment(call_id)
    ))
}

/// Outcome of trying to spill a result.
pub enum SpillOutcome {
    /// Result below threshold — caller keeps the (pruned) inline form.
    BelowThreshold,
    /// Spill failed (storage error). The caller keeps the ORIGINAL result —
    /// a spill failure must never turn a successful tool call into a lossy
    /// one (best-effort semantics).
    SpillFailed,
    /// Spilled; this is the replacement text for the conversation.
    Spilled(String),
}

/// Full-text spill with bounded preview + locator. `stamp` is the caller's
/// sortable timestamp suffix (e.g. `20260821_153000_123`). `hint_subagent`
/// appends the spawn hint to the locator when the registry has a spawn
/// tool (see `prune::prune_tool_result` for the recomputability caveat —
/// spill text is already projection-recorded regardless).
pub fn spill_tool_result(
    result: &str,
    tool_name: &str,
    spill_root: &Path,
    session_key: &str,
    stamp: &str,
    call_id: &str,
    hint_subagent: bool,
) -> SpillOutcome {
    if result.chars().count() < SPILL_THRESHOLD_CHARS {
        return SpillOutcome::BelowThreshold;
    }
    let path = spill_path(spill_root, session_key, stamp, call_id);
    let dir = match path.parent() {
        Some(d) => d,
        None => return SpillOutcome::SpillFailed,
    };
    if std::fs::create_dir_all(dir).is_err() {
        return SpillOutcome::SpillFailed;
    }
    let mut file = match std::fs::File::create(&path) {
        Ok(f) => f,
        Err(_) => return SpillOutcome::SpillFailed,
    };
    if file.write_all(result.as_bytes()).is_err() {
        // Remove the partial file so the locator never points at a truncated
        // spill; the caller falls back to the pruned inline form.
        // BUG-20261207-001：写败清理改单次删除——本 fn 在 async agent loop
        // 上直跑，不能走含 thread::sleep 退避的韧性删除；孤儿半截件无读者，
        // TTL 清扫兜底。
        let _ = std::fs::remove_file(&path);
        return SpillOutcome::SpillFailed;
    }
    // S29（2026-12-18）：预览是前缀截断——结果若带 #46 untrusted 包裹
    // （web_fetch/web_search/cluster_rpc/mcp_*，dispatch 尾包裹先于本闸），
    // 开标签在预览内、闭合标签在被截掉的尾部；不补闭合则下方定位符与
    // 其后的对话在标记语义上都落进未闭合的外部数据区。非包裹结果
    // （本闸绝大多数输入）零字节变化（Borrowed 直返）。
    let preview_raw: String = result.chars().take(SPILL_PREVIEW_CHARS).collect();
    let preview =
        crate::r#loop::chat_guard::close_untrusted_on_prefix_truncation(result, &preview_raw);
    let total = result.chars().count();
    let hint = if hint_subagent {
        crate::prune::SUBAGENT_HINT_SUFFIX
    } else {
        ""
    };
    SpillOutcome::Spilled(format!(
        "{preview}\n[输出过大（{} 字符）{}{}。可用 read_file 工具按 offset/limit 分段读取该文件，或用 grep 工具在其中检索关键词。{}]\n（工具：{}）",
        total,
        SPILL_LOCATOR_MARK,
        path.display(),
        hint,
        tool_name
    ))
}

/// 工具主动存档——**无条件**整体落盘，返回文件路径。
///
/// 与 [`spill_tool_result`] 的 ≥64KB 自动闸不同：run_checks 的回灌是聚焦后
/// 的错误摘录，全量输出无论大小都要有处可查（read_file/grep 可检索），所以
/// 由工具自己调用本函数存档。路径净化/布局与 spill 完全一致（同一
/// `cleanup_expired` 按 mtime 兜底清扫，无新增保留策略）。失败时返回
/// Err——调用方在回灌里诚实注明「全量未存档」，聚焦部分照常可用。
pub fn save_tool_output(
    content: &str,
    spill_root: &Path,
    session_key: &str,
    stamp: &str,
    call_id: &str,
) -> Result<PathBuf, String> {
    let path = spill_path(spill_root, session_key, stamp, call_id);
    // owned 化——后续 path 被 `let mut` 接管改名重试，dir 不再借它。
    let dir = path
        .parent()
        .ok_or_else(|| "spill path has no parent".to_string())?
        .to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| format!("create spill dir failed: {e}"))?;
    // BUG-20261124-002：并行工具批内多个 web_fetch 同 host 同毫秒完成 →
    // `{stamp}_web_fetch_{host}.txt` 同名，`File::create` 截断**覆盖**先
    // 写者内容 → 先写者回灌消息里的 locator 指向被换掉的文件，读回串台
    // 且零报错（web.rs 的 call_id=`web_fetch_{host}` 不含调用唯一成分，
    // 与 `spill_tool_result` 用 tool_use id 的自动 spill 路径不同）。
    // `create_new` 原子防覆盖（存在即失败，TOCTOU 免疫），AlreadyExists
    // 递增 `_N` 后缀重试，返回**实际**路径——回灌端用返回值指路，读回
    // 端天然一致。
    let original_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let stem = original_name
        .strip_suffix(".txt")
        .unwrap_or(&original_name)
        .to_string();
    let mut path = path;
    for attempt in 0..100u32 {
        if attempt > 0 {
            path = dir.join(format!("{stem}_{attempt}.txt"));
        }
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
        {
            Ok(mut file) => {
                return file
                    .write_all(content.as_bytes())
                    .map(|_| path.clone())
                    .map_err(|e| {
                        // 半截残件比覆盖更糟（locator 指向截断文件）——对齐
                        // `spill_tool_result` 的写败清理语义。
                        // BUG-20261207-001：单次删除，异步上下文不走
                        // thread::sleep 退避；TTL 清扫兜底。
                        let _ = std::fs::remove_file(&path);
                        format!("write spill failed: {e}")
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create spill failed: {e}")),
        }
    }
    Err("spill name collision persisted after 100 attempts".to_string())
}

/// retention cleanup: delete spill files older than `retention_days`
/// (by file mtime), then remove session dirs that became empty (and the
/// spill root itself if it became empty). Returns the number of files
/// deleted. Failures on individual files/dirs WARN but never abort the sweep
/// — cleanup is housekeeping, not a correctness path. `retention_days == 0`
/// is the caller's "disabled" flag (returns 0 without touching the tree).
///
/// 删除走 fsutil 韧性包装（BUG-20261201-128）：Windows AV/索引器瞬时句柄
/// 单发必败是常态，退避重试吸收；持续失败（readonly 等）重试耗尽后 WARN
/// 留痕，残留交下一拍清扫。
pub fn cleanup_expired(spill_root: &Path, retention_days: u64) -> usize {
    if retention_days == 0 {
        return 0;
    }
    // 受检换算——typed config 字段 spill_retention_days
    // 是无上限 i64，手写巨值会让 `days * 86400` 溢出（debug panic /
    // release 回绕可构造出秒级小值 → cutoff 变「现在」 → 新鲜 spill 文件
    // 被误判过期全删）。两级受检：saturating_mul 封顶乘积 + checked_sub
    // 防 `SystemTime - Duration` 自身溢出——None = cutoff 早于可表示时间
    // 下界 = 无文件可判过期 = 巨值 retention 语义正确落「什么都不删」。
    let Some(cutoff) = std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(
        retention_days.saturating_mul(24 * 3600),
    )) else {
        return 0;
    };
    cleanup_expired_at(spill_root, cutoff)
}

/// 单根清扫（cutoff 已换算）：`<root>/<session>/*.txt` 一层会话目录 +
/// 游散文件，链接 fail-closed（035），韧性删除（128）。[`cleanup_expired`]
/// 与会话 home 清扫共用内核。
fn cleanup_expired_at(spill_dir: &Path, cutoff: std::time::SystemTime) -> usize {
    let mut deleted = 0usize;

    let sessions = match std::fs::read_dir(spill_dir) {
        Ok(rd) => rd,
        Err(_) => return 0, // no root / unreadable — nothing to clean
    };
    for entry in sessions.flatten() {
        let path = entry.path();
        // BUG-20261204-035：链接条目整条跳过——session 级 junction 过
        // is_dir()（跟随）后内层 mtime 判过期曾删界外文件，还会 remove_dir
        // 链接本体；file_type() 不穿越链接，读不到按链接 fail-closed。
        if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
            continue;
        }
        if path.is_dir() {
            let mut dir_empty = true;
            if let Ok(files) = std::fs::read_dir(&path) {
                for f in files.flatten() {
                    let fp = f.path();
                    // BUG-20261204-035：内层文件链接同跳（fs 删除臂跟随语义
                    // 与条目级闸同源）。
                    if f.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                        dir_empty = false; // 未知形态——保守视为非空，不动
                        continue;
                    }
                    if fp.is_dir() {
                        dir_empty = false; // unexpected nesting — leave it alone
                        continue;
                    }
                    let expired = f
                        .metadata()
                        .and_then(|m| m.modified())
                        .map(|mt| mt < cutoff)
                        .unwrap_or(false);
                    if expired {
                        // BUG-20261201-128：裸 remove 对 Windows AV/索引器
                        // 瞬时句柄单发必败（同文件写败清理臂 96/170 行已用
                        // 韧性包装，清扫臂漏收编）——fsutil 清理类变体退避
                        // 重试吸收瞬态（NotFound 视成功），耗尽内部 warn
                        // 留痕；残留交下一拍清扫，housekeeping 语义不变。
                        if nemesis_utils::fsutil::remove_file_resilient(&fp) {
                            deleted += 1;
                        } else {
                            dir_empty = false; // file survived — dir not empty
                        }
                    } else {
                        dir_empty = false; // fresh file kept
                    }
                }
            }
            // BUG-20261201-128 同款：rmdir 语义（非空即败竞态护栏）重试
            // 变体——瞬时句柄吸收；非空/持续失败仍 Err，由本侧 warn 留痕
            // （remove_dir_retry 是 caller-report 变体，耗尽无终态 warn）。
            if dir_empty && let Err(e) = nemesis_utils::fsutil::remove_dir_retry(&path) {
                tracing::warn!(
                    "[Spill] retention cleanup failed to remove dir '{}': {}",
                    path.display(),
                    e
                );
            }
        } else if path.is_file() {
            // A stray file directly under the root (not expected from
            // spill_tool_result, but sweep it under the same rule).
            let expired = entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|mt| mt < cutoff)
                .unwrap_or(false);
            if expired && nemesis_utils::fsutil::remove_file_resilient(&path) {
                deleted += 1;
            }
        }
    }
    deleted
}

/// 会话 home 树下的全部 `home/spill` 目录（BUG-20261213-041 清理面单点）。
/// 树形态（session_home v3 类型感知）：`agents/<kind>/<id>/home/spill` +
/// 存量绑定扁平 `agents/<id>/home/spill` 两种——固定两层游走，链接
/// fail-closed（035 同款：条目读不到类型按链接跳过）。写入侧解析单点 =
/// `session_home::resolve_session_home(...).join("spill")`（tool_batch）；
/// 本函数是**聚合侧**（清扫/状态卡跨会话枚举），不逐键解析、按形态
/// 直扫——两形态枚举与 resolve 的类型感知输出一致（chat/heartbeat 等
/// typed 目录 + 扁平存量）。
pub fn session_home_spill_dirs(workspace: &Path) -> Vec<PathBuf> {
    let agents = nemesis_path::resolve_agents_root_in_workspace(workspace);
    let mut out = Vec::new();
    let Ok(top) = std::fs::read_dir(&agents) else {
        return out;
    };
    for a in top.flatten() {
        // 链接 fail-closed：不穿越（035 同款）
        if a.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
            continue;
        }
        let a_path = a.path();
        if !a_path.is_dir() {
            continue;
        }
        // 扁平存量形态：agents/<id>/home/spill
        let flat = a_path.join(nemesis_path::HOME_SEGMENT).join("spill");
        if flat.is_dir() {
            out.push(flat);
        }
        // typed 形态：agents/<kind>/<id>/home/spill（再降一层）
        let Ok(kids) = std::fs::read_dir(&a_path) else {
            continue;
        };
        for k in kids.flatten() {
            if k.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            let k_path = k.path();
            if !k_path.is_dir() {
                continue;
            }
            let typed = k_path.join(nemesis_path::HOME_SEGMENT).join("spill");
            if typed.is_dir() {
                out.push(typed);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 全面清扫（BUG-20261213-041）：loop 级平面位 `logs/spill` + 会话 home
/// 树下全部 `home/spill`。spill 写入位 2026-12-01 批次 2 迁会话 home
/// （tool_batch 归属解析优先 `home/spill/`），清理面（retention 启动清扫
/// /每夜清扫/Dashboard spill_cleanup）此前仍只扫平面位——会话 home spill
/// 零清理路径 = 无界增长家族新位点（154/005/001 同族）。
pub fn cleanup_expired_all(workspace: &Path, spill_root: &Path, retention_days: u64) -> usize {
    if retention_days == 0 {
        return 0;
    }
    let Some(cutoff) = std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(
        retention_days.saturating_mul(24 * 3600),
    )) else {
        return 0;
    };
    let mut deleted = cleanup_expired_at(spill_root, cutoff);
    for dir in session_home_spill_dirs(workspace) {
        deleted += cleanup_expired_at(&dir, cutoff);
    }
    deleted
}

/// (Logs Dashboard spill 卡): read-only spill state — file count, total
/// bytes, and the OLDEST file's mtime (RFC3339). A missing/unreadable root
/// yields the all-zero status (the tree simply doesn't exist yet).
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct SpillStatus {
    pub files: usize,
    pub bytes: u64,
    /// RFC3339 mtime of the oldest spill file; `None` when the tree is empty.
    pub oldest: Option<String>,
}

/// Sweep the spill tree (root → session dirs → files) and aggregate. Nested
/// dirs deeper than one session level are unexpected but counted anyway —
/// this is a status view, not an invariant check.
pub fn status(root: &Path) -> SpillStatus {
    let mut st = SpillStatus::default();
    let mut oldest: Option<std::time::SystemTime> = None;

    fn visit_dir(dir: &Path, st: &mut SpillStatus, oldest: &mut Option<std::time::SystemTime>) {
        let entries = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // 链接条目不跟进（BUG-20261110-059 同族）：Path::is_dir() 跟随
            // 链接，spill 目录内链接环下无限递归栈溢出。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if path.is_dir() {
                visit_dir(&path, st, oldest);
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            st.files += 1;
            st.bytes += meta.len();
            if let Ok(mt) = meta.modified()
                && oldest.is_none_or(|o| mt < o)
            {
                *oldest = Some(mt);
            }
        }
    }

    visit_dir(root, &mut st, &mut oldest);
    st.oldest = oldest.map(|t| chrono::DateTime::<chrono::Local>::from(t).to_rfc3339());
    st
}

#[cfg(test)]
mod tests;

// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;
