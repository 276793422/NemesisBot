//! Request-replay projection ledger + byte-exact verification (/ ②).
//!
//! 's acceptance: "session_log 可重放出与 request_log 逐字节一致的请求序列".
//! Before this module the only cross-check was [`check_request_log_consistency`]
//! (role-subsequence, no bodies). The gap: every LLM request's message list is a
//! PROJECTION of the persisted history — `build_messages_with_memory` folds the
//! summary cache, repairs tool pairs, and injects transient messages (the merged
//! `<system-reminder>` context digest, grace/degenerate/repetition nudges, the
//! voice-playback suffix) that are NEVER persisted. Replaying from the session
//! store alone cannot reproduce those bytes.
//!
//! This module closes the gap with a projection ledger: at request time the
//! agent loop records, per LLM round, every non-persisted injection (exact
//! content + final-vec position) plus the summary-cache state as-of that round.
//! Replaying = persisted history (session store) → the SAME deterministic fold
//! (`project_history_for_request`) → re-apply the recorded injections → compare
//! byte-exact against the request_logger's raw.json `body.messages`.
//!
//! Honest boundaries (documented, by design):
//! - **Trimmed history**: `SessionStore::set_history` trims to
//!   `MAX_STORED_MESSAGES`; if the messages a round needed were dropped,
//!   byte-exact replay is impossible → rebuild reports `Unavailable` (never
//!   fabricates).
//! - **Ledger absent** (sessions predating this feature, or boundary-logging
//!   exempt turns — cron/heartbeat, same gate as boundary events): replay
//!   degrades EXPLICITLY to the role-subsequence anchor.
//! - **Scope**: the MAIN request path only (the LlmRequest observer event that
//!   feeds `NN.AI.Request.raw.json`). Aux summary sub-requests (compaction /
//!   branch summaries) have their own logging and are out of scope.
//! - steer messages are persisted into the instance history when claimed (see
//!   the claim site in `run_llm_loop`) — they are NOT transient, so they need
//!   no ledger entry.
//!
//! [`check_request_log_consistency`]: crate::request_logger:check_request_log_consistency

use chrono::Local;
use nemesis_path::default_path_manager;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use crate::r#loop::LlmMessage;
use crate::session::SessionStore;
use crate::types::ConversationTurn;

/// Ledger source tag: the merged time/env + skills + instructions + memory
/// `<system-reminder>` injected by `build_messages_with_memory`.
pub const INJECTION_CONTEXT_DIGEST: &str = "context_digest";
/// Ledger source tag (2026-12-13 稳定上下文前置批): the stable front block —
/// independent 2nd system message (env/extra_dirs/VM note/file refs/untrusted
/// declaration + skills catalog dedup + dev_env + instruction chain +
/// TIANGONG + workflow_edit + tier + Runtime Policy 三行 + Pro paste_data),
/// rebuilt every request and never persisted.
pub const INJECTION_STABLE_CONTEXT: &str = "stable_context";
/// Ledger source tag (2026-12-13 稳定上下文前置批): the Branch Context
/// independent message (session sidecar meta `branch_summary`; role =
/// snapshot_role, no frame wrapper), rebuilt every request and never persisted.
pub const INJECTION_BRANCH_CONTEXT: &str = "branch_context";
/// Ledger source tag (2026-12-14 缓存命中修复 F1): the trailing time/env
/// snapshot message — `# Current Time / Environment snapshot` rendered fresh
/// every request and appended at the END of the message vec (after the latest
/// user turn), never persisted. Kept out of the context digest so the digest
/// prefix stays stable within a minute (F1 拆分：时间节翻动不再拖断 digest
/// 之前的历史前缀缓存)。
pub const INJECTION_TIME_SNAPSHOT: &str = "time_snapshot";
/// Ledger source tag: the grace-round closing nudge (transient, appended).
pub const INJECTION_GRACE_NUDGE: &str = "grace_nudge";
/// Ledger source tag: the degenerate-answer nudge (transient, appended).
pub const INJECTION_DEGENERATE_NUDGE: &str = "degenerate_nudge";
/// Ledger source tag: the prose-repetition nudge (transient, appended).
pub const INJECTION_REPETITION_NUDGE: &str = "repetition_nudge";
/// Ledger source tag (2026-12-10 doom 卡接入技术总监前置裁决计划 批1):
/// the doom-loop director directive (transient system injection, appended;
/// one-shot — cleared once the model produces tool calls).
pub const INJECTION_DOOM_DIRECTIVE: &str = "doom_directive";
/// Ledger source tag (steer phase, 2026-11-21): the mid-turn interjection
/// contract (transient system injection, re-built every phase round, gone
/// once the phase closes).
pub const INJECTION_STEER_PHASE: &str = "steer_phase";
/// Ledger source tag (voice): the playback-mode suffix appended to the last
/// user message's content — a mutation, not a standalone message.
pub const INJECTION_VOICE_APPEND: &str = "voice_append";
/// Ledger source tag: messages appended by a registered LLM pre
/// hook (reminder / discipline prompts), between the built nudges and the
/// LlmRequest observer event.
pub const INJECTION_LLM_HOOK: &str = "llm_hook";

