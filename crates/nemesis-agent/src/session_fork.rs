//! Z1 (Phase4-d): session forking — a TRUE branch, not a rollback.
//!
//! Fork = copy a session's history up to a selected TURN boundary under a
//! NEW session key. The original session is never touched (its later turns
//! keep flowing); the new session starts with the copied prefix and its own
//! ledger/boundary/chat-log files (keys ARE the ledger identity, so the new
//! key's U9 replay ledger and boundary sidecar start fresh at the fork
//! point by construction).
//!
//! Turn semantics: a "turn" is one user→…→assistant exchange over the
//! chat_log rows. `--at N` keeps turns 1..N COMPLETE (the cut lands right
//! before the (N+1)-th user row); `N >= turn count` keeps the whole log
//! (fork at head); the default is the whole log.
//!
//! ⚠ ROUND-3 FIX (2026-08-25 fork 第三轮): **the chat_log jsonl is the
//! single source of truth for turn semantics** — the fork dialog's turn
//! table counts jsonl rows, the Dashboard renders jsonl rows, so the fork
//! cut must be taken on the SAME rows the user picked by. Round 2
//! (earlier the same day) had inverted this: it counted and copied from
//! the SessionStore prefix on the belief that the store was the truth —
//! but the self-heal fix (later the same day) established the opposite
//! world: the store is a LOSSY, REBUILDABLE CACHE that compaction folds,
//! tool intermediates pollute, and the 7-day TTL deletes. Real production
//! case: the user picked "第 9 轮" by the clean jsonl (rows 0-17, the
//! "1i+1i=2i" turn) while the fork copied the store's coordinate system
//! (truncated to August content, starting mid-tool-intermediate, 9 user
//! turns ending elsewhere, the same reply duplicated) — a garbage fork
//! that "verified green" in round 2 because the dialog's preview and the
//! copy read the same defective store (circular validation).
//!
//! Consequences of the fix, all by construction:
//! - the new jsonl = the source jsonl's first-N-turn rows **verbatim**
//!   (timestamps / model badges / cron markers preserved — see
//!   `chat_log::create_chat_log_exclusive`, BUG-20261106-003 排他创建);
//! - the new store = `session::projected_messages_from_rows` over the same
//!   cut rows — byte-identical to what a later self-heal rebuild of the
//!   fork's jsonl would produce, so the fork's model context can never
//!   silently shift the day its store json ages out of the TTL;
//! - the summary is NEVER carried (jsonl records no summary; a store
//!   summary text may reference folded/truncated content that isn't in
//!   the fork). `ForkInfo::summary_kept` stays in the API shape and is
//!   always `false`.
//!
//! Boundary events (`session_fork_out` / `session_fork_in`) land in the
//! U9 sidecar for both keys.

use crate::chat_log;
use crate::session::{self, SessionStore, StoredMessage};
use serde_json::Value;

/// Result of a successful fork.
#[derive(Debug, Clone)]
pub struct ForkInfo {
    pub source_key: String,
    pub new_key: String,
    /// The 1-based turn boundary actually used (clamped).
    pub at_turn: usize,
    /// chat_log rows kept in the new session (the fork dialog's cumulative
    /// "kept" for this turn — round 3: counted on jsonl rows).
    pub kept_messages: usize,
    /// chat_log rows excluded from the fork (source keeps them).
    pub dropped_messages: usize,
    /// WS9/P18：被排除内容中的完整 user 轮数（`dropped_messages` 行换算
    /// 成轮）——分支摘要触发阈值（≥3 轮）的判定输入。
    pub dropped_user_turns: usize,
    /// F4（2026-09-26 复查）：被排除行的 **fork 时刻快照**（本次调用自己
    /// 读到的 rows[cut..]）。消费方（分支摘要生成）必须用它而不是回头重
    /// 读源日志——fork 与重读之间源会话若有新行落盘（活会话异步回复），
    /// kept_messages 计数切片到新日志会把 fork 之后的内容混进「遗弃转写」。
    pub dropped_rows: Vec<Value>,
    /// Always `false` under the jsonl-truth rule (round 3): the fork store
    /// is rebuilt from jsonl rows, which carry no summary. Kept for API
    /// shape compatibility.
    pub summary_kept: bool,
    /// chat_log lines copied under the new key (verbatim).
    pub chat_log_lines: usize,
}