/// One non-persisted injection recorded for replay. `index` is the position in
/// the FINAL message vec sent to the provider (after all inserts/appends that
/// preceded it in production order).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InjectionRecord {
    /// Position in the final outgoing message vec.
    pub index: usize,
    /// Role of the injected message (`user` for the context digest under the
    /// default snapshot role, `system`/`user` for nudges).
    pub role: String,
    /// Which injection mechanism produced it (see the `INJECTION_*` consts).
    pub source: String,
    /// Exact injected content (byte-identical to what the provider saw).
    pub content: String,
}

/// The voice-playback suffix mutation: `messages[index].content += suffix`.
/// Recorded separately because it edits a persisted-derived message rather
/// than adding one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceAppend {
    /// Position of the mutated (last user) message in the final vec.
    pub index: usize,
    /// The exact suffix appended.
    pub suffix: String,
}

/// Summary-cache state AS OF the recorded request (the fold input). The
/// session file's FINAL summary may have advanced later in the same turn, so
/// replay must use this snapshot, not the final one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SummaryAsOf {
    /// `covers_up_to` value the fold used (indexes the full history).
    pub covers_up_to: usize,
    /// Summary text the fold used.
    pub text: String,
}

/// What `build_messages_with_memory_annotated` reports alongside the messages:
/// everything a later replay needs that is not derivable from the final
/// session file.
#[derive(Debug, Clone, Default)]
pub struct BuildAnnotation {
    /// Position of the merged context-digest injection in the returned vec,
    /// `None` when no injection happened (no system prompt to protect).
    pub digest_index: Option<usize>,
    /// （2026-12-13 稳定上下文前置批）Position of the stable front block
    /// (independent 2nd system message), `None` when not injected (same
    /// gating as `digest_index`). Recorded because the block is
    /// rebuilt-on-every-request and never persisted.
    pub stable_index: Option<usize>,
    /// （2026-12-13 稳定上下文前置批）Position of the Branch Context
    /// independent message, `None` when the session has no branch summary.
    pub branch_index: Option<usize>,
    /// （2026-12-14 缓存命中修复 F1）Position of the trailing time/env
    /// snapshot message (last vec entry after the latest user turn), `None`
    /// when not appended (gate: same system-prompt gating as `digest_index`).
    pub time_index: Option<usize>,
    /// Length of the folded+repaired history view (the persisted-derived
    /// prefix; final vec = this + injections).
    pub history_len: usize,
    /// Summary cache state the fold used (`None` = no active cache).
    pub summary_as_of: Option<SummaryAsOf>,
    /// （多模态）：build 时是否应用了 vision=no 投影。`true` → replay
    /// 在 fold 后用同一共享纯函数重放投影——占位文本是投影视图的一部分，
    /// 不重放则字节对不上。
    pub vision_projected: bool,
    /// （vision 闸 lane 感知）：投影生效时的判定来源。`None` = 未投影。
    /// replay 按此重放同一文案形态（lane 判否说通道、模型级判否说模型）。
    pub vision_source: Option<nemesis_types::capability::VisionSource>,
}