/// Count COMPLETE user turns over chat_log rows (round-3 truth source: the
/// same rows the fork dialog counts and the Dashboard renders). 轮边界判定
/// 走 [`crate::chat_log::is_user_turn_boundary`] 单一真相源——steer 注入行
/// 是轮中间的 user 形态行，不计轮（BUG-20261025-19，否则轮计数虚增、分支
/// 摘要阈值与 rewind 谱系 dropped_turns 失真）。
pub fn row_user_turn_count(rows: &[Value]) -> usize {
    rows.iter()
        .filter(|v| crate::chat_log::is_user_turn_boundary(v))
        .count()
}

/// Row index where the fork cut lands for `--at N`: right BEFORE the
/// (N+1)-th user row, i.e. turns 1..N complete. `n >= turn count` (or
/// `n == 0` with an empty turn set) keeps the whole log. 切点同样跳过
/// steer 行（切在 steer 行上 = 分叉出半轮会话，同一根因）。
fn row_turn_cut(rows: &[Value], n: usize) -> usize {
    let mut seen = 0usize;
    for (i, v) in rows.iter().enumerate() {
        if crate::chat_log::is_user_turn_boundary(v) {
            seen += 1;
            if seen > n {
                return i;
            }
        }
    }
    rows.len()
}

/// 前端行号 → at_turn 换算（BUG-2 修复，2026-11-23）：ChatPanel 三点菜单
/// fork 此前在前端「已加载窗口」内数 user 轮得出窗口相对值，后端却按全
/// 日志绝对轮号切（70 轮会话切到第 6 轮的实录根因）。修复 = 前端只传
/// jsonl 绝对行号（与 rewind 族同一坐标系），换算搬后端本函数。
///
/// 语义：从 `message_index` 定位其所在轮的轮首边界行
/// （[`crate::chat_log::is_user_turn_boundary`] 单一真相源——steer 注入行
/// 不是轮首），`at_turn` = 该边界行（含）之前的边界总数（1-based）。与
/// `at_turn` 现有语义对齐：保留第 1..at_turn 轮**完整**（含点击轮的完整
/// 回复）。实例验证（11-23 生产会话）：点击 row 150（轮 67 的回复，轮首
/// boundary row 149）→ boundaries[0..=150] = 67 → at_turn=67，
/// `row_turn_cut(rows, 67)` 切在第 68 边界前 = 轮 67 完整保留 ✓。
///
/// 越界 index 钳到末行（与 rewind 的显式越界报错不同——fork 点击总是从
/// 渲染历史来，钳制是对 live 追加窗口的宽容）；回溯不到任何轮首（索引落
/// 在首个 user 边界之前，如纯 system/tool 前缀）返回 `None` = 调用方按
/// at_turn 无效语义诚实报错，绝不静默改义。纯函数——换算在 fork HTTP
/// handler 的 spawn_blocking 内对全量行做（一次性管理操作非热路径）。
pub fn message_index_to_turn(rows: &[Value], message_index: usize) -> Option<usize> {
    let idx = message_index.min(rows.len().saturating_sub(1));
    let mut boundaries_seen = 0usize;
    for v in rows.iter().take(idx + 1) {
        if crate::chat_log::is_user_turn_boundary(v) {
            boundaries_seen += 1;
        }
    }
    (boundaries_seen > 0).then_some(boundaries_seen)
}

/// Count COMPLETE user turns in a STORED history.
///
/// ⚠ SUPERSEDED (2026-08-25 fork 第三轮): the store is a lossy cache — turn
/// semantics must be counted on jsonl rows (`row_user_turn_count`), which
/// is what the fork dialog and the Dashboard do. Kept (not deleted) per
/// the code-change discipline.
#[allow(dead_code)]
pub fn user_turn_count(messages: &[StoredMessage]) -> usize {
    messages.iter().filter(|m| m.role == "user").count()
}

/// Message index where the fork cut lands for `--at N` over a STORED
/// history.
///
/// ⚠ SUPERSEDED (2026-08-25 fork 第三轮) by `row_turn_cut` — see
/// `user_turn_count`. Kept (not deleted) per the code-change discipline.
#[allow(dead_code)]
fn turn_cut(messages: &[StoredMessage], n: usize) -> usize {
    let mut seen = 0usize;
    for (i, m) in messages.iter().enumerate() {
        if m.role == "user" {
            seen += 1;
            if seen > n {
                return i;
            }
        }
    }
    messages.len()
}

/// Choose a fresh key: the given candidate, or `{source}__fork`; suffixed
/// `_2`, `_3`, … while the store already knows the key (in-memory cache OR
/// on-disk file) **or the session is occupied on disk** (round 3: a
/// previous fork's jsonl survives its store json's 7-day TTL — reusing that
/// key would APPEND the new prefix onto the old fork's log, duplicating it;
/// BUG-20261106-038: a meta-only leftover counts too — meta 写入是 upsert，
/// 复用会继承陈旧 allow_all/branch_summary/title).
fn unique_key(store: &SessionStore, source_key: &str, requested: Option<String>) -> String {
    let taken =
        |k: &str| store.contains(k) || store.file_exists(k) || chat_log::session_occupied(k);
    let base = requested.unwrap_or_else(|| format!("{}__fork", source_key));
    if !taken(&base) {
        return base;
    }
    for n in 2.. {
        let cand = format!("{}_{}", base, n);
        if !taken(&cand) {
            return cand;
        }
    }
    unreachable!("uniquifier exhausted u64-ish range");
}

/// Fork `source_key` at a turn boundary into a new session key.
///
/// The source session is only READ (plus one boundary event appended); all
/// writes target the new key. Errors are user-facing (CLI prints them).
///
/// Round-3 contract: the cut is taken on the chat_log rows (the truth the
/// user picks by); the new jsonl is a verbatim copy of the cut prefix; the
/// new store is derived from those same rows. See the module doc for why.
pub fn fork_session(
    store: &SessionStore,
    source_key: &str,
    requested_new_key: Option<String>,
    at_turn: Option<usize>,
) -> Result<ForkInfo, String> {
    fork_session_opts(store, source_key, requested_new_key, at_turn, false)
}