/// One ledger row: the projection of one LLM round's request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestProjectionRecord {
    /// Trace ID of the owning turn (disambiguates equal round numbers across
    /// turns — `round` restarts at 1 every turn).
    pub trace_id: String,
    /// Session key.
    pub session_key: String,
    /// LLM round within the turn (1-based, `turns_used + 1`).
    pub round: usize,
    /// Wall-clock timestamp (diagnostics only — never part of the replay).
    pub ts: String,
    /// Total messages sent (`roles.len()`).
    pub messages_count: usize,
    /// Role of every message, in order (cheap diff diagnosis aid).
    pub roles: Vec<String>,
    /// Length of the persisted-derived (folded+repaired) prefix.
    pub history_len_at_build: usize,
    /// Every non-persisted injection, in final-vec positions.
    pub injections: Vec<InjectionRecord>,
    /// The voice-playback suffix mutation, when active.
    pub voice_append: Option<VoiceAppend>,
    /// Summary-cache state as-of this request (`None` = full verbatim history).
    pub summary_as_of: Option<SummaryAsOf>,
    /// （多模态）：build 时是否应用了 vision=no 投影（老记录缺键 =
    /// `false` = 无投影，向后兼容）。
    #[serde(default)]
    pub vision_projected: bool,
    /// （vision 闸 lane 感知）：投影生效时的判定来源（`VisionSource`
    /// as_str 形态）。lane 概念引入前的老记录没有此键——缺键且
    /// `vision_projected=true` → 那时只有模型级判否，重放按模型级文案
    /// （字节一致）。
    #[serde(default)]
    pub vision_source: Option<String>,
    /// 本请求 system prompt 的内容寻址哈希（sha256 hex；正文快照在
    /// objects/system_prompt/<hash>.txt）。None = 请求无 system 首条（诚实
    /// 留空）。豁免轮（cron/heartbeat/internal）不落台账故无此字段。
    #[serde(default)]
    pub system_prompt_sha256: Option<String>,
    /// 本请求 tool defs 数组（tier 过滤 + 按名排序后的
    /// `Vec<ToolDefinition>`）的 `serde_json::to_string` 字节 sha256（快照在
    /// objects/tool_defs/<hash>.json）。
    #[serde(default)]
    pub tools_sha256: Option<String>,
}

/// Resolve the replay-ledger sidecar path. Flat form lives in the
/// boundary-events dir (`logs/boundary/`) with a `.replay.jsonl` suffix so it
/// never collides with the flat `<key>.jsonl` boundary-event file (which
/// carries no bodies).
///
/// v3 批次 1：写侧分派 + 定形内联（同 [`crate::chat_log::log_path`]）。
/// typed 会话 → `home/replay.jsonl`（树内固定名，模板定名）；存量/不分配
/// 档 → 全局平面旧位 `{safe}.replay.jsonl`。
fn replay_ledger_path(session_key: &str) -> PathBuf {
    // SAN-01/SAN-05：与 chat_log 落盘同源的白名单消毒（平面臂）。
    match crate::chat_log::ensure_record_shaping(session_key) {
        crate::chat_log::RecordRoot::SessionHome(home) => {
            home.join(crate::chat_log::home_files::REPLAY)
        }
        crate::chat_log::RecordRoot::GlobalFlat => flat_replay_ledger_path(session_key),
    }
}

/// 全局平面旧位公式（[`replay_ledger_path`] 的 GlobalFlat 臂）。
/// pub(crate)（BUG-20261219-030）：删除级联按纯公式位清理，零定形副作用。
pub(crate) fn flat_replay_ledger_path(session_key: &str) -> PathBuf {
    let safe_key = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    default_path_manager()
        .boundary_events_dir()
        .join(format!("{}.replay.jsonl", safe_key))
}

/// replay 台账 lenient 双读候选（拍板 4；读侧零副作用不触发定形）：
/// typed 锚齐全 = `[home/replay.jsonl, 平面 {safe}.replay.jsonl]`。
fn replay_ledger_read_candidates(session_key: &str) -> Vec<PathBuf> {
    crate::chat_log::record_read_candidates(
        session_key,
        crate::chat_log::home_files::REPLAY,
        &flat_replay_ledger_path(session_key),
    )
}

/// objects 快照库目录派生（单一真相源）：typed 台账（树内固定名
/// `replay.jsonl`）→ 兄弟目录 `boundary_objects`（模板定名）；全局平面
/// 台账 → 兄弟目录 `objects`（既有布局，字节零迁移）。写侧与读侧共用本
/// 派生，永不漂移。
fn objects_dir_for(ledger: &std::path::Path) -> std::path::PathBuf {
    let name = if ledger.file_name().and_then(|n| n.to_str())
        == Some(crate::chat_log::home_files::REPLAY)
    {
        crate::chat_log::home_files::BOUNDARY_OBJECTS
    } else {
        "objects"
    };
    ledger
        .parent()
        .map(|p| p.join(name))
        .unwrap_or_else(|| ledger.to_path_buf())
}

// ---------------------------------------------------------------------------
// content-addressed snapshot store (system prompt + tool defs)
// ---------------------------------------------------------------------------

/// sha256 hex digest of `content` (snapshot addressing; same inline
/// pattern as `image_attach.rs`).
fn sha256_hex(content: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(content.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Store one snapshot object under `<objects_dir>/<kind>/<hash>.<ext>`
/// (content-addressed, idempotent: present → skip; absent → tmp + rename so a
/// concurrent same-content writer races harmlessly). Best-effort: failures
/// warn and never touch the request path — the hash is recorded in the ledger
/// either way (it is the fact of what was sent; a missing object degrades
/// honestly in rebuild). `hash` must be the digest of `content` — the caller
/// computes it, this function trusts it only for naming. `objects_dir` 由
/// [`objects_dir_for`] 派生（typed → home/boundary_objects；平面 → logs/
/// boundary/objects）。
fn store_object(objects_dir: &std::path::Path, kind: &str, content: &str, hash: &str, ext: &str) {
    let dir = objects_dir.join(kind);
    let path = dir.join(format!("{}.{}", hash, ext));
    if path.exists() {
        return;
    }
    if let Err(e) = fs::create_dir_all(&dir) {
        tracing::warn!(
            "[replay] snapshot dir create failed {}: {}",
            dir.display(),
            e
        );
        return;
    }
    // BUG-20261115-013：改走家族唯一真相源 write_file_atomic——旧
    // `{hash}.tmp` 内容寻址同名 + std::fs::write 截断写，同 workspace
    // 双进程并发 store 同内容对象时互踩同名 tmp（truncate 竞窗内 rename
    // 可发布半截对象，hash≠内容 = 寻址存储腐蚀）。helper = pid+序数+纳秒
    // 唯一名 + create_new 根除同名互踩；失败清理由 helper 内部承担
    // （本目录无清扫器，孤儿纪律 BUG-20261113-158 同源）。
    if let Err(e) =
        nemesis_utils::file::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o644)
    {
        tracing::warn!("[replay] snapshot write failed {}: {}", path.display(), e);
    }
}

/// snapshot the system prompt actually sent this round into the
/// content-addressed store; returns its sha256 hex (recorded in the ledger
/// regardless of whether the object landed). v3 批次 1：对象库随会话分派
/// （typed → home/boundary_objects；写侧经台账路径定形内联）。
pub fn snapshot_system_prompt(session_key: &str, content: &str) -> String {
    let hash = sha256_hex(content);
    store_object(
        &objects_dir_for(&replay_ledger_path(session_key)),
        "system_prompt",
        content,
        &hash,
        "txt",
    );
    hash
}

/// snapshot the tool defs actually sent this round (canonical
/// `serde_json::to_string` of the tier-filtered, name-sorted array —
/// deterministic derivation, same def set ⇒ same hash). Serialization
/// failure → None (defensive; the request itself is unaffected).
pub fn snapshot_tool_defs(
    session_key: &str,
    defs: &[crate::types::ToolDefinition],
) -> Option<String> {
    let json = serde_json::to_string(defs).ok()?;
    let hash = sha256_hex(&json);
    store_object(
        &objects_dir_for(&replay_ledger_path(session_key)),
        "tool_defs",
        &json,
        &hash,
        "json",
    );
    Some(hash)
}

/// Load one snapshot object by hash from the EXPLICIT objects dir (derived
/// by the caller via the same rule as [`objects_dir_for`] — for
/// session-key flows prefer the session-key rebuild wrappers). Rejects
/// non-canonical hashes (hex-only, 64 chars) — the name comes from the
/// ledger file, which is data, and this closes the path-traversal door
/// before the integrity check ever runs.
pub(crate) fn load_object_by_hash(
    objects_dir: &std::path::Path,
    kind: &str,
    hash: &str,
    ext: &str,
) -> Option<String> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let path = objects_dir.join(kind).join(format!("{}.{}", hash, ext));
    fs::read_to_string(path).ok()
}

/// Append one projection record to the session's replay ledger (best-effort:
/// failures warn and never touch the request path).
pub fn append_projection_record(rec: &RequestProjectionRecord) {
    let path = replay_ledger_path(&rec.session_key);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut file = match OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!("[replay] ledger open failed {}: {}", path.display(), e);
            return;
        }
    };
    // 逐条撕裂尾修复撤除（BUG-20261222-019，chat_log BUG-20261222-012 同
    // 判据）：本 ledger 无锁多写者（spawned 续行 vs 主循环并发 append），
    // 补尾的探测+写与他写者 write_all 半途不可区分，补出的 `\n` 把别人的
    // 半行劈成两条坏行。崩溃残留尾行由读端逐行隔离兜底
    // （read_projection_records 走 decode_jsonl_lines，粘行只损失粘住那条）。
    let mut entry = serde_json::to_value(rec).unwrap_or_else(|_| serde_json::json!({}));
    // Marker parallel to the boundary events' `role: "boundary"` convention.
    if let Some(obj) = entry.as_object_mut() {
        obj.insert("kind".to_string(), serde_json::json!("request_projection"));
    }
    // BUG-20261222-009：整行（含换行）单次 write_all——`writeln!` 的
    // 「正文 + \n」两段写在同会话并发写方（spawned 续行 vs 主循环）下可被
    // 插段粘行（receipt 016 / chat_log R100 同款）。
    if let Ok(line) = serde_json::to_string(&entry) {
        let mut buf = line;
        buf.push('\n');
        let _ = file.write_all(buf.as_bytes());
    }
}