/// 「完全独立会话」形态（2026-10-20）：`independent=true` 时跳过新 key 的
/// 血缘 meta 写入（parent / forked_at_turn）——新会话生来无父分支，UI 谱系
/// 视图视为平级独立会话（fork_reason 与分支摘要在 endpoint 侧同步跳过）。
/// 内容拷贝 / store 重建 / boundary 审计事件与普通 fork 完全一致（审计兜底
/// 不因独立形态减弱；boundary 行在 jsonl 内部，UI 不可见）。
pub fn fork_session_opts(
    store: &SessionStore,
    source_key: &str,
    requested_new_key: Option<String>,
    at_turn: Option<usize>,
    independent: bool,
) -> Result<ForkInfo, String> {
    // Whole-log read: fork is a one-shot admin op, not a hot path.
    let (rows, total, _, _) = chat_log::read_chat_log(source_key, usize::MAX, None);
    if rows.is_empty() {
        return Err(format!(
            "source session {:?} 不存在或聊天记录（jsonl）为空（先确认 session key，例如 agent:main:session:legacy）",
            source_key
        ));
    }
    let turns = row_user_turn_count(&rows);
    if turns == 0 {
        return Err(format!(
            "source session {:?} 没有任何完整 user 轮次，无可分支内容",
            source_key
        ));
    }
    // BUG-20261101-292：at_turn=0 此前被 `.max(1)` 静默 clamp 成 fork 1 轮
    // ——同命令族 interactive_pick 显式拒 0（「无效轮次」），CLI --at 0 与
    // WSAPI at_turn 0 两个入口却静默改义，行为分裂。0 无合法语义（上方
    // turns >= 1 恒成立，空 fork 无意义），诚实拒绝；超界 min(turns)=全量
    // 是文档化宽松行为（「N >= turn count keeps the whole log」），保留。
    let at = match at_turn {
        None => turns,
        Some(0) => {
            return Err("无效轮次 0（--at/at_turn 从 1 起；全量分支请省略该参数）".to_string());
        }
        Some(n) => n.min(turns),
    };
    let cut = row_turn_cut(&rows, at);

    // BUG-20261101-292 横向同族：--new-key 空/空白值会经 unique_key 直接
    // 产出空名会话文件（sanitize_path_segment("") 仍为空 → `.jsonl` 点文
    // 件，session list 无法正常渲染成垃圾残留）。与上方 at_turn 0 同款
    // loud 纪律：非法值诚实拒绝，不静默纠偏。
    if requested_new_key
        .as_ref()
        .is_some_and(|k| k.trim().is_empty())
    {
        return Err("new_key 不能为空（使用默认 {源会话}__fork 请省略该参数）".to_string());
    }

    let new_key = unique_key(store, source_key, requested_new_key);

    // v3 批次 1：fork 锚继承前置。create_chat_log_exclusive → log_path 的
    // 定形内联是 new_key 的首个写触点，彼时 meta 无锚无绑定 → 定形按
    // placement（缺省 chat）分配 uuid 定段——项目 fork 的 project_id 此刻
    // 还没继承（原绑定继承在 create 之后），会被定形成 chat 段；而后续
    // fork_copy_session_home（资产携带面）以新会话自身锚为准不再改锚——
    // 落错段的树将永远是落错段的。修法 = 在 jsonl 首写前把继承真相预写
    // 进 meta，让定形首触即见完整裁决（与 live admission「先写 meta 后
    // 落盘」同一不变量）：
    // - 源 typed 锚：新会话锚一次 RMW 预写（独立 uuid + 源类型段）——
    //   定形快路径直落 agents/{源类型}/{uuid}/home（C14 分支随源类型段）；
    // - 源存量绑定（有 id 无类型段）：不预写锚——v3 收敛目标下新会话按
    //   placement 定形（chat/项目提升），自身自洽无分裂（源存量绑定会话
    //   的记录面在平面位由存量判据保护，分支是新纪元会话进树）；
    // - 项目绑定继承统一提前（typed 源也写——锚在场时 placement 不被
    //   询问，写了无害且 meta 早完整；下方 step-2 继承块保持不动，同值
    //   upsert 幂等 + store 镜像照旧）。
    // 已知窄窗（接受）：unique_key 的 check-then-use 竞态败北臂
    // （AlreadyExists）不回收预写锚字段——并发同名 fork 双方都预写时后写
    // 覆盖先写，最坏 = 胜者锚指向败者 uuid（读侧 miss → store json
    // self-heal 重建兜底，降级不丢历史）；窗口要求两个并发 fork 收敛到
    // 同一派生键，概率远低于危害等级，不值得为它加选择性字段回收。
    let src_meta = chat_log::read_session_meta_full(source_key);
    let src_type = src_meta.as_ref().and_then(|m| {
        m.home_type
            .as_deref()
            .filter(|t| nemesis_path::session_kind::is_valid_type_segment(t))
    });
    if let Some(t) = src_type {
        let new_uuid = uuid::Uuid::new_v4().simple().to_string();
        chat_log::write_session_home_anchor(&new_key, &new_uuid, Some(t));
    }
    if let Some(meta) = src_meta.as_ref()
        && let (Some(pid), Some(ppath)) = (meta.project_id.clone(), meta.project_path.clone())
    {
        chat_log::write_session_project(&new_key, &pid, &ppath);
    }

    // 1) jsonl side: verbatim copy of the picked prefix. MUST happen before
    // the store side: `get_or_create` below would otherwise consult its
    // self-heal layer against a not-yet-existing file (harmless either way,
    // but jsonl-first keeps the write order the same as the live append
    // path — durable truth before derived cache).
    // BUG-20261030-205：jsonl 落盘失败不再静默成功。旧形态下 open/write
    // 失败返回 0 被无视，fork 照常建 store 落 meta 返回成功——产出「store
    // 有历史、jsonl 真相源缺席」的半残 fork（self-heal 一跑历史清零），
    // 正是本函数 jsonl-first 契约要防的反形态。现按返回值校验：失败 =
    // 原子回退（回收半残产物 + Err），此刻 store/meta/boundary 尚未落任何
    // 字节，回退是干净的；源会话全程只读未受影响。
    // BUG-20261106-003：落盘走排他创建。AlreadyExists = unique_key 的
    // check-then-use 窗口竞态败北——**该文件属于赢家，不是本 fork 的
    // 产物**，此臂绝不 delete（回退删它 = 毁掉赢家会话）；仅 IO 失败 /
    // 部分写入（产物归本 fork）才走 delete 回退。
    let chat_log_lines = match chat_log::create_chat_log_exclusive(&new_key, &rows[..cut]) {
        Ok(n) => n,
        Err(chat_log::ChatLogCreateError::AlreadyExists) => {
            return Err(format!(
                "fork 落盘失败：新会话键 {new_key} 在创建窗口被并发占用（排他创建败北），fork 已中止——源会话与对方会话均未受影响，请换名重试"
            ));
        }
        Err(chat_log::ChatLogCreateError::Io(e)) => {
            chat_log::delete_chat_log(&new_key);
            return Err(format!(
                "fork 落盘失败：新会话 jsonl 写入 0/{} 行（{e}），fork 已完整回退（源会话未受影响）——请重试",
                rows[..cut].len()
            ));
        }
    };
    if chat_log_lines != rows[..cut].len() {
        chat_log::delete_chat_log(&new_key);
        return Err(format!(
            "fork 落盘失败：新会话 jsonl 仅写入 {chat_log_lines}/{} 行（磁盘满/权限/瞬时句柄占用），fork 已完整回退（源会话未受影响）——请重试",
            rows[..cut].len()
        ));
    }

    // 2) store side: mirror the self-heal construction over the SAME rows
    // (single shared mapping — session::projected_messages_from_rows).
    // `set_history` applies the store's own MAX_STORED_MESSAGES trim, so an
    // over-long prefix ages exactly like any long session. Summary is
    // never carried (round-3 rule, see module doc).
    let messages = session::projected_messages_from_rows(&rows[..cut]);
    store.get_or_create(&new_key);
    store.set_history(&new_key, messages);
    store.set_summary(&new_key, "");
    store.set_summary_covers_up_to(&new_key, None);
    // L6++（2026-09-08）：项目归属继承——meta sidecar 是真相源（写新 key
    // sidecar），store 缓存镜像同步，由下方 save 一并落盘。源无绑定 = 无
    // 操作（对话组 fork 仍是对话组；绑定不可变，继承即终态）。
    if let Some(meta) = chat_log::read_session_meta_full(source_key)
        && let (Some(pid), Some(ppath)) = (meta.project_id.clone(), meta.project_path.clone())
    {
        chat_log::write_session_project(&new_key, &pid, &ppath);
        store.set_project(&new_key, Some(pid), Some(ppath));
    }
    store.save(&new_key).map_err(|e| {
        // BUG-20261118-092：step-2 落盘失败同样走原子回退——BUG-20261030-205
        // 的契约「fork 从此要么完整成功、要么完全没发生」此前只落在 step-1
        // （jsonl 写入校验），本臂裸 Err 不回退：此刻 jsonl 已提交、
        // in-memory store 条目已建（get_or_create/set_history/set_summary）、
        // 项目绑定 meta 可能已落盘——不回退 = 被告知失败但实际存在的幽灵
        // fork 会话（sessions.list 可见；源绑项目时进项目组；无血缘无
        // boundary 审计），重试被 unique_key 避让成 `_2` 第二份。
        // delete_chat_log 全级联清 jsonl/boundary/meta（含项目绑定）+
        // ledger；store.remove 摘内存条目（store json 盘面：save 失败 =
        // write_file_atomic 未触碰目标，且 unique_key 保证此前不存在旧
        // 文件，无残留可清）。源会话全程只读未受影响。
        store.remove(&new_key);
        chat_log::delete_chat_log(&new_key);
        format!("写入新会话失败: {e}，fork 已完整回退（源会话未受影响）——请重试")
    })?;

    // Boundary events on BOTH keys (U9 sidecar; new key = fresh ledger).
    chat_log::append_boundary_event(
        source_key,
        "session_fork_out",
        &format!(
            "forked to {} at turn {} (kept {} / dropped {} log rows)",
            new_key,
            at,
            cut,
            total - cut
        ),
    );
    chat_log::append_boundary_event(
        &new_key,
        "session_fork_in",
        &format!(
            "forked from {} at turn {} (kept {} log rows, summary_kept=false)",
            source_key, at, cut
        ),
    );

    // E4 (2026-09-05): 记录 fork 血缘到新 key 的 sidecar meta（parent +
    // forked_at_turn）。Upsert 语义——随后 fork endpoint 写 title 时保留
    // 这两字段；旧 meta 文件（只有 title）不受影响。independent 形态跳过
    // （fork_session_opts 文档：生来无父分支）。
    if !independent {
        chat_log::write_session_parent(&new_key, source_key, at);
    }

    Ok(ForkInfo {
        kept_messages: cut,
        dropped_messages: total - cut,
        // WS9/P18：丢弃行的完整 user 轮数（分支摘要阈值判定输入）。
        dropped_user_turns: row_user_turn_count(&rows[cut..]),
        // F4：遗弃行快照随 ForkInfo 带出（见字段 doc）。
        dropped_rows: rows[cut..].to_vec(),
        at_turn: at,
        source_key: source_key.to_string(),
        new_key,
        summary_kept: false,
        chat_log_lines,
    })
}

#[cfg(test)]
mod tests;

// WS9/P17+P18：fork 侧谱系扩展测试（dropped_user_turns / fork_reason /
// 链式祖先 / 分支摘要写入钳制）——独立测试文件（禁内联测试门禁）。
#[cfg(test)]
mod lineage_tests;