/// Load all projection records for a session, oldest first. Missing file →
/// empty vec (caller treats as `NoLedger`). v3 批次 1：lenient 双读（树内
/// 固定名 → 全局平面旧位；两查取首个存在者）。
pub fn load_projection_records(session_key: &str) -> Vec<RequestProjectionRecord> {
    for path in replay_ledger_read_candidates(session_key) {
        if path.is_file() {
            return load_projection_records_from(&path);
        }
    }
    Vec::new()
}

/// Core loader for an EXPLICIT ledger path. `load_projection_records` is the
/// session-key convenience wrapper; the explicit form serves callers whose
/// workspace differs from the global path manager (dashboard logs handler —
/// the ledger lives at `<workspace>/logs/boundary/{sanitized}.replay.jsonl`).
pub fn load_projection_records_from(path: &std::path::Path) -> Vec<RequestProjectionRecord> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    // BUG-20261222-009：读侧逐行隔离——旧 `BufReader::lines().map_while`
    // 在非法 UTF-8 行（`lines()` 返 Err）处**断流**，其后记录全部从视图
    // 消失，rebuild/verify 把「账本在场的轮次」误判成 NoLedger（伪装成
    // pre-feature 的隐式降级，违反本模块「degrades EXPLICITLY」契约）。
    // 坏行（非法 UTF-8 / JSON 损坏）只损失自身，后续记录照常加载。
    let (lines, _invalid_utf8) = nemesis_utils::file::decode_jsonl_lines(&bytes);
    let mut out = Vec::new();
    let mut skipped = 0usize;
    for line in &lines {
        match serde_json::from_str::<RequestProjectionRecord>(line) {
            Ok(rec) => out.push(rec),
            Err(_) => skipped += 1,
        }
    }
    if skipped > 0 {
        tracing::warn!(
            "[replay] ledger {} skipped {skipped} unreadable line(s) (torn tail / corruption)",
            path.display()
        );
    }
    out
}

// ---------------------------------------------------------------------------
// Rebuild
// ---------------------------------------------------------------------------

/// Result of a rebuild attempt for one round.
#[derive(Debug)]
pub enum RebuildOutcome {
    /// Byte-exact sources available: the rebuilt message list for the round.
    Rebuilt(Vec<LlmMessage>),
    /// No ledger record for the round (pre-feature session or an exempted
    /// turn). Byte-exact replay impossible — fall back to the
    /// role-subsequence anchor (`check_request_log_consistency`).
    NoLedger { note: String },
    /// A ledger record exists but the persisted history it needs is gone
    /// (trim dropped it) — byte-exact replay impossible. Never fabricates.
    Unavailable { needed: usize, available: usize },
}

/// Same mapping `build_messages_with_memory` applies to history turns.
///
/// （多模态）：委托主循环共用转换（`turn_to_request_message`）——
/// image_refs 每轮水合重读，重建视图与生产请求的字节语义一致。
fn turn_to_msg(turn: &ConversationTurn) -> LlmMessage {
    crate::r#loop::turn_to_request_message(turn)
}

/// Rebuild the message list one recorded LLM round sent to the provider.
///
/// Inputs: the FINAL session-store history (the store is the durable
/// full-fidelity layer — chat_log is role+content only and cannot carry tool
/// calls) plus the projection ledger. When multiple turns produced the same
/// `round` number, the LAST record wins (most recent turn); pass a `trace_id`
/// variant through `load_projection_records` for exact disambiguation.
///
/// Projection order mirrors production exactly: fold (summary as-of) → repair
/// → truncate to the round's history view → insert/append injections at their
/// recorded final-vec positions → apply the voice suffix mutation.
pub fn rebuild_request_messages(
    store: &SessionStore,
    session_key: &str,
    round: usize,
) -> Result<RebuildOutcome, String> {
    // lenient 双读：取首个存在台账候选（写侧分派单点保证只在一根在场）。
    for path in replay_ledger_read_candidates(session_key) {
        if path.is_file() {
            return rebuild_request_messages_in(store, &path, round, None);
        }
    }
    rebuild_request_messages_in(store, &flat_replay_ledger_path(session_key), round, None)
}

/// Core rebuild for an EXPLICIT ledger path (dashboard logs handler; see
/// `load_projection_records_from`). Semantics identical to
/// `rebuild_request_messages` — only the ledger source differs.
///
/// `trace_id` disambiguates equal `round` numbers across turns (round
/// restarts at 1 every turn): `Some(id)` selects that turn's record; `None`
/// keeps the last-record-wins behavior.
pub fn rebuild_request_messages_in(
    store: &SessionStore,
    ledger_path: &std::path::Path,
    round: usize,
    trace_id: Option<&str>,
) -> Result<RebuildOutcome, String> {
    let records = load_projection_records_from(ledger_path);
    let Some(rec) = records
        .iter()
        .rev()
        .find(|r| r.round == round && trace_id.is_none_or(|t| r.trace_id == t))
        .cloned()
    else {
        let ledger_name = ledger_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("<ledger>");
        let trace_note = trace_id
            .map(|t| format!(" (trace_id `{t}`)"))
            .unwrap_or_default();
        return Ok(RebuildOutcome::NoLedger {
            note: format!(
                "no projection ledger record in `{}` for round {}{} \
                 (pre-feature session or boundary-logging-exempt turn)",
                ledger_name, round, trace_note
            ),
        });
    };

    // The ledger record carries the RAW (unsanitized) session key — the
    // explicit-ledger path intentionally has no separate key parameter.
    let session_key = rec.session_key.clone();
    store.get_or_create(&session_key);
    let history: Vec<ConversationTurn> = store
        .get_history(&session_key)
        .into_iter()
        .map(|m| m.into())
        .collect();

    let folded = crate::r#loop::project_history_for_request(
        &history,
        rec.summary_as_of
            .as_ref()
            .map(|s| (s.text.as_str(), s.covers_up_to)),
    );

    if folded.len() < rec.history_len_at_build {
        // The store's history (after fold) is shorter than what the round
        // saw: trim_to_limit (or a store reset) dropped the needed prefix.
        return Ok(RebuildOutcome::Unavailable {
            needed: rec.history_len_at_build,
            available: folded.len(),
        });
    }

    // （多模态）：vision=no 投影重放——生产 build 在 fold 后立即投影
    // （投影窗口 = 当轮 fold 结果，即 history_len_at_build 条），重建同序
    // （占位文本参与后续逐字节比对）。
    // F-D（四轮盲审）：截断必须在投影**之前**——先投影全长再截
    // 断时，"最新 user 轮"的 rposition 会落到 build 之后才追加的 user 轮上
    // （当前轮/历史轮注记错位 → 字节漂移，带后续轮次的 vision=no 会话重放
    // 恒红）。生产投影的就是当轮窗口，重放先截到同窗口再投影才是同输入。
    let mut folded = folded;
    folded.truncate(rec.history_len_at_build);
    if rec.vision_projected {
        let vision_last_user_idx = folded
            .iter()
            .rposition(|t| t.role == "user")
            .filter(|&i| i > 0)
            .filter(|_| folded.first().is_some_and(|t| t.role == "system"));
        // （vision 闸 lane 感知）：按账本记录的判定来源重放同一文案形态。
        // 老记录缺键（lane 概念引入前）→ 模型级文案（历史字节一致）。
        let vision_source = if rec.vision_source.as_deref()
            == Some(nemesis_types::capability::VisionSource::Lane.as_str())
        {
            nemesis_types::capability::VisionSource::Lane
        } else {
            nemesis_types::capability::VisionSource::DefaultAllow
        };
        crate::r#loop::project_turns_for_no_vision(
            &mut folded,
            vision_last_user_idx,
            vision_source,
        );
    }

    let mut view: Vec<LlmMessage> = folded[..rec.history_len_at_build]
        .iter()
        .map(turn_to_msg)
        .collect();

    // Re-apply injections at their recorded final-vec positions. Mid-vec
    // entries (context digest) insert; tail nudges were pushed at what was
    // then the vec end — sorted order reproduces the same final layout.
    let mut injections = rec.injections.clone();
    injections.sort_by_key(|i| i.index);
    for inj in injections {
        let msg = LlmMessage {
            role: inj.role,
            content: inj.content,
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        };
        let idx = inj.index.min(view.len());
        if idx >= view.len() {
            view.push(msg);
        } else {
            view.insert(idx, msg);
        }
    }

    // Voice suffix mutates a persisted-derived message at its final position.
    if let Some(va) = rec.voice_append
        && let Some(m) = view.get_mut(va.index)
    {
        m.content.push_str(&va.suffix);
    }

    // system-prompt snapshot restoration. The store's history[0] may
    // carry the CURRENT persona (set_history re-injects the up-to-date prompt
    // on load), while the recorded round saw the prompt as-of that request —
    // the content-addressed snapshot is the only byte-exact source. Restore
    // only when the object is present AND its integrity checks out (sha256
    // matches the ledger hash); otherwise keep the store-derived view —
    // honest degrade, never fabricate.
    // v3 修复（批次 1 回归锁 l24_rebuild 实证）：objects_dir_for 的入参是
    // **台账路径**（内部自派生 parent + 兄弟名）——此前喂 parent 造出双重
    // parent（logs/objects ≠ logs/boundary/objects），快照永不命中、恒走
    // store 视图降级。
    let objects_dir = objects_dir_for(ledger_path);
    if let Some(hash) = rec.system_prompt_sha256.as_deref()
        && let Some(snapshot) = load_object_by_hash(&objects_dir, "system_prompt", hash, "txt")
    {
        if sha256_hex(&snapshot) == hash {
            if view.first().is_some_and(|m| m.role == "system") {
                view[0].content = snapshot;
            } else {
                tracing::debug!(
                    "[replay] round {} record has system snapshot but rebuilt view has no \
                     system head — snapshot skipped",
                    rec.round
                );
            }
        } else {
            tracing::debug!(
                "[replay] round {} system-prompt snapshot integrity check failed (object \
                 modified?) — store-derived view kept",
                rec.round
            );
        }
    }

    Ok(RebuildOutcome::Rebuilt(view))
}

// ---------------------------------------------------------------------------
// Byte-exact verification
// ---------------------------------------------------------------------------

/// First-difference diagnosis between a rebuild and the recorded request.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayDiff {
    /// Index of the first differing message (or the shorter side's length for
    /// count mismatches).
    pub index: usize,
    /// Diff class: "count" / "role" / "content" / "tool_calls" / "field".
    pub kind: String,
    /// Human-oriented detail (includes the byte offset for content diffs,
    /// char-boundary safe).
    pub detail: String,
}

/// Byte-exact comparison of a rebuilt message list against the recorded
/// request messages (`NN.AI.Request.raw.json` → `body.messages`, which are
/// `serde_json::to_value(LlmMessage)` — the same serialization both sides).
/// Returns the FIRST difference with diagnosis.
pub fn verify_request_replay(
    rebuilt: &[LlmMessage],
    recorded: &[serde_json::Value],
) -> Result<(), ReplayDiff> {
    if rebuilt.len() != recorded.len() {
        return Err(ReplayDiff {
            index: rebuilt.len().min(recorded.len()),
            kind: "count".to_string(),
            detail: format!(
                "rebuilt has {} messages, recorded has {}",
                rebuilt.len(),
                recorded.len()
            ),
        });
    }
    for (i, msg) in rebuilt.iter().enumerate() {
        let rv = serde_json::to_value(msg).map_err(|e| ReplayDiff {
            index: i,
            kind: "field".to_string(),
            detail: format!("rebuilt message failed to serialize: {}", e),
        })?;
        let rec = &recorded[i];
        if rv == *rec {
            continue;
        }
        // First difference: classify.
        let role_r = rv.get("role").and_then(|v| v.as_str()).unwrap_or("");
        let role_c = rec.get("role").and_then(|v| v.as_str()).unwrap_or("");
        if role_r != role_c {
            return Err(ReplayDiff {
                index: i,
                kind: "role".to_string(),
                detail: format!("rebuilt role `{}` vs recorded `{}`", role_r, role_c),
            });
        }
        let content_r = rv.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let content_c = rec.get("content").and_then(|v| v.as_str()).unwrap_or("");
        if content_r != content_c {
            let offset = first_diff_offset(content_r, content_c);
            return Err(ReplayDiff {
                index: i,
                kind: "content".to_string(),
                detail: format!(
                    "content differs at byte ~{}; rebuilt `{}` vs recorded `{}`",
                    offset,
                    preview(content_r, offset),
                    preview(content_c, offset)
                ),
            });
        }
        if rv.get("tool_calls") != rec.get("tool_calls") {
            return Err(ReplayDiff {
                index: i,
                kind: "tool_calls".to_string(),
                detail: format!(
                    "tool_calls differ: rebuilt {:?} vs recorded {:?}",
                    rv.get("tool_calls"),
                    rec.get("tool_calls")
                ),
            });
        }
        return Err(ReplayDiff {
            index: i,
            kind: "field".to_string(),
            detail: format!(
                "message fields differ beyond role/content/tool_calls: rebuilt `{}` vs recorded `{}`",
                rv, rec
            ),
        });
    }
    Ok(())
}

/// Byte offset of the first difference between two strings (char-boundary
/// floored so the reported offset always lands on a char start).
fn first_diff_offset(a: &str, b: &str) -> usize {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = 0usize;
    while i < ab.len() && i < bb.len() && ab[i] == bb[i] {
        i += 1;
    }
    floor_char_boundary_str(a, i)
}

/// `str::floor_char_boundary` is still unstable — local copy (same approach
/// as nemesis-utils; kept here so the module is self-contained).
fn floor_char_boundary_str(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Short context preview around a diff offset (for diagnosis strings).
fn preview(s: &str, offset: usize) -> String {
    let ctx_start = offset.saturating_sub(24);
    let ctx_start = floor_char_boundary_str(s, ctx_start);
    let ctx_end = (offset + 24).min(s.len());
    let ctx_end = floor_char_boundary_str(s, ctx_end).max(ctx_start);
    format!("…{}…", &s[ctx_start..ctx_end])
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

// ---------------------------------------------------------------------------
// Orchestrator (rebuild + verify, with explicit degradation)
// ---------------------------------------------------------------------------

/// Verdict of a session-round replay verification.
#[derive(Debug)]
pub enum ReplayCheck {
    /// Rebuild succeeded and matched the recording byte-for-byte.
    ByteExact,
    /// No ledger for the round: degraded EXPLICITLY to the role-subsequence
    /// anchor. `verdict` carries that anchor's result (Ok or the mismatch).
    DegradedSubsequence {
        note: String,
        verdict: Result<(), String>,
    },
    /// Ledger exists but the persisted history needed was trimmed away.
    Unavailable { needed: usize, available: usize },
}

/// Verify one recorded round end-to-end: rebuild from the session store +
/// ledger, then byte-compare against the recorded request messages. Audit
/// semantics — never called on the production request path.
pub fn verify_session_round(
    store: &SessionStore,
    session_key: &str,
    round: usize,
    recorded: &[serde_json::Value],
) -> Result<ReplayCheck, ReplayDiff> {
    // lenient 双读：取首个存在台账候选（同 [`rebuild_request_messages`]）。
    let mut ledger = flat_replay_ledger_path(session_key);
    for path in replay_ledger_read_candidates(session_key) {
        if path.is_file() {
            ledger = path;
            break;
        }
    }
    verify_session_round_in(store, &ledger, session_key, round, None, recorded)
}

/// Core verify for an EXPLICIT ledger path (dashboard logs handler).
/// `session_key` is the RAW store key used only by the NoLedger degraded
/// anchor (callers resolve it from the ledger record when one exists).
/// `trace_id` disambiguates equal `round` numbers across turns — see
/// [`rebuild_request_messages_in`].
pub fn verify_session_round_in(
    store: &SessionStore,
    ledger_path: &std::path::Path,
    session_key: &str,
    round: usize,
    trace_id: Option<&str>,
    recorded: &[serde_json::Value],
) -> Result<ReplayCheck, ReplayDiff> {
    match rebuild_request_messages_in(store, ledger_path, round, trace_id) {
        Ok(RebuildOutcome::Rebuilt(rebuilt)) => {
            verify_request_replay(&rebuilt, recorded).map(|_| ReplayCheck::ByteExact)
        }
        Ok(RebuildOutcome::NoLedger { note }) => {
            // Explicit degradation: the lightweight anchor still runs so the
            // caller gets SOME verdict, clearly labeled as not byte-exact.
            let stored = store.get_history(session_key);
            let rebuilt_roles: Vec<&str> = stored.iter().map(|m| m.role.as_str()).collect();
            let recorded_roles: Vec<&str> = recorded
                .iter()
                .filter_map(|v| v.get("role").and_then(|r| r.as_str()))
                .collect();
            Ok(ReplayCheck::DegradedSubsequence {
                note,
                verdict: crate::request_logger::check_request_log_consistency(
                    &recorded_roles,
                    &rebuilt_roles,
                ),
            })
        }
        Ok(RebuildOutcome::Unavailable { needed, available }) => {
            Ok(ReplayCheck::Unavailable { needed, available })
        }
        Err(e) => Err(ReplayDiff {
            index: 0,
            kind: "rebuild".to_string(),
            detail: e,
        }),
    }
}

/// Read one `NN.AI.Request.raw.json` envelope: returns `(round, body.messages)`.
/// `None` when the file is missing, unparsable, or has no messages array.
pub fn read_raw_request_messages(
    envelope_path: &std::path::Path,
) -> Option<(usize, Vec<serde_json::Value>)> {
    let content = fs::read_to_string(envelope_path).ok()?;
    let envelope: serde_json::Value = serde_json::from_str(&content).ok()?;
    let round = envelope.get("round").and_then(|v| v.as_u64())? as usize;
    let messages = envelope
        .get("body")
        .and_then(|b| b.get("messages"))
        .and_then(|m| m.as_array())?
        .clone();
    Some((round, messages))
}

/// Convenience for tests/diagnostics: the timestamp the ledger would stamp.
pub fn now_rfc3339() -> String {
    Local::now().to_rfc3339()
}

#[cfg(test)]
mod tests;

// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;
