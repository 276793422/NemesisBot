//! cluster continuation system.
//!
//! When an async tool (e.g. `cluster_rpc`) is invoked, the agent loop cannot
//! wait synchronously for the result. Instead, it saves a "continuation
//! snapshot" (messages + tool call ID + channel/chat context) so that when the
//! async callback arrives, the loop can be resumed exactly where it left off.
//!
//! The save-barrier pattern ensures that `load_continuation` never reads
//! partially-written data: a `ready` `Notify` is closed only after both the
//! in-memory map and the on-disk snapshot have been fully written.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify};
use tracing::{debug, info, warn};

use crate::context::RequestContext;
use crate::r#loop::{
    LENGTH_CONTINUE_PROMPT, LlmMessage, LlmProvider, MAX_EMPTY_LENGTH_CONTINUATIONS, Tool,
};
use crate::session::SessionStore;
use crate::types::{TOOL_OUTCOME_UNKNOWN, ToolCallInfo};

/// Trait for looking up tools by name.
///
/// TODO: DEL（续行回主路 2026-11-12）：随 [`handle_cluster_continuation`]
/// 退役——新路径（`AgentLoop::run_continuation_turn`）经主循环
/// dispatch 瀑布执行工具，不再按名直查。物理删除延后（tests/truncation/
/// s9 套件经本面驱动旧路径行为回归，待新路径哨兵覆盖后一并清除）。
pub trait ToolLookup {
    fn get_tool(&self, name: &str) -> Option<Arc<dyn Tool>>;
}

impl ToolLookup for std::collections::HashMap<String, Arc<dyn Tool>> {
    fn get_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.get(name).cloned()
    }
}

impl ToolLookup for parking_lot::RwLock<std::collections::HashMap<String, Arc<dyn Tool>>> {
    fn get_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.read().get(name).cloned()
    }
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// In-memory continuation snapshot.
///
/// `ready` is a [`Notify`] that is **closed** (all waiters woken) once the
/// snapshot data has been fully populated and persisted to disk. Callers that
/// arrive before the data is ready will block on `ready` for up to 5 seconds.
/// `ready_flag` is an [`AtomicBool`] that is set to `true` once the data is
/// ready, providing a non-blocking check that works even if `notify_waiters()`
/// was already called before the waiter registered.
#[derive(Debug)]
pub struct ContinuationData {
    /// LLM message snapshot (up to the assistant's tool_call).
    pub messages: Vec<LlmMessage>,
    /// The tool call ID that triggered the async operation.
    pub tool_call_id: String,
    /// Original channel for sending the final response.
    pub channel: String,
    /// Original chat ID.
    pub chat_id: String,
    /// Session key for persisting the continuation's final reply to chat_log
    /// and session_store. Empty for legacy on-disk snapshots (skips logging).
    pub session_key: String,
    /// 发起 cluster_rpc 的对端节点 ID。A 侧重启恢复（first_start 把
    /// 快照还原成 TaskManager pending 条目）需要它才知道 poll 该问谁。
    /// 旧快照无此字段（空串），恢复时跳过。
    pub peer_id: String,
    /// （多模态）：触发本续行的 turn 已过安全闸的图片路径引用（最后一条
    /// user 消息的 `ConversationTurn.image_refs` 同源）。内存里 `messages`
    /// 保留已水合的图片字节（同进程续行字节级无损）；磁盘快照则剥离字节、
    /// 只落引用（见 [`ContinuationSnapshot::image_refs`]），加载时重水合。
    pub image_refs: Vec<String>,
    /// （四轮盲审）：**每条 user 轮**的图片路径引用（与
    /// `messages` 中 user 消息按出现顺序一一对应）。旧版单层 `image_refs`
    /// 只恢复最后一条 user 轮的图——多轮带图会话崩溃恢复后，更早轮的图
    /// 无声丢失（连占位都没有）。磁盘恢复时若非空则按本字段逐轮重水合，
    /// 为空（旧快照）回退 `image_refs` 单层语义。
    pub image_refs_by_user_turn: Vec<Vec<String>>,
    /// Save barrier: notified when data is fully written.
    pub ready: Arc<Notify>,
    /// Non-blocking ready flag: set to true when data is fully written.
    pub ready_flag: Arc<AtomicBool>,
}

/// On-disk continuation snapshot (serialized as JSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuationSnapshot {
    pub task_id: String,
    pub messages: String, // JSON-encoded Vec<LlmMessage>
    pub tool_call_id: String,
    pub channel: String,
    pub chat_id: String,
    /// Session key for restoring log persistence after restart. Defaults to
    /// empty for snapshots written by older binaries (skips log write on
    /// resume).
    #[serde(default)]
    pub session_key: String,
    /// 对端节点 ID。`#[serde(default)]` 兼容旧快照（空串 = 恢复时跳过）。
    #[serde(default)]
    pub peer_id: String,
    /// （多模态）：图片路径引用。快照**不落图片字节**——`messages` 序列化
    /// 前剥离每条消息的 `images`（base64），只保留路径引用，加载（重启恢复 /
    /// 磁盘回退）时按引用重读本地文件水合回最后一条 user 消息（B 端本机路径
    /// 语义，读不到 → `[图片已失效]` 占位；不做跨节点传输）。`#[serde(default)]`
    /// 兼容旧快照（空 = 无图）。
    #[serde(default)]
    pub image_refs: Vec<String>,
    /// （四轮盲审）：每条 user 轮的图片路径引用（顺序与
    /// `messages` 里的 user 消息一一对应）。非空时磁盘恢复按本字段逐轮重水合
    /// （多轮带图会话更早轮的图不再丢失）；空 = 旧快照，回退 `image_refs`
    /// 单层语义。`#[serde(default)]` 兼容旧快照。
    #[serde(default)]
    pub image_refs_by_user_turn: Vec<Vec<String>>,
    pub created_at: String,
    /// HD：续行重投递幂等闸——最终回复落库后打标（磁盘快照
    /// 回写）。master 在「落库 ↔ 快照回收」窗口内重启会重投递本任务，见标
    /// 直接诚实收尾，不再重跑 LLM / 重复 append（前端成对重复的后端实锤
    /// 窗口）。`#[serde(default)]` 兼容存量快照（false = 未打标）。
    #[serde(default)]
    pub final_persisted: bool,
}

/// Result from a continuation tool execution.
#[derive(Debug, Clone)]
pub struct ContinuationToolResult {
    /// Content for the LLM to consume.
    pub for_llm: String,
    /// Content for the user to see immediately (if not silent).
    pub for_user: String,
    /// Whether the tool result should be silently passed to the LLM only.
    pub silent: bool,
    /// Whether this tool result is from an async operation.
    pub is_async: bool,
    /// Task ID for async tools.
    pub task_id: Option<String>,
    /// Error message, if any.
    pub error: Option<String>,
}

impl Default for ContinuationToolResult {
    fn default() -> Self {
        Self {
            for_llm: String::new(),
            for_user: String::new(),
            silent: true,
            is_async: false,
            task_id: None,
            error: None,
        }
    }
}

// ---------------------------------------------------------------------------
// （多模态）：快照图片引用重水合
// ---------------------------------------------------------------------------

/// 把快照携带的图片路径引用重水合进 `messages` 的**最后一条 user 消息**
/// （触发续行的那个 turn）。B 端本机路径语义：按引用重读本地文件；读不到 /
/// 不是图片 → `[图片已失效: <path>]` 占位行追加进 content（诚实降级，不静默、
/// 不炸），不做跨节点字节传输。`refs` 为空（无图 turn / 旧快照）时是 no-op。
/// 已存在同文占位行则跳过（save→load 多次往返不重复堆叠）。
fn rehydrate_last_user_images(messages: &mut [LlmMessage], refs: &[String]) {
    if refs.is_empty() {
        return;
    }
    let Some(last_user) = messages
        .iter_mut()
        .rev()
        .find(|m| m.role == "user" && m.tool_call_id.is_none())
    else {
        return;
    };
    let (images, placeholders) = crate::image_attach::hydrate_image_refs(refs);
    for p in placeholders {
        if !last_user.content.contains(&p) {
            last_user.content.push('\n');
            last_user.content.push_str(&p);
        }
    }
    last_user.images = images;
}

/// （四轮盲审）：从水合后的消息列表按 user 轮派生图片路径引用
/// （`images[].path`，每条 user 消息一项，顺序一致）。保存快照时调用——
/// 传入的 messages 是 build_messages 产物（已水合），派生即快照真相，
/// 不需要调用方额外穿参。
pub(crate) fn derive_image_refs_by_user_turn(messages: &[LlmMessage]) -> Vec<Vec<String>> {
    messages
        .iter()
        .filter(|m| m.role == "user" && m.tool_call_id.is_none())
        .map(|m| m.images.iter().map(|i| i.path.clone()).collect())
        .collect()
}

/// （四轮盲审）：按 user 轮逐条重水合（磁盘恢复路径）。
/// `refs_by_turn[i]` 对应第 i 条 user 消息；条目为空 = 该轮无图（跳过）；
/// 快照条目数少于 user 消息数（手改/损坏）时多出的轮不恢复（诚实缺省）。
/// 占位行与 [`rehydrate_last_user_images`] 同款去重（多次往返不堆叠）。
fn rehydrate_images_by_user_turn(messages: &mut [LlmMessage], refs_by_turn: &[Vec<String>]) {
    if refs_by_turn.is_empty() {
        return;
    }
    let mut turn_idx = 0usize;
    for m in messages.iter_mut() {
        if m.role != "user" || m.tool_call_id.is_some() {
            continue;
        }
        let Some(refs) = refs_by_turn.get(turn_idx) else {
            break; // 快照引用少于 user 轮数：剩余轮诚实缺省
        };
        turn_idx += 1;
        if refs.is_empty() {
            continue;
        }
        let (images, placeholders) = crate::image_attach::hydrate_image_refs(refs);
        for p in placeholders {
            if !m.content.contains(&p) {
                m.content.push('\n');
                m.content.push_str(&p);
            }
        }
        m.images = images;
    }
}

/// F-F（四轮盲审）：vision=no 模型的**消息级**投影（续行恢复
/// 路径对应 loop.rs 的 turn 级 `project_turns_for_no_vision`）。
///
/// 为什么需要：vision=no 投影发生在 build_messages（turn 视图），
/// 续行快照恢复却绕过 build_messages 直接拿 `messages` 调 provider——
/// 内存快照保留了已水合字节、磁盘恢复又按引用重水合，vision=no 模型
/// 接管续行时请求带图 → provider 4xx（正常轮被投影保护、恢复轮裸奔）。
/// 在 `handle_cluster_continuation` 调 LLM 前按 active 模型的 vision
/// 解析结果统一投影：带图消息清空 `images` 并追加占位文本（最后一条
/// user 轮「未发送」、其余「已省略」，与 turn 级投影同语义同措辞）；
/// 已含同文占位则不重复堆叠。文案经
/// [`crate::r#loop::vision_projection_notes`] 单一出口按 source 分叉
/// （通道级判否说通道）。
pub fn project_messages_for_no_vision(
    messages: &mut [LlmMessage],
    source: nemesis_types::capability::VisionSource,
) {
    let (note_current, note_history) = crate::r#loop::vision_projection_notes(source);
    let last_user_pos = messages
        .iter()
        .rposition(|m| m.role == "user" && m.tool_call_id.is_none());
    for (i, m) in messages.iter_mut().enumerate() {
        if m.images.is_empty() {
            continue;
        }
        m.images.clear();
        let note = if Some(i) == last_user_pos {
            note_current
        } else {
            note_history
        };
        if m.content.contains(note) {
            continue;
        }
        if m.content.trim().is_empty() {
            m.content.push_str(note);
        } else {
            m.content.push('\n');
            m.content.push_str(note);
        }
    }
}

// ---------------------------------------------------------------------------
// ContinuationStore -- persists snapshots to disk
// ---------------------------------------------------------------------------

/// Manages on-disk continuation snapshots under `{workspace}/cluster/rpc_cache/`.
pub struct ContinuationStore {
    base_dir: PathBuf,
}

impl ContinuationStore {
    /// Create a new store rooted at the given workspace directory.
    pub fn new(workspace: &std::path::Path) -> Self {
        // 路径唯一依据 = nemesis-path（与 nemesis-cluster ContinuationStore
        // 同一目录，两侧禁止各自 join）。
        let base_dir = nemesis_path::resolve_cluster_rpc_cache_dir_in_workspace(workspace);
        Self { base_dir }
    }

    /// Ensure the storage directory exists.
    fn ensure_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.base_dir)
    }

    /// Save a continuation snapshot to disk.
    pub fn save(&self, snapshot: &ContinuationSnapshot) -> std::io::Result<()> {
        self.ensure_dir()?;
        let path = self.snapshot_path(&snapshot.task_id);
        let json = serde_json::to_string_pretty(snapshot).map_err(std::io::Error::other)?;
        // （对齐）：改原子写。此前裸 std::fs::write 直写
        // 目标——崩溃/断电落在写中 → 半截 JSON 快照，重启后 load 解析失败
        // 被 warn 跳过，该任务续行与 pending 重建静默丢失。同目录的
        // nemesis-cluster 侧 twin store（「快照损坏会导致续行失败，
        // 原子性值得这点开销」）与 task_result_store 均已原子写，唯本 store
        // 漏改。write_file_atomic 的临时名 `.tmp-*` 无.json 扩展名，
        // list_pending / recover_to_manager 不会把崩溃残留误当 pending 任务。
        nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
            .map_err(std::io::Error::other)
    }

    /// Load a continuation snapshot from disk.
    pub fn load(&self, task_id: &str) -> std::io::Result<ContinuationSnapshot> {
        let path = self.snapshot_path(task_id);
        let json = std::fs::read_to_string(&path)?;
        serde_json::from_str(&json).map_err(std::io::Error::other)
    }

    /// Delete a continuation snapshot from disk.
    pub fn delete(&self, task_id: &str) {
        let path = self.snapshot_path(task_id);
        if path.exists()
            && let Err(e) = std::fs::remove_file(&path)
        {
            warn!(
                "[Continuation] Failed to delete continuation snapshot {}: {}",
                task_id, e
            );
        }
    }

    /// Literal-path load by an **already-sanitized** filename stem (scan
    /// paths only: `recover_to_manager` / 目录扫描消费方). BUG-20261106-022
    /// 第二层：stem 若再过 [`Self::snapshot_path`] 的消毒，hash 后缀形态
    /// （78 字符恰中 `is_hash_suffix_form` 判定）会被强制回 hash 分支对
    /// **stem 本身**再哈希——产出与原文件名不同的路径，读/删永远扑空
    /// （hash 形态快照重启后永不能恢复、TTL 清理删盘不掉）。消毒必须只在
    /// 原始 id → 文件名边界发生一次；扫描派生名按字面直用。
    fn load_by_stem(&self, stem: &str) -> std::io::Result<ContinuationSnapshot> {
        let path = self.base_dir.join(format!("{stem}.json"));
        let json = std::fs::read_to_string(&path)?;
        serde_json::from_str(&json).map_err(std::io::Error::other)
    }

    /// Literal-path delete by an already-sanitized filename stem（同
    /// [`Self::load_by_stem`] 的纪律；[`Self::delete`] 只服务原始 id 调用方）。
    fn delete_by_stem(&self, stem: &str) {
        let path = self.base_dir.join(format!("{stem}.json"));
        if path.exists()
            && let Err(e) = std::fs::remove_file(&path)
        {
            warn!(
                "[Continuation] Failed to delete continuation snapshot {}: {}",
                stem, e
            );
        }
    }

    /// List all pending task IDs on disk.
    ///
    /// Scans the cache directory for `.json` files and returns their task IDs
    /// (matching Go's `ListPending` which scans disk on startup).
    ///
    /// 枚举纪律（BUG-20261223-044）：目录缺席（NotFound）= 零挂起静默返回；
    /// 其余打开失败 = warn 后返回已收集部分（空）——调用方是恢复面
    /// （recover_to_manager / 集群重启恢复），不因读不出目录就崩；中途
    /// Err = warn 后按已枚举部分收尾——截断清单可能漏快照（恢复不完整
    /// 可观测），但不虚构、不崩。
    pub fn list_pending(&self) -> Vec<String> {
        let entries = match std::fs::read_dir(&self.base_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                warn!(
                    "[Continuation] 挂起清单目录读取失败（{}）：{e}——按零挂起处理",
                    self.base_dir.display()
                );
                return Vec::new();
            }
        };
        list_pending_in(entries)
    }

    /// Recover all continuation snapshots from disk into the manager's
    /// in-memory map.
    ///
    /// Scans the cache directory for `.json` files, deserializes each one,
    /// and populates the in-memory continuations so they can be resumed.
    /// Returns the number of snapshots recovered.
    pub fn recover_to_manager(&self, manager: &ContinuationManager) -> usize {
        let task_ids = self.list_pending();
        let mut recovered = 0;

        for task_id in &task_ids {
            // Skip if already in memory
            if manager.has_continuation_sync(task_id) {
                continue;
            }

            match self.load_by_stem(task_id) {
                Ok(snapshot) => {
                    let mut messages: Vec<LlmMessage> = match serde_json::from_str(
                        &snapshot.messages,
                    ) {
                        Ok(m) => m,
                        Err(e) => {
                            warn!(
                                "[Continuation] Failed to deserialize messages for snapshot {}: {}",
                                task_id, e
                            );
                            continue;
                        }
                    };
                    // （多模态）：磁盘快照不带图片字节（保存时已剥离）。
                    // 优先按每轮引用逐 user 轮重水合（多轮带图会话更早
                    // 轮的图不再丢）；空（旧快照）回退单层 image_refs 语义。
                    if snapshot.image_refs_by_user_turn.is_empty() {
                        rehydrate_last_user_images(&mut messages, &snapshot.image_refs);
                    } else {
                        rehydrate_images_by_user_turn(
                            &mut messages,
                            &snapshot.image_refs_by_user_turn,
                        );
                    }

                    // 中断安全重放——恢复时检测
                    // 挂起 tool_use（有 tool call 无对应 tool result），合成
                    // 显式 interrupted 结果回灌（前缀对齐
                    // merge_real_tool_result 的占位识别——真实结果到达时按
                    // 既有纪律**替换**折算）。恢复本身不自动续行 LLM：续行
                    // 仍由回调/恢复轮询驱动；真实结果不可达时快照带上诚实
                    // interrupted 注记，等下一条用户消息自然继续。工具本身
                    // 永不静默重放。
                    let (messages, interrupted_ids) =
                        crate::interrupt_replay::synthesize_interrupted_results(messages);
                    if !interrupted_ids.is_empty() {
                        warn!(
                            task_id = %task_id,
                            pending = ?interrupted_ids,
                            "[Continuation] 快照恢复：{} 个未完成工具调用已折算为 interrupted（存在未完成工具，恢复态不自动续行，待回调/用户消息确认继续）",
                            interrupted_ids.len()
                        );
                        // 折算写回盘上快照（best-effort）——重启/再恢复读到
                        // 的都是折算后真相。元数据不变，messages 原地换血。
                        if let Ok(json) = serde_json::to_string(&messages) {
                            let mut healed = snapshot.clone();
                            healed.messages = json;
                            if let Err(e) = self.save(&healed) {
                                warn!(
                                    "[Continuation] interrupted 折算写回失败（内存态已折算，盘上留旧快照）: {e}"
                                );
                            }
                        }
                    }

                    // Create ready continuation data (loaded from disk, so already complete)
                    let ready = Arc::new(Notify::new());
                    let ready_flag = Arc::new(AtomicBool::new(true));

                    let cont_data = Arc::new(ContinuationData {
                        messages,
                        tool_call_id: snapshot.tool_call_id,
                        channel: snapshot.channel,
                        chat_id: snapshot.chat_id,
                        session_key: snapshot.session_key,
                        peer_id: snapshot.peer_id,
                        image_refs: snapshot.image_refs,
                        image_refs_by_user_turn: snapshot.image_refs_by_user_turn,
                        ready,
                        ready_flag,
                    });

                    manager.insert_continuation_sync(task_id.clone(), cont_data);
                    // 相位机——恢复完成 → Restored（非法转移 loud 拒绝；
                    // 失败只 warn 不回滚恢复——折算已注入，相位在确认续行时
                    // 还有一道闸兜底）。
                    if let Err(e) = manager.mark_restored(task_id) {
                        warn!(task_id = %task_id, "[Continuation] 相位机标记 Restored 失败: {e}");
                    }
                    recovered += 1;
                    info!(
                        "[Continuation] Recovered continuation snapshot from disk: task_id={}",
                        task_id
                    );
                }
                Err(e) => {
                    warn!(
                        "[Continuation] Failed to load continuation snapshot {}: {}",
                        task_id, e
                    );
                }
            }
        }

        if recovered > 0 {
            info!(
                "[Continuation] Recovered {} continuation snapshots from disk",
                recovered
            );
        }

        recovered
    }

    /// List task IDs whose disk snapshot is older than `max_age` (mtime-based).
    ///
    /// snapshots whose callback never arrives (peer died, task
    /// lost mid-flight) used to accumulate in `cluster/rpc_cache/` forever —
    /// the write side had no retention counterpart. The caller
    /// (`ContinuationManager::cleanup_old_snapshots`) evicts both the file
    /// and the in-memory twin. Mtime (not the in-file `created_at` field) is
    /// the clock: every save rewrites the file, so mtime == last write.
    pub fn stale_task_ids(&self, max_age: Duration) -> Vec<String> {
        // BUG-20261124-047：时钟早于 epoch+max_age（无 RTC 虚机/容器时钟漂移、
        // CMOS 电池归零）时裸减 panic——checked_sub 拿不到 cutoff 保守返回空
        // （不判 stale，不逐出），与 skills installer 同款防御先例一致。
        let Some(cutoff) = std::time::SystemTime::now().checked_sub(max_age) else {
            return Vec::new();
        };
        let mut stale = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.base_dir) else {
            return stale;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.extension().map(|e| e == "json").unwrap_or(false) {
                continue;
            }
            let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            if modified < cutoff
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                stale.push(stem.to_string());
            }
        }
        stale
    }

    /// Sweep crash-orphaned `.tmp-` atomic-write residue older than `grace`.
    ///
    /// `write_file_atomic` 的错误路径自清理临时文件，但
    /// 进程崩溃/断电留在 create↔rename 窗口时孤儿永存——所有 `.json` 过滤
    /// 的扫描路径（本 store 的 list_pending / stale_task_ids 刻意如此，
    /// 靠扩展名过滤防误判 pending）都无视它，此前没有任何路径能删掉它。
    /// 固定宽限（远超在写临时文件毫秒~秒级生命周期）保证绝不误删并发在写
    /// 临时文件；刚崩出来的新鲜孤儿留到下一轮 sweep。单文件失败
    /// warn-and-continue：卫生清扫不因单文件中断。返回删除数。
    pub fn sweep_stale_tmp_orphans(&self, grace: std::time::Duration) -> usize {
        // BUG-20261124-047 同族：时钟漂移到 epoch 前时裸减 panic——
        // checked_sub 拿不到 cutoff 则跳过本轮清扫（保守不删）。
        let Some(cutoff) = std::time::SystemTime::now().checked_sub(grace) else {
            return 0;
        };
        let mut removed = 0;
        let Ok(entries) = std::fs::read_dir(&self.base_dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_tmp = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(nemesis_utils::ATOMIC_TMP_PREFIX));
            if !is_tmp {
                continue;
            }
            let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            if modified >= cutoff {
                continue; // 在写或新鲜孤儿——保留，下轮再说
            }
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(e) => warn!(
                    path = %path.display(),
                    error = %e,
                    "[Continuation] Failed to delete stale tmp orphan（下轮 sweep 重试）"
                ),
            }
        }
        removed
    }

    fn snapshot_path(&self, task_id: &str) -> PathBuf {
        // SAN-02：task_id 可能模型影响（cluster_rpc args）——路径成分前
        // 白名单消毒（真实 `task_*`/`bg_*` id 映射不变）。
        self.base_dir.join(format!(
            "{}.json",
            nemesis_utils::sanitize::sanitize_path_segment(task_id)
        ))
    }
}

// ---------------------------------------------------------------------------
// ContinuationManager -- in-memory + disk dual-write
// ---------------------------------------------------------------------------

/// (devtool-upgrade)：后台 subagent 任务 ID 统一前缀。
/// 生成端 = [`next_bg_spawn_task_id`]（本模块单一真相源），恢复端 =
/// [`ContinuationManager::list_bg_spawn_pending_sync`]（按前缀筛 pending
/// 快照）。统一定义，防两端漂移。
pub const BG_SPAWN_TASK_PREFIX: &str = "bg_";

/// 后台 subagent 任务 ID 单一真相源：`{BG_SPAWN_TASK_PREFIX}{millis}_{seq}`。
///
/// 计数器必须是进程级单例——曾经 agent_factory 的主 spawn（shared.rs）与
/// 项目 spawn（project.rs）两路各持一份 per-file `static BG_SPAWN_COUNTER`，
/// 两路在同一毫秒内各派发一个后台子代理且计数值相等（重启后首派 = 0 对
/// 0）时产出同一 task_id；`bg_park` 的注册槽是 `HashMap::insert` 覆盖语义，
/// 同 id 第二注册会把第一任务的投递目标（session_key/chat_id）覆盖成第二
/// 任务的父亲会话——完成回灌时结果跨会话串台（BUG-20261123-014）。时间戳
/// 只有 1ms 粒度，同毫秒消歧的唯一裁决者就是计数器：命名空间全局唯一性由
/// 「单一计数器」承载，不由时间戳承载。恢复端只按前缀筛（`starts_with`），
/// 不解析 millis/counter——本函数是唯一取号入口，新增 spawn 面禁止自持
/// 计数器。
pub fn next_bg_spawn_task_id() -> String {
    static BG_SPAWN_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "{}{}_{}",
        BG_SPAWN_TASK_PREFIX,
        chrono::Utc::now().timestamp_millis(),
        BG_SPAWN_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    )
}

/// Manages continuation snapshots with the save-barrier pattern.
///
/// This is the main entry point for the continuation system.
/// It holds an in-memory cache of active continuations and an optional
/// disk store for persistence across restarts.
/// 续行执行期的会话级在途标记（RAII）。持有期间
/// [`ContinuationManager::has_inflight_work`] 对该会话返回 true；drop
/// （含 panic 展开、`?` 早退）自动清除，不会把会话永久锁死。
pub(crate) struct ContinuationInflightGuard<'a> {
    manager: &'a ContinuationManager,
    session_key: String,
}

impl Drop for ContinuationInflightGuard<'_> {
    fn drop(&mut self) {
        let mut set = self
            .manager
            .inflight_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set.remove(&self.session_key);
    }
}

/// 单飞闸·task 认领 RAII guard（BUG-20261115-022）：drop 即释放认领
/// （含 panic 展开）。
///
/// 认领（[`ContinuationManager::claim_handling`]）到收口
/// （[`ContinuationManager::finish_handling`]）之间横跨整个 LLM 续行——
/// 跑在无人 watch 的 `tokio::spawn` 里，可达数分钟。裸 HashSet insert 在
/// panic 路径上把 task_id 永久留在闸内：该任务重投递恒被「已有在途处理」
/// 诚实跳过、快照永不回收、快照在册臂把
/// [`ContinuationManager::has_inflight_work`] 恒 true——该会话
/// rewind/undo/redo/fork 永久拒绝（重启才自愈，运行期不治）。与
/// [`ContinuationInflightGuard`]（会话维）同构：busy guard（panic 展开
/// 兜底释放）→ claim（本 guard）→ inflight（RAII）三道闸防御姿态一致。
/// 与显式 release_handling / finish_handling 双释放幂等无害
/// （HashSet::remove no-op）——所有 claim 点必须配对本 guard。
pub(crate) struct ContinuationClaimGuard<'a> {
    manager: &'a ContinuationManager,
    task_id: String,
}

impl<'a> ContinuationClaimGuard<'a> {
    pub(crate) fn new(manager: &'a ContinuationManager, task_id: &str) -> Self {
        Self {
            manager,
            task_id: task_id.to_string(),
        }
    }
}

impl Drop for ContinuationClaimGuard<'_> {
    fn drop(&mut self) {
        let mut set = self
            .manager
            .handling
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set.remove(&self.task_id);
    }
}

pub struct ContinuationManager {
    /// In-memory continuation data: task_id -> data.
    continuations: Mutex<HashMap<String, Arc<ContinuationData>>>,
    /// Optional disk store for persistence.
    /// 磁盘快照存储（生产 = Some；`new` 测试路径 = None）。
    /// `pub(crate)`：bus.rs（兄弟模块）的续行回主路交接需要读盘判定
    /// final_persisted 幂等闸与打标（2026-11-12）。
    pub(crate) disk_store: Option<ContinuationStore>,
    /// Timeout for waiting on the save barrier.
    barrier_timeout: Duration,
    /// 单飞闸（发现 F 真机根修）：正在处理续行的 task_id 集合。
    /// 进程内存态——崩溃即随进程消失，这正是期望行为：磁盘快照保留到最终
    /// 回复持久化后，崩溃后 [`ContinuationStore::recover_to_manager`]
    /// 仍可从盘上恢复。
    handling: std::sync::Mutex<std::collections::HashSet<String>>,
    /// 快照恢复相位机
    /// `checkpoint→restored→confirmed`（非法转移 loud 拒绝，见
    /// [`crate::interrupt_replay::validate_restore_transition`]）。键缺省 =
    /// Checkpoint（存活快照的出厂相位）。进程内存态，随快照回收清理。
    restore_phases: std::sync::Mutex<HashMap<String, crate::interrupt_replay::RestorePhase>>,
    /// 续行执行中的会话键集合。`handling` 只存 task_id，
    /// 从 task_id 找不回 session_key——history gate（rewind/undo/redo/fork）
    /// 需要按会话查「有没有续行正在写历史」，必须有会话维度的独立标记。
    /// 进程内存态：崩溃即消失，与 handling 同语义（磁盘快照兜底恢复）。
    inflight_sessions: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl ContinuationManager {
    /// Create a new continuation manager without disk persistence.
    pub fn new() -> Self {
        Self {
            continuations: Mutex::new(HashMap::new()),
            disk_store: None,
            barrier_timeout: Duration::from_secs(5),
            handling: std::sync::Mutex::new(std::collections::HashSet::new()),
            restore_phases: std::sync::Mutex::new(HashMap::new()),
            inflight_sessions: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// Create a new continuation manager with disk persistence.
    ///
    /// Automatically scans the disk cache directory for any persisted
    /// continuation snapshots and loads them into memory (matching Go's
    /// `ListPending` disk scan on startup).
    pub fn with_disk_store(workspace: &std::path::Path) -> Self {
        let disk_store = ContinuationStore::new(workspace);
        let manager = Self {
            continuations: Mutex::new(HashMap::new()),
            disk_store: Some(disk_store),
            barrier_timeout: Duration::from_secs(5),
            handling: std::sync::Mutex::new(std::collections::HashSet::new()),
            restore_phases: std::sync::Mutex::new(HashMap::new()),
            inflight_sessions: std::sync::Mutex::new(std::collections::HashSet::new()),
        };
        // Recover any pending snapshots from disk
        if let Some(ref store) = manager.disk_store {
            store.recover_to_manager(&manager);
        }
        manager
    }

    /// Set the barrier timeout (default: 5 seconds).
    pub fn set_barrier_timeout(&mut self, timeout: Duration) {
        self.barrier_timeout = timeout;
    }

    /// Save a continuation snapshot (memory + disk dual-write).
    ///
    /// （多模态）：无图调用的兼容入口（签名不动），等价于
    /// [`Self::save_continuation_with_images`] 传空引用。
    ///
    /// This method implements the save-barrier pattern:
    /// 1. Create `ContinuationData` with an open `ready` Notify.
    /// 2. Insert into the in-memory map (loaders will see the entry but wait on `ready`).
    /// 3. Persist to disk.
    /// 4. Close the `ready` Notify (waking any waiting loaders).
    pub async fn save_continuation(
        &self,
        task_id: &str,
        messages: Vec<LlmMessage>,
        tool_call_id: &str,
        channel: &str,
        chat_id: &str,
        session_key: &str,
        peer_id: &str,
    ) {
        self.save_continuation_with_images(
            task_id,
            messages,
            tool_call_id,
            channel,
            chat_id,
            session_key,
            peer_id,
            &[],
        )
        .await;
    }

    /// （多模态）：带图片路径引用的续行快照保存（memory + disk 双写）。
    ///
    /// 内存侧 `ContinuationData.messages` 原样保存（同进程续行字节级无损，
    /// 已水合的图片字节保留）；磁盘侧 `ContinuationSnapshot.messages` 序列化
    /// 前剥离每条消息的 `images`（base64 字节不落盘），只落 `image_refs`
    /// 路径引用，加载时重水合。
    #[allow(clippy::too_many_arguments)]
    pub async fn save_continuation_with_images(
        &self,
        task_id: &str,
        messages: Vec<LlmMessage>,
        tool_call_id: &str,
        channel: &str,
        chat_id: &str,
        session_key: &str,
        peer_id: &str,
        image_refs: &[String],
    ) {
        let ready = Arc::new(Notify::new());
        let ready_flag = Arc::new(AtomicBool::new(false));

        // （四轮盲审）：按 user 轮派生图片引用快照字段——
        // messages 是 build_messages 产物（已水合），从 `images[].path`
        // 派生即快照真相，无需调用方额外穿参。
        let image_refs_by_user_turn = derive_image_refs_by_user_turn(&messages);

        let cont_data = Arc::new(ContinuationData {
            messages: messages.clone(),
            tool_call_id: tool_call_id.to_string(),
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
            session_key: session_key.to_string(),
            peer_id: peer_id.to_string(),
            image_refs: image_refs.to_vec(),
            image_refs_by_user_turn: image_refs_by_user_turn.clone(),
            ready: ready.clone(),
            ready_flag: ready_flag.clone(),
        });

        // Step 1: Insert into memory (ready not yet notified).
        {
            let mut conts = self.continuations.lock().await;
            conts.insert(task_id.to_string(), cont_data);
        }

        // Step 2: Persist to disk (strip image bytes, keep path refs).
        if let Some(ref store) = self.disk_store {
            let stripped: Vec<LlmMessage> = messages
                .iter()
                .map(|m| {
                    let mut m = m.clone();
                    if !m.images.is_empty() {
                        m.images = Vec::new();
                    }
                    m
                })
                .collect();
            let messages_json = serde_json::to_string(&stripped).unwrap_or_else(|e| {
                warn!(
                    "[Continuation] Failed to serialize messages for continuation: {}",
                    e
                );
                "[]".to_string()
            });
            let snapshot = ContinuationSnapshot {
                task_id: task_id.to_string(),
                messages: messages_json,
                tool_call_id: tool_call_id.to_string(),
                channel: channel.to_string(),
                chat_id: chat_id.to_string(),
                session_key: session_key.to_string(),
                peer_id: peer_id.to_string(),
                image_refs: image_refs.to_vec(),
                image_refs_by_user_turn,
                created_at: chrono::Local::now().to_rfc3339(),
                final_persisted: false,
            };
            if let Err(e) = store.save(&snapshot) {
                warn!(
                    "[Continuation] Failed to persist continuation snapshot to disk: {}",
                    e
                );
            }
        }

        // Step 3: Mark as ready and notify waiters.
        ready_flag.store(true, Ordering::Release);
        ready.notify_waiters();
        info!(
            "[Continuation] Continuation snapshot saved (memory + disk): task_id={}",
            task_id
        );
    }

    /// Load a continuation snapshot, trying memory first (with save-barrier wait),
    /// then falling back to disk.
    pub async fn load_continuation(&self, task_id: &str) -> Option<ContinuationData> {
        // Try memory with save-barrier.
        if let Some(data) = self.wait_for_continuation(task_id).await {
            return Some(data);
        }

        // Fall back to disk.
        self.try_load_from_disk(task_id).await
    }

    /// Wait for a continuation to be ready in memory.
    ///
    /// If the entry exists but `ready` hasn't been notified yet, we wait
    /// up to `barrier_timeout` for the data to be populated.
    /// If the entry doesn't exist at all, we retry with short sleeps
    /// until the timeout expires (covers the race where the callback
    /// arrives before the snapshot is registered).
    async fn wait_for_continuation(&self, task_id: &str) -> Option<ContinuationData> {
        let deadline = tokio::time::Instant::now() + self.barrier_timeout;

        loop {
            {
                let conts = self.continuations.lock().await;
                if let Some(data) = conts.get(task_id) {
                    // Entry exists. Check if already ready (non-blocking).
                    if data.ready_flag.load(Ordering::Acquire) {
                        return Some(ContinuationData {
                            messages: data.messages.clone(),
                            tool_call_id: data.tool_call_id.clone(),
                            channel: data.channel.clone(),
                            chat_id: data.chat_id.clone(),
                            session_key: data.session_key.clone(),
                            peer_id: data.peer_id.clone(),
                            image_refs: data.image_refs.clone(),
                            image_refs_by_user_turn: data.image_refs_by_user_turn.clone(),
                            ready: data.ready.clone(),
                            ready_flag: data.ready_flag.clone(),
                        });
                    }

                    let ready = data.ready.clone();
                    let ready_flag = data.ready_flag.clone();
                    drop(conts); // Release lock before awaiting.

                    // Double-check after releasing lock (save might have completed).
                    if ready_flag.load(Ordering::Acquire) {
                        let conts = self.continuations.lock().await;
                        return conts.get(task_id).map(|arc| ContinuationData {
                            messages: arc.messages.clone(),
                            tool_call_id: arc.tool_call_id.clone(),
                            channel: arc.channel.clone(),
                            chat_id: arc.chat_id.clone(),
                            session_key: arc.session_key.clone(),
                            peer_id: arc.peer_id.clone(),
                            image_refs: arc.image_refs.clone(),
                            image_refs_by_user_turn: arc.image_refs_by_user_turn.clone(),
                            ready: arc.ready.clone(),
                            ready_flag: arc.ready_flag.clone(),
                        });
                    }

                    // Wait for ready with remaining timeout.
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        warn!(
                            "[Continuation] Continuation ready timeout, falling back to disk: task_id={}",
                            task_id
                        );
                        return None;
                    }

                    // Use tokio::select! to wait with a timeout.
                    let notified = tokio::select! {
                        _ = ready.notified() => true,
                        _ = tokio::time::sleep(remaining) => false,
                    };

                    if notified || ready_flag.load(Ordering::Acquire) {
                        // Data is ready. Read it.
                        let conts = self.continuations.lock().await;
                        return conts.get(task_id).map(|arc| ContinuationData {
                            messages: arc.messages.clone(),
                            tool_call_id: arc.tool_call_id.clone(),
                            channel: arc.channel.clone(),
                            chat_id: arc.chat_id.clone(),
                            session_key: arc.session_key.clone(),
                            peer_id: arc.peer_id.clone(),
                            image_refs: arc.image_refs.clone(),
                            image_refs_by_user_turn: arc.image_refs_by_user_turn.clone(),
                            ready: arc.ready.clone(),
                            ready_flag: arc.ready_flag.clone(),
                        });
                    } else {
                        warn!(
                            "[Continuation] Continuation ready timeout, falling back to disk: task_id={}",
                            task_id
                        );
                        return None;
                    }
                }
            }

            // Entry doesn't exist yet. Short sleep and retry.
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }

            let sleep_duration = remaining.min(Duration::from_millis(10));
            tokio::time::sleep(sleep_duration).await;
        }
    }

    /// Try to load a continuation snapshot from disk (restart recovery path).
    async fn try_load_from_disk(&self, task_id: &str) -> Option<ContinuationData> {
        let store = self.disk_store.as_ref()?;
        let snapshot = store.load(task_id).ok()?;

        let mut messages: Vec<LlmMessage> = serde_json::from_str(&snapshot.messages).ok()?;
        // （多模态）：磁盘快照不带图片字节，按路径引用重水合（失效 → 占位）。
        // 优先按每轮引用逐 user 轮重水合；空（旧快照）回退单层语义。
        if snapshot.image_refs_by_user_turn.is_empty() {
            rehydrate_last_user_images(&mut messages, &snapshot.image_refs);
        } else {
            rehydrate_images_by_user_turn(&mut messages, &snapshot.image_refs_by_user_turn);
        }

        let ready_flag = Arc::new(AtomicBool::new(true)); // Already ready from disk
        Some(ContinuationData {
            messages,
            tool_call_id: snapshot.tool_call_id,
            channel: snapshot.channel,
            chat_id: snapshot.chat_id,
            session_key: snapshot.session_key,
            peer_id: snapshot.peer_id,
            image_refs: snapshot.image_refs,
            image_refs_by_user_turn: snapshot.image_refs_by_user_turn,
            ready: Arc::new(Notify::new()),
            ready_flag,
        })
    }

    /// Remove a continuation from memory and disk.
    /// Mirrors Go's cleanup in `handleClusterContinuation` which deletes
    /// both the in-memory map entry and the disk snapshot.
    pub async fn remove_continuation(&self, task_id: &str) {
        {
            let mut conts = self.continuations.lock().await;
            conts.remove(task_id);
        }
        // Delete the disk snapshot as well to prevent unbounded disk growth.
        // Mirrors Go's: store.Delete(taskID).
        if let Some(ref store) = self.disk_store {
            store.delete(task_id);
        }
        // 内存条目没了 → 相位记录同步清理（防陈旧相位挡后续生命周期）。
        self.clear_phase(task_id);
    }

    /// 单飞闸·认领（发现 F 真机根修）：认领该任务的续行处理权。
    /// 返回 `false` = 已有在途处理（重复回调诚实跳过）。
    ///
    /// 必须在加载**之前**认领：磁盘快照现在保留到收口（[`Self::finish_handling`]），
    /// 重复回调会经 `try_load_from_disk` 盘上回退命中——没有认领闸就会双路处理、
    /// 双份回复。闸本身是进程内存态，崩溃即消失（期望行为：磁盘快照在崩溃场景
    /// 下必须存活，供重启后 `recover_to_manager` 捞回）。
    pub async fn claim_handling(&self, task_id: &str) -> bool {
        let mut set = self.handling.lock().unwrap_or_else(|e| e.into_inner());
        set.insert(task_id.to_string())
    }

    /// 单飞闸·放行：认领后决定不处理的提前返回路径调用（如快照加载未命中）。
    pub async fn release_handling(&self, task_id: &str) {
        let mut set = self.handling.lock().unwrap_or_else(|e| e.into_inner());
        set.remove(task_id);
    }

    /// 该会话是否有集群续行在途（两个窗口任一命中即 true）：
    /// ① 任务已派发、回调未回——快照仍在册（continuations map 记着
    /// session_key）；② 回调已到、续行执行中（inflight_sessions 记着
    /// session_key；`handling` 只存 task_id 找不回会话，必须独立标记）。
    /// history gate（rewind/undo/redo/fork）据此诚实拒绝，防续行写历史
    /// （append chat_log + 保存会话）与截断/回退竞争。
    pub async fn has_inflight_work(&self, session_key: &str) -> bool {
        if session_key.is_empty() {
            return false;
        }
        if self
            .inflight_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(session_key)
        {
            return true;
        }
        self.continuations
            .lock()
            .await
            .values()
            .any(|c| c.session_key == session_key)
    }

    /// 标记某会话有续行正在执行，返回 RAII guard（drop 即清，
    /// 覆盖全部 return 路径）。空 session_key（非会话路径）不打标记——gate
    /// 只按会话拒绝，空键无从关联。同步锁：Drop 不能 await。
    pub(crate) fn mark_inflight_session(&self, session_key: &str) -> ContinuationInflightGuard<'_> {
        if !session_key.is_empty() {
            let mut set = self
                .inflight_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            set.insert(session_key.to_string());
        }
        ContinuationInflightGuard {
            manager: self,
            session_key: session_key.to_string(),
        }
    }

    /// 单飞闸·收口 + 快照回收（发现 F 真机根修）：最终回复已持久化，
    /// 此刻才回收内存条目与磁盘快照。
    ///
    /// 原实现在续行处理开头（加载完成后立即）整删内存+盘——回调到达到回复落盘
    /// 之间的高危窗口（LLM 续行 10s-数分钟）里磁盘安全网已被自己拆掉，窗口内
    /// 崩溃 = 续行永久丢失（真机两轮复现：快照在处理启动 0.3s 内从盘上消失，
    /// 重启后无物可恢复）。
    pub async fn finish_handling(&self, task_id: &str) {
        self.release_handling(task_id).await;
        self.remove_continuation(task_id).await;
        // 快照已回收 → 相位记录一并清理（同 task_id 复用极罕见，但
        // 留着旧相位会让下一次生命周期撞上「Confirmed → *」非法转移）。
        self.clear_phase(task_id);
    }

    // -----------------------------------------------------------------------
    // 快照恢复相位机
    // -----------------------------------------------------------------------

    /// 相位转移（严格校验）。键缺省 = Checkpoint（存活快照出厂相位）；
    /// 非法转移 loud `Err`，调用方诚实停车不静默续行。
    fn advance_phase(
        &self,
        task_id: &str,
        to: crate::interrupt_replay::RestorePhase,
    ) -> Result<(), String> {
        let mut phases = self
            .restore_phases
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let from = phases
            .get(task_id)
            .copied()
            .unwrap_or(crate::interrupt_replay::RestorePhase::Checkpoint);
        crate::interrupt_replay::validate_restore_transition(from, to)?;
        phases.insert(task_id.to_string(), to);
        Ok(())
    }

    /// 标记快照已从中断中恢复（recover_to_manager 回载成功后调用）。
    pub fn mark_restored(&self, task_id: &str) -> Result<(), String> {
        self.advance_phase(task_id, crate::interrupt_replay::RestorePhase::Restored)
    }

    /// 确认续行（handle_cluster_continuation 的第三道闸——单飞闸/
    /// final_persisted 之后的相位校验；非法转移 loud 拒绝）。
    pub fn confirm_continuation(&self, task_id: &str) -> Result<(), String> {
        self.advance_phase(task_id, crate::interrupt_replay::RestorePhase::Confirmed)
    }

    /// BUG-20261115-022：重投递时相位滞留 [`RestorePhase::Confirmed`] 的
    /// 死前任回退——回退到 Checkpoint 以允许重新确认。
    ///
    /// claim RAII（[`ContinuationClaimGuard`]）保证抵达 1b 闸的重投递必然
    /// 没有活体处理者（活体持 claim，本轮 claim 不可能成功）；此时相位仍
    /// 是 Confirmed = 前任处理者在 confirm→finish 窗口 panic 死亡。按进程
    /// 崩溃恢复同语义处理（recover_to_manager 把盘上快照同样回落
    /// Checkpoint 重放），否则快照永不回收、`has_inflight_work` 快照在册
    /// 臂恒 true——该会话 rewind/undo/redo/fork 永久拒绝。
    /// 仅 Confirmed 回退（Checkpoint/Restored 是合法前置相位，confirm 照常
    /// 通过）；返回是否发生回退（调用方 warn 留痕）。
    pub fn rollback_confirmed_phase(&self, task_id: &str) -> bool {
        let mut phases = self
            .restore_phases
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if phases.get(task_id) == Some(&crate::interrupt_replay::RestorePhase::Confirmed) {
            phases.insert(
                task_id.to_string(),
                crate::interrupt_replay::RestorePhase::Checkpoint,
            );
            true
        } else {
            false
        }
    }

    /// 清除相位记录（快照回收时）。
    fn clear_phase(&self, task_id: &str) {
        let mut phases = self
            .restore_phases
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        phases.remove(task_id);
    }

    /// Check whether a continuation exists in memory.
    pub async fn has_continuation(&self, task_id: &str) -> bool {
        let conts = self.continuations.lock().await;
        conts.contains_key(task_id)
    }

    /// TTL cleanup: remove continuations older than `max_age` from BOTH the
    /// disk store and the in-memory map.
    ///
    /// A continuation waiting longer than the TTL is dead by construction —
    /// the outer RPC timeout ceiling is 60 minutes, so nothing legitimately
    /// in-flight can be days old; what's left is a callback that never comes
    /// (peer died, task lost) and would otherwise leak on disk forever and,
    /// after a restart, get re-recovered into memory by `recover_to_manager`.
    /// Mirrors the SessionStore 7-day TTL (`cleanup_old_sessions`) and the
    /// nemesis-cluster `ContinuationStore::cleanup_old` semantics (same
    /// directory, other implementation). No-op without a disk store.
    /// Returns the number of entries removed（快照 + `.tmp-` 崩溃残留孤儿，
    /// 后者走固定宽限与 max_age 无关）.
    pub async fn cleanup_old_snapshots(&self, max_age: Duration) -> usize {
        let Some(store) = self.disk_store.as_ref() else {
            return 0;
        };
        let stale = store.stale_task_ids(max_age);
        for stem in &stale {
            // BUG-20261106-022：内存键是**原始 task_id**（save_continuation
            // 原样入键；recover_to_manager 按文件名 stem 回载）——本循环拿到
            // 的是消毒后文件名 stem。task_id 含白名单外字符（`/`、`:`、空格、
            // >80 字符；SAN-02：cluster_rpc args 模型可影响）时 sanitize(id)
            // ≠ id，按 stem 直删永远 miss：TTL 清理删得掉盘上文件、删不掉
            // 内存快照（含完整对话 JSON，重启前无界驻留）。改按
            // 「sanitize(内存键) == stem」匹配——save 侧原键经消毒命中，
            // recover 侧 stem 键经消毒幂等性同样命中；身份映射（真实 id 族）
            // 退化为精确匹配，行为不变。SessionStore cleanup 的「从 JSON
            // 内容取原键」范本在此不适用（stale_task_ids 只扫目录不读内容），
            // 匹配式删除是等价收口。
            {
                let mut conts = self.continuations.lock().await;
                let doomed: Vec<String> = conts
                    .keys()
                    .filter(|k| nemesis_utils::sanitize::sanitize_path_segment(k) == stem.as_str())
                    .cloned()
                    .collect();
                for k in &doomed {
                    conts.remove(k);
                    // 相位记录一并清理（remove_continuation 同款不变量：条目
                    // 消亡 = 相位消亡。TTL 清扫绕过 remove_continuation 直删，
                    // 漏清会让重启恢复过（mark_restored 已插入 Restored）却
                    // 等不到回调的任务在 restore_phases 里永久泄漏——
                    // finish_handling 注释明示陈旧相位是「Confirmed → *」
                    // 非法转移陷阱，此处为同族收口。
                    self.clear_phase(k);
                }
            }
            store.delete_by_stem(stem);
        }
        let tmp_removed = store.sweep_stale_tmp_orphans(nemesis_utils::ATOMIC_TMP_ORPHAN_GRACE);
        if tmp_removed > 0 {
            info!(
                tmp_removed,
                "[Continuation] Swept stale tmp orphans from rpc_cache"
            );
        }
        stale.len() + tmp_removed
    }

    /// Check whether a continuation exists in memory (synchronous).
    ///
    /// Uses `try_lock()` — never blocks the thread, never touches the tokio
    /// runtime, so it is safe to call from a sync fn (`with_disk_store` at
    /// gateway startup) even though that runs on the async gateway thread.
    /// The prior `blocking_lock()` panicked there ("Cannot block the current
    /// thread from within a runtime"). At boot the map is uncontended, so
    /// `try_lock` succeeds; on the rare contended miss it returns `false` and
    /// the async wait path falls back to the disk store (source of truth).
    pub fn has_continuation_sync(&self, task_id: &str) -> bool {
        match self.continuations.try_lock() {
            Ok(g) => g.contains_key(task_id),
            Err(_) => false,
        }
    }

    /// Insert a continuation into the in-memory map (synchronous).
    ///
    /// Used during disk recovery at startup (`recover_to_manager` at boot).
    /// See `has_continuation_sync` for why `try_lock()` (not `blocking_lock()`)
    /// is the correct sync entry here. A failed acquisition is skipped — the
    /// entry remains on disk and is picked up lazily by the async wait path.
    pub fn insert_continuation_sync(&self, task_id: String, data: Arc<ContinuationData>) {
        if let Ok(mut g) = self.continuations.try_lock() {
            g.insert(task_id, data);
        }
    }

    /// (devtool-upgrade)：同步列出后台 subagent 的 pending 快照
    /// task_id（[`BG_SPAWN_TASK_PREFIX`] 前缀）。**只读不删** —— 调用方
    /// （gateway 适配器启动期）把这些 id 以 `subagent_continuation:{id}` 的
    /// 诚实丢失回执注入 bus，续行路径（handle_cluster_continuation）加载
    /// 快照、以 error 结果续行 LLM 让卡住的会话解锁，完成后自行
    /// remove_continuation 清理。
    ///
    /// 同步入口（LifecycleService::start 是 sync fn）：内存 map 走
    /// `try_lock()`（同 `has_continuation_sync` 先例 —— 启动期无争用；
    /// 偶发争用回退磁盘清单，磁盘为权威依据）。
    pub fn list_bg_spawn_pending_sync(&self) -> Vec<String> {
        if let Ok(g) = self.continuations.try_lock() {
            return g
                .keys()
                .filter(|k| k.starts_with(BG_SPAWN_TASK_PREFIX))
                .cloned()
                .collect();
        }
        if let Some(ref store) = self.disk_store {
            store
                .list_pending()
                .into_iter()
                .filter(|k| k.starts_with(BG_SPAWN_TASK_PREFIX))
                .collect()
        } else {
            Vec::new()
        }
    }
}

impl Default for ContinuationManager {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// handle_cluster_continuation -- the core continuation handler
// ---------------------------------------------------------------------------

/// Persist a continuation's final assistant reply to BOTH stores, store-first.
///
/// Order matters (self-heal regression fix): `get_or_create` may
/// REBUILD a missing store entry by replaying the jsonl chat_log
/// (`SessionStore::rebuild_from_chat_log`). If the chat_log append ran FIRST,
/// the rebuild would already contain this final reply and `add_message` would
/// append it a SECOND time — a duplicated assistant turn in the model's
/// context. Store-first mirrors the normal AgentLoop turn-end path (store
/// persist, then chat_log append), so rebuild and append can never see the
/// same row twice. Extracted from `handle_cluster_continuation` step 6 so the
/// ordering contract is unit-testable in isolation.
pub(crate) fn persist_final_reply(
    store: Option<&SessionStore>,
    session_key: &str,
    model: &str,
    final_content: &str,
    source_node: Option<&str>,
) {
    if let Some(store) = store {
        store.get_or_create(session_key);
        store.add_message(session_key, "assistant", final_content);
        if let Err(e) = store.save(session_key) {
            warn!(
                "[Continuation] Failed to persist session history for {}: {}",
                session_key, e
            );
        }
    }
    crate::chat_log::append_chat_log_with_model_and_node(
        session_key,
        "assistant",
        final_content,
        Some(model),
        source_node,
    );
}

/// 把真实任务结果合入快照消息（resume 前的最后一步装配）。
///
/// 快照里同 `tool_call_id` 的 tool 消息**替换**其内容（见
/// `handle_cluster_continuation` 步骤 4 的注释：repair 合成的
/// `[TOOL_OUTCOME_UNKNOWN]` 占位必须被替换而非追加，否则同 id 双 tool
/// 消息被严格 provider 400 拒绝）；快照里没有同 id tool 消息（老快照/
/// 其他存档形态）则退回末尾追加，与历史行为一致。同 id 消息已存在时
/// 替换是幂等的（重复回灌 → 内容覆盖为最新结果）。
pub(crate) fn merge_real_tool_result(
    mut messages: Vec<LlmMessage>,
    tool_call_id: &str,
    content: String,
) -> Vec<LlmMessage> {
    let real = LlmMessage {
        role: "tool".to_string(),
        content,
        tool_calls: None,
        tool_call_id: Some(tool_call_id.to_string()),
        reasoning_content: None,
        images: Vec::new(),
    };
    if let Some(slot) = messages
        .iter_mut()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(tool_call_id))
    {
        // 发现 G（真机根修）：快照里该 tool_call 已带**真实结果**
        // （step 4 合入后写回，见下）时不得被后到的查询结果覆盖——A 崩溃恢复
        // 轮询 query_task_result 常落在 B 端结果存档清理之后（回调成功即删，
        // persist_result 只兜底回调失败），回灌的是 "remote task not found"；
        // 若放行替换，盘上幸存的真实结果反被 not-found 冲掉。仅当现有内容是
        // repair_tool_message_pairs 合成的占位时才替换。
        let is_placeholder = slot
            .content
            .starts_with(&format!("[{TOOL_OUTCOME_UNKNOWN}]"));
        if !is_placeholder {
            return messages;
        }
        *slot = real;
    } else {
        messages.push(real);
    }
    messages
}

/// 续行回灌内容的最终裁决（BUG-20261130-100）：[`merge_real_tool_result`]
/// （快照护栏）之后读回该 tool 槽位的内容。护栏生效（快照已带真实结果、
/// 本次回灌被拒——崩溃恢复轮询的 "remote task not found" / 迟到重发）时
/// 返回快照幸存结果，活体装配必须按它续行而不是按回灌内容；护栏未生效
/// （占位被替换 / 槽位由追加产生）时返回值恒等于回灌内容，行为不变。
/// 快照侧「仅占位才替换」的语义由此传导到活体侧，两侧统一 first-real-wins
/// （任务结果不可变：完成即终值，重派 = 新 task_id，同 id 不同真实结果
/// 形态不存在）。槽位缺失理论不可达（merge 恒替换或追加），兜底回回灌
/// 内容。全部纯函数（无 IO），四态单测见 effective_result_tests。
pub(crate) fn effective_continuation_result(
    merged: &[LlmMessage],
    tool_call_id: &str,
    callback_content: &str,
) -> String {
    merged
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(tool_call_id))
        .map(|m| m.content.clone())
        .unwrap_or_else(|| callback_content.to_string())
}

/// 续行回主路（2026-11-12）B1#2：真实任务结果种入**活体历史**
/// （`ConversationTurn` 形态，与快照 LlmMessage 表征的
/// [`merge_real_tool_result`] 并列——双表征更新，§4.2）。
///
/// 场景表（计划 §4.2 四则 + ⑤ 埋没聚焦）：
/// ① `__ASYNC__`/`__BG_SPAWN__` marker 轮在场（store 历史尾部 role="tool"
///    且 tool_call_id 命中）→ **原位替换**（幂等：重复回灌覆盖为最新）；
/// ② marker 轮已被压缩折叠（covers_up_to 越过，store 里找不到）→ 兜底；
/// ③ `/build` 直派发合成快照（store 从无 marker 轮）→ 兜底；
/// ④ 崩溃窗口（快照存了、add_tool_result 未跑）→ 兜底。
///
/// ⑤ 埋没聚焦（并发回归根修，2026-11-13）：marker 轮在场但**不在
///    历史尾部**（并发窗口内后续用户轮先跑完，尾部拖着别的任务的未决
///    async marker / 后到续行回复）→ 原位替换之外补一条聚焦 user turn
///    把结果顶到尾部——否则模型按尾部消息作答，回复与被续行任务无关
///    （T8 实证：三路并发回复全是末位任务的 async marker 原文，原通道
///    谓词永不命中）。槽位在尾部（顺序续行主形态）不追加，请求字节
///    不变。返回值枚举只描述主臂；聚焦轮是替换臂/兜底一级的伴随产物，
///    由 `focus_result_if_buried` 判定追加。
///
/// 兜底分两级：
/// - **assistant 轮带同 id tool_calls 但 tool 轮缺席**（快照恢复/压缩丢
///   placeholder）→ 紧随其后补 tool 轮（`AppendedToolTurn`）——provider
///   原生形态（结果=工具输出），同时补齐 assistant tool_calls 的悬挂
///   （真实 provider 拒绝无 tool_result 的 tool_use）。该 tool 轮前置
///   assistant 带对应 tool_calls，非 dangling，`repair_tool_message_pairs`
///   Pass 1 不会删（l5 复扫哨兵依赖此臂：脱敏后结果必须以 tool 消息在场）。
/// - **tool_call 形态彻底不在场**（合成快照 / 历史已折叠）→ 追加
///   **user turn**（`AppendedUserTurn`）：此处追加 tool 消息才是 dangling
///   （前置 assistant 无对应 tool_calls），会被 repair Pass 1 静默删除 =
///   结果丢失；user turn 恒 wire 合法。
///
/// `fallback_images` 补挂图片引用（压缩+续行同窗口的极边缘防丢图——快照
/// `image_refs_by_user_turn` 取最后一条 user 轮的引用）。
pub(crate) enum Applied {
    /// ① marker 轮原位替换。
    ReplacedMarker,
    /// 兜底一级：assistant tool_calls 在场 → 紧随其后补 tool 轮。
    AppendedToolTurn,
    /// 兜底二级：追加 user turn。
    AppendedUserTurn,
}

/// 兜底臂/聚焦臂共用的续行结果 user turn（同文同形态——兜底二级与
/// 埋没聚焦（下）产出一致，消费方模型视角无差别）。
fn continuation_result_user_turn(
    task_id: &str,
    content: &str,
    images: &[String],
) -> crate::types::ConversationTurn {
    crate::types::ConversationTurn {
        role: "user".to_string(),
        content: format!("后台/集群任务 {task_id} 结果：\n{content}"),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: chrono::Local::now().to_rfc3339(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: images.to_vec(),
    }
}

/// 埋没聚焦（并发回归根修，2026-11-13）：结果槽位之后仍有后续轮
/// （并发窗口内用户轮先跑完、历史尾部拖着未决 async marker 或后到续行
/// 回复）时，原位替换不足以让模型聚焦本任务——模型按尾部消息作答
/// （cluster-uat T8 实证：回复复述了别的任务的 async marker 文本）。
/// 补一条聚焦 user turn（与兜底二级同文）把结果顶到历史尾部。
/// 槽位本在尾部（顺序续行，T4-T7 主形态）不追加——请求字节不变保
/// prompt cache。调用时聚焦轮尚不在历史中，全量扫描即结果槽位判定。
fn focus_result_if_buried(
    history: &mut Vec<crate::types::ConversationTurn>,
    tool_call_id: &str,
    task_id: &str,
    content: &str,
    images: &[String],
) {
    let buried = history
        .iter()
        .position(|t| t.role == "tool" && t.tool_call_id.as_deref() == Some(tool_call_id))
        .is_some_and(|pos| pos + 1 < history.len());
    if buried {
        history.push(continuation_result_user_turn(task_id, content, images));
    }
}

/// 快照回填转 history（BUG-20261209-020）：bus.rs `run_continuation_turn`
/// store 空臂把快照消息转回 `ConversationTurn`——user 轮按序数补挂
/// `image_refs_by_user_turn` 每轮引用（user 轮判定与
/// [`derive_image_refs_by_user_turn`] 同源：role=="user" 且无
/// tool_call_id）。此前恒空，多轮带图会话经回填沿更早轮图片无声丢失
/// （四轮盲审修的磁盘恢复同类丢失面在本臂的残留；旧路径以消息字节
/// 保真，本臂转换后反劣化）。快照引用少于 user 轮数（旧单层快照
/// refs_by_turn 为空 / 手改损坏）时多出的轮诚实缺省——与
/// [`rehydrate_images_by_user_turn`] 同纪律；结果点兜底图片仍走
/// fallback_images（调用方），正常路径同形态。
pub(crate) fn backfill_turns_from_snapshot(
    messages: &[LlmMessage],
    refs_by_turn: &[Vec<String>],
) -> Vec<crate::types::ConversationTurn> {
    let mut turn_idx = 0usize;
    messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| {
            let is_user_turn = m.role == "user" && m.tool_call_id.is_none();
            let image_refs = if is_user_turn {
                let refs = refs_by_turn.get(turn_idx).cloned().unwrap_or_default();
                turn_idx += 1;
                refs
            } else {
                Vec::new()
            };
            crate::types::ConversationTurn {
                role: m.role.clone(),
                content: m.content.clone(),
                tool_calls: m.tool_calls.clone().unwrap_or_default(),
                tool_call_id: m.tool_call_id.clone(),
                timestamp: chrono::Local::now().to_rfc3339(),
                reasoning_content: m.reasoning_content.clone(),
                tool_name: None,
                tool_result_projection: None,
                image_refs,
            }
        })
        .collect()
}

pub(crate) fn apply_real_result_to_history(
    history: &mut Vec<crate::types::ConversationTurn>,
    tool_call_id: &str,
    task_id: &str,
    content: &str,
    fallback_images: &[String],
) -> Applied {
    if let Some(slot) = history
        .iter_mut()
        .find(|t| t.role == "tool" && t.tool_call_id.as_deref() == Some(tool_call_id))
    {
        slot.content = content.to_string();
        focus_result_if_buried(history, tool_call_id, task_id, content, fallback_images);
        return Applied::ReplacedMarker;
    }
    // 兜底一级：assistant 轮带同 id tool_calls → 紧随其后补 tool 轮。
    if let Some(pos) = history
        .iter()
        .position(|t| t.role == "assistant" && t.tool_calls.iter().any(|c| c.id == tool_call_id))
    {
        let tool_name = history[pos]
            .tool_calls
            .iter()
            .find(|c| c.id == tool_call_id)
            .map(|c| c.name.clone());
        history.insert(
            pos + 1,
            crate::types::ConversationTurn {
                role: "tool".to_string(),
                content: content.to_string(),
                tool_calls: Vec::new(),
                tool_call_id: Some(tool_call_id.to_string()),
                timestamp: chrono::Local::now().to_rfc3339(),
                reasoning_content: None,
                tool_name,
                tool_result_projection: None,
                image_refs: fallback_images.to_vec(),
            },
        );
        focus_result_if_buried(history, tool_call_id, task_id, content, fallback_images);
        return Applied::AppendedToolTurn;
    }
    // 兜底二级：tool_call 形态彻底不在场 → user turn（尾插天然聚焦）。
    history.push(continuation_result_user_turn(
        task_id,
        content,
        fallback_images,
    ));
    Applied::AppendedUserTurn
}

/// u64 域 cap → u32 域饱和转换（请求构造与截断判定必须锚同一值）。
/// BUG-20261121-023：`max_tokens_ceiling`（u64 配置）可配超 u32::MAX 巨值，
/// 翻倍升档 gate `next <= ceiling` 会放行 effective_cap 超 u32 域——裸
/// `as u32` 回绕（2^33 → 0），截断判定 `completion_tokens >= 0` 恒真 →
/// 恒判截断空转烧完续写预算。与主循环 length_escalation 的写回钳制同源
/// （注释：「ceiling 被配成超 u32 巨值时裸 as 回绕成 0/小值反而砍上限」）。
fn saturate_cap_u32(cap: u64) -> u32 {
    cap.min(u32::MAX as u64) as u32
}

/// max_tokens 长度截断判定（纯函数，双路径对齐主循环器官 6）。
///
/// - 有 usage：数值判定 `completion_tokens >= cap`（精确）。`escalated_to`
///   优先——provider 翻倍重试发生过的形态，事实 cap 以其为准，防「config
///   小值 + 大 usage」对完整响应误判（同因）。
/// - 无 usage（上游剥离 usage 的代理/流形态）：回落 `finish_reason ==
///   "length"`（provider 的权威截断信号）。CLI lane 恒非 length，此回落对
///   它们诚实无效——无法检测就不假装检测。
fn is_length_truncated(response: &crate::r#loop::LlmResponse, max_tokens_cap: u32) -> bool {
    let token_cap = response.escalated_to.unwrap_or(max_tokens_cap as u64);
    match response.usage.as_ref() {
        Some(u) => (u.completion_tokens as u64) >= token_cap,
        None => response.finish_reason.as_deref() == Some("length"),
    }
}

/// Handle a cluster continuation callback.
///
/// TODO: DEL（续行回主路 2026-11-12）：**主路径已切换**——bus.rs 的
/// `run_continuation_turn` 取代本函数成为带会话身份续行的执行体（快照
/// 恢复/台账语义保留，执行面换主循环 run_llm_loop 全管线）。本函数遗留的
/// 结构性缺陷即切换动机：LLM 请求硬编码 tools=0、工具执行裸
/// `execute_tool_for_continuation` 绕过 dispatch 瀑布（安全 8 层/审批/
/// estop/turn_guard 全部缺席）。仍在生产的唯一入口 = 空键 legacy 分支
/// （旧磁盘形态快照无会话主体，历史无从水合，整支委托本函数保持改前
/// 行为——bus.rs `run_continuation_turn` 空键臂；现代快照恒带 session_key，
/// 不经此处）。物理删除延后：需先裁决空键 legacy 形态终局；tests.rs /
/// truncation_tests / s9_tests / cov2_tests 仍经本面驱动旧行为回归，
/// 待新路径哨兵覆盖后连同 ToolLookup / execute_tool_for_continuation
/// 一并清除。
///
/// This function:
/// 1. Loads the continuation snapshot.
/// 2. Retrieves the task result.
/// 3. Appends the real tool result to the messages.
/// 4. Runs the LLM + tool loop to completion.
/// 5. Publishes the final response.
pub async fn handle_cluster_continuation<T: ToolLookup>(
    manager: &ContinuationManager,
    task_id: &str,
    task_response: &str,
    task_failed: bool,
    task_error: Option<&str>,
    provider: &dyn LlmProvider,
    model: &str,
    // 与主循环 chat_opts 同源的输出 cap（per-model
    // `max_output_tokens` > agents.defaults.max_tokens > DEFAULT_MAX_TOKENS，
    // 解析在 loop 侧 `current_max_tokens_override` 完成——本函数不重读
    // config）。provider.chat 从 None（lane 默认）改显式 Some(ChatOptions)，
    // 截断判定与续写预算锚在同一可知值上。
    max_tokens_cap: u32,
    // +：翻倍阶梯封顶（agents.defaults.max_output_ceiling，
    // 解析在 loop 侧 `current_max_output_ceiling` 完成，与主循环阶梯同源）。
    // 续写再撞顶翻倍升档不超此值（阶梯 2 档封顶防单任务 token 失控）。
    max_tokens_ceiling: u64,
    tools: &T,
    outbound_tx: &tokio::sync::mpsc::Sender<nemesis_types::channel::OutboundMessage>,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
    session_store: Option<&SessionStore>,
    // F-F：active 模型 vision 解析（已折入通道维度——resolution 含
    // source，投影文案按判定来源分叉：通道级判否说通道）。
    vision: nemesis_types::capability::VisionResolution,
    // 集群续行归属：实际干活的 worker 节点名（回调 metadata
    // source_node，恢复发布同款）。缺席 = 旧快照/非集群路径，出站不带。
    source_node: Option<&str>,
    // BUG-20261106-041：全局急停句柄。续行路径（集群 + 后台子代理同构）
    // 在 gate_inbound 被 continuation 前缀拦截、不进主循环 turn-top estop
    // 检查，此前整条链零 estop 感知——急停期间续行照常烧 LLM 轮次、嵌套
    // 派发新任务、出站回复，违反「冻结全部 agent 活动」承诺。None（未
    // 接线，测试/极简装配）= 不设闸（行为同旧）。
    estop: Option<&crate::estop::EstopState>,
    // BUG-20261204-023：续行采样温度与主循环 chat_opts 同源
    // （agents.defaults.temperature，解析在 loop 侧 `current_temperature`
    // 完成——本函数不重读 config）。同一对话的续行轮与主循环轮采样参数
    // 一致（接活前主循环/续行恒 0.7；接活后续行跟随配置值，缺键 0.7
    // 零漂移）。
    temperature: f32,
    // BUG-20261208-068：全局 agent 事件广播 sender（WASM 观察者通道消费）。
    // 续行轮与主循环轮并排广播 LlmRequestStarted——此前只有 legacy
    // ObserverEvent::LlmRequest，B47 声称的 1:1 对齐在续行位点是盲区。
    // None（未装配：CLI / B 端 worker / 单元测试）= 静默 no-op。
    agent_event_tx: Option<tokio::sync::broadcast::Sender<nemesis_types::agent::AgentEvent>>,
) {
    // Generate trace_id for observer event correlation.
    let trace_id = format!(
        "continuation-{}-{}",
        task_id,
        chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let start_time = std::time::Instant::now();

    // Emit conversation_start observer event.
    if let Some(ref mgr) = observer_manager {
        let event = crate::loop_executor::ObserverEvent::ConversationStart {
            trace_id: trace_id.clone(),
            session_key: format!("continuation-{}", task_id),
            channel: String::new(),
            chat_id: String::new(),
            sender_id: "continuation".to_string(),
            content: format!(
                "{}{}",
                nemesis_types::constants::CLUSTER_CONTINUATION_PREFIX,
                task_id
            ),
        }
        .to_conversation_event();
        mgr.emit_sync(event).await;
    }
    // 0. 单飞闸（发现 F 根修）：认领处理权防重复回调双路处理。
    // 必须先于加载认领——磁盘快照保留到收口，重复回调会经盘上回退命中。
    if !manager.claim_handling(task_id).await {
        debug!("[Continuation] task {task_id} 已有在途处理（重复回调诚实跳过）");
        return;
    }
    // BUG-20261115-022：认领 RAII guard——认领到收口（step 7
    // finish_handling）横跨整个续行执行体，panic 展开由 guard Drop 兜底
    // 释放。下方早退臂的显式 release/finish 保留（自文档），双释放幂等。
    let _claim_guard = ContinuationClaimGuard::new(manager, task_id);

    // 0b. HD：续行重投递幂等闸——上一轮执行已把最终回复落库
    // 并在磁盘快照打标（final_persisted，见 step 6），但进程在「落库 ↔
    // 快照回收（finish_handling）」窗口内崩溃时，master 重启重查询会重新
    // 投递本任务。再跑一遍 = LLM 重跑 + 回复重复 append（成对重复的后端
    // 实锤窗口）。见标直接诚实收尾：不再续行，只回收快照。
    // 残留窗口诚实注记：append 与打标两次落盘之间崩溃仍会重复（毫秒级，
    // 后果与旧行为同，见修复报告）。
    if let Some(store) = &manager.disk_store
        && let Ok(snapshot) = store.load(task_id)
        && snapshot.final_persisted
    {
        warn!(
            task_id = %task_id,
            "[Continuation] 快照已标记 final_persisted（崩溃前已落库），重投递跳过重复续行"
        );
        manager.finish_handling(task_id).await;
        return;
    }

    // 1. Load continuation snapshot.
    let cont_data = match manager.load_continuation(task_id).await {
        Some(data) => data,
        None => {
            // This branch is hit by dashboard-initiated peer_chat tasks:
            // the web handler tasks_submit sends PeerChat RPC directly
            // without going through the cluster_rpc tool, so no
            // continuation snapshot was ever saved. The result is
            // delivered through the TaskManager path (gateway Route 3),
            // so silently skip. Real cluster_rpc continuations survive
            // crashes via disk fallback (try_load_from_disk), so a miss
            // here means there genuinely was nothing to resume.
            manager.release_handling(task_id).await;
            debug!(
                "[Continuation] No continuation for task_id={} (likely dashboard-initiated peer_chat, skipping)",
                task_id
            );
            return;
        }
    };

    // 续行执行期盖会话级在途标记——history gate
    // （rewind/undo/redo/fork）acquire 前查 [`ContinuationManager::has_inflight_work`]
    // 诚实拒绝，防续行最终落库（append chat_log + 保存会话）与截断/回退
    // 竞争。guard RAII 覆盖本函数全部 return 路径（含错误早退），drop 即清。
    let _inflight_guard = manager.mark_inflight_session(&cont_data.session_key);

    // 1b.：相位严格校验——快照恢复状态机
    // checkpoint→restored→confirmed。键缺省 = Checkpoint（存活快照直达
    // 续行合法）；已 Confirmed 的重复续行（理论上被 step 0 单飞闸 + 0b
    // final_persisted 闸拦截）在此第三道 loud 拒绝，绝不静默续行。
    // BUG-20261115-022：claim RAII 后，带 Confirmed 相位抵达此处的重投递
    // = 前任处理者在 confirm→finish 窗口 panic 死亡（活体处理者持 claim，
    // 本轮 claim 不可能成功）——按进程崩溃恢复同语义回退相位重放，否则
    // 快照永不回收、has_inflight_work 快照在册臂恒 true（该会话
    // rewind/undo/redo/fork 永久拒绝）。
    if manager.rollback_confirmed_phase(task_id) {
        warn!(
            task_id = %task_id,
            "[Continuation] 相位滞留 Confirmed（前任处理者 panic 死亡），回退 Checkpoint 重放"
        );
    }
    if let Err(e) = manager.confirm_continuation(task_id) {
        warn!(task_id = %task_id, "[Continuation] 相位机拒绝续行: {e}");
        manager.release_handling(task_id).await;
        return;
    }

    // 2. Build tool result content from task response.
    let tool_result_content = if task_failed {
        format!(
            "Error: {}",
            task_error.unwrap_or("Task failed with unknown error")
        )
    } else {
        task_response.to_string()
    };

    // 3. 快照回收已推迟（发现 F 根修）：原实现在此处立即
    // `remove_continuation`（内存+盘整删）——回调到达到最终回复持久化之间的
    // 高危窗口（LLM 续行 10s-数分钟）里磁盘安全网已被自己拆掉，窗口内崩溃 =
    // 续行永久丢失（真机两轮复现）。现改为：磁盘快照保留到收口（step 6 之后的
    // `finish_handling`），进程崩溃时 `recover_to_manager` 仍能从盘上捞回。
    // 重复回调由 step 0 的单飞闸拦截，不依赖提前删除。

    // 4. Build messages: snapshot + real tool result.
    //
    // 快照侧 build_messages 的 repair_tool_message_pairs 会给**未应答**的
    // tool_call 合成 `[TOOL_OUTCOME_UNKNOWN]` 占位 tool 消息（marker 块
    // `__ASYNC__` / `__BG_SPAWN__` 都在 add_tool_result 之前存快照——那时
    // 本 tool_call 在历史里还没有结果）。若这里再 push 真实结果，请求里就
    // 出现同 tool_call_id 的**两条** tool 消息，严格 provider（DeepSeek 等
    // OpenAI 兼容实现）直接 400 拒绝（门 3 实机抓到的 wire 证据）。
    // 正解是**替换**占位：集群 __ASYNC__ 与后台两条存档路径同修，
    // 已落盘的旧快照（含占位）同样受益。
    let mut messages = merge_real_tool_result(
        cont_data.messages.clone(),
        &cont_data.tool_call_id,
        tool_result_content,
    );

    // 发现 G（真机根修）：合入真实结果后**立即写回快照**（内存 +
    // 磁盘）。否则「回调已到、续行未完」窗口内崩溃，盘上仍是无结果的旧快照；
    // 恢复轮询 query_task_result 又落在 B 端存档清理之后（persist_result 只
    // 兜底回调失败，成功回调即消费删除）→ 恢复拿到的只有 "remote task not
    // found"。写回后快照即恢复权威定义：重启 → recover_to_manager → merge 因
    // 真实结果在案不被 not-found 覆盖（见 merge_real_tool_result）→ 续行
    // 用盘上结果照常完成。元数据（channel/chat_id/session_key/peer_id）不变，
    // image 字节不落盘（save_continuation_with_images 的既有剥字节水合语义）。
    manager
        .save_continuation_with_images(
            task_id,
            messages.clone(),
            &cont_data.tool_call_id,
            &cont_data.channel,
            &cont_data.chat_id,
            &cont_data.session_key,
            &cont_data.peer_id,
            &cont_data
                .image_refs_by_user_turn
                .iter()
                .flatten()
                .cloned()
                .collect::<Vec<String>>(),
        )
        .await;
    debug!("[Continuation] task {task_id} 合入回调结果后快照已写回（崩溃安全网更新，发现 G）");

    // F-F（四轮盲审）：vision=no 模型接管续行时，恢复路径
    // （内存快照的已水合字节 / 磁盘重水合）绕过了 build_messages 的
    // 投影——正常轮被保护、恢复轮裸奔 → provider 4xx。调 LLM 前按 active
    // 模型的 vision 解析结果统一投影（supported / 默认放行 = 零改动）。
    if !vision.supported {
        project_messages_for_no_vision(&mut messages, vision.source);
    }

    // 5. Run the continuation LLM + tool loop.
    let max_iterations = 20;
    let mut final_content = String::new();
    // 实际执行的 LLM 轮数（ConversationEnd.total_rounds 实报——旧形态恒报
    // max_iterations 上限值，预算未耗尽/estop 中止时是假数据）。
    let mut rounds_executed: u32 = 0;
    // 连续空内容撞 cap 计数（主循环器官 6 同款守卫，阈值复用
    // MAX_EMPTY_LENGTH_CONTINUATIONS）。
    let mut empty_length_streak: u32 = 0;
    // +：续写再撞顶翻倍阶梯的当前档位（起点 = max_tokens_cap；
    // 升档公式与地板复用主循环 length_escalation 统一定义）。
    let mut effective_cap = max_tokens_cap as u64;
    // 阶梯 **2 档封顶**——防单任务 token 失控
    // （主循环阶梯无次数封顶但受 iteration 语义约束，续行单任务长文场景
    // 显式限 2 次升档）。到顶后维持现档续写，iteration 预算照旧兜底。
    const MAX_CAP_ESCALATIONS: u32 = 2;
    let mut cap_escalations: u32 = 0;

    for iteration in 1..=max_iterations {
        // estop 闸（BUG-20261106-041）：急停期间续行不得再开新 LLM 轮次。
        // 与主循环「每轮顶部 break」纪律同构（estop.rs 模块文档）：在飞单次
        // 调用允许完成（≤provider 单请求超时），下一轮不再开。终局带诚实
        // 注记走既有持久化+出站路径——不留孤儿快照/悬挂任务，与主循环
        // estop 终局文案同款措辞。
        if estop.is_some_and(|e| e.is_engaged()) {
            tracing::warn!(
                "[Continuation] E-stop engaged, stopping continuation for task {task_id} \
                 at iteration {iteration}"
            );
            final_content =
                "⛔ 已急停 (E-STOP) — 续行已中止。发送 `nemesisbot estop --release` 恢复。"
                    .to_string();
            break;
        }
        debug!(
            "[Continuation] Continuation LLM iteration {}/{}: task_id={}",
            iteration, max_iterations, task_id
        );
        rounds_executed = iteration as u32;

        // Emit LLM request observer event.
        if let Some(ref mgr) = observer_manager {
            let msg_values: Vec<serde_json::Value> = messages
                .iter()
                .filter_map(|m| serde_json::to_value(m).ok())
                .collect();
            let event = crate::loop_executor::ObserverEvent::LlmRequest {
                trace_id: trace_id.clone(),
                round: iteration as u32,
                model: model.to_string(),
                messages_count: messages.len(),
                tools_count: 0,
                messages: msg_values,
                tools: vec![],
                provider_name: String::new(),
                api_key: String::new(),
                api_base: String::new(),
            }
            .to_conversation_event();
            let mgr = Arc::clone(mgr);
            tokio::spawn(async move { mgr.emit(event).await });
        }
        // BUG-20261208-068：与上方 legacy ObserverEvent::LlmRequest 并排广播
        // AgentEvent::LlmRequestStarted（零内容体：只带计数/模型/轮次；
        // 会话键与上方 ConversationStart 观察事件同形）。
        if let Some(tx) = agent_event_tx.as_ref() {
            let _ = tx.send(nemesis_types::agent::AgentEvent::LlmRequestStarted {
                session_key: format!("continuation-{task_id}"),
                chat_id: String::new(),
                model: model.to_string(),
                message_count: messages.len(),
                tool_count: 0,
                round: iteration as u32,
            });
        }

        let round_start = std::time::Instant::now();
        // options 显式带 cap（此前 None = lane 默认，截断不可知）。
        // +：cap 用当前阶梯档位（续写再撞顶时翻倍升档）。
        let chat_options = crate::types::ChatOptions {
            max_tokens: Some(saturate_cap_u32(effective_cap)),
            // BUG-20261204-023：与主循环同源的采样温度（形参透传）。
            temperature: Some(temperature),
            ..Default::default()
        };
        let mut response = match provider
            .chat(model, messages.clone(), Some(chat_options), vec![])
            .await
        {
            Ok(resp) => resp,
            Err(e) => {
                warn!("[Continuation] Continuation LLM call failed: {}", e);
                final_content = format!("[LLM error: {}]", e);
                break;
            }
        };

        // Emit LLM response observer event.
        let round_duration = round_start.elapsed();
        if let Some(ref mgr) = observer_manager {
            let tc_values: Vec<serde_json::Value> = response
                .tool_calls
                .iter()
                .filter_map(|tc| serde_json::to_value(tc).ok())
                .collect();
            let tc_count = response.tool_calls.len();
            let event = crate::loop_executor::ObserverEvent::LlmResponse {
                trace_id: trace_id.clone(),
                round: iteration as u32,
                duration_ms: round_duration.as_millis() as u64,
                has_tool_calls: !response.tool_calls.is_empty(),
                content: response.content.clone(),
                tool_calls: tc_values,
                tool_calls_count: tc_count,
                finish_reason: if response.finished {
                    Some("stop".to_string())
                } else {
                    None
                },
                usage: response.usage.clone(),
                raw_request_body: response.raw_request_body.take(),
                raw_response_body: response.raw_response_body.take(),
            }
            .to_conversation_event();
            let mgr = Arc::clone(mgr);
            tokio::spawn(async move { mgr.emit(event).await });
        }

        // max_tokens 截断判定 + 续写——对齐主循环器官 6
        // （run_loop::handle_length_continuation）。此前裸调把截断半截正文
        // 直接当终局回复持久化+出站。三道纪律同源：①截断响应带 tool_calls
        // 一律丢弃（执行半截 args 是写坏文件事故），只保留正文；②空内容撞
        // cap 不烧预算（B 同款 2 连守卫）；③续写轮消耗同一 1..=20 迭代
        // 预算，耗尽仍截断 → 半截正文 + 诚实注记终局（不再无声冒充完整）。
        if is_length_truncated(&response, saturate_cap_u32(effective_cap)) {
            let token_cap = response.escalated_to.unwrap_or(effective_cap);
            if response.content.trim().is_empty() {
                empty_length_streak += 1;
            } else {
                empty_length_streak = 0;
            }
            // 空内容 2 连守卫：零产出继续喂续写提示只会每轮烧一次全量
            // prefill，提前停轮给诚实注记。
            if empty_length_streak >= MAX_EMPTY_LENGTH_CONTINUATIONS {
                warn!(
                    "[Continuation] task {task_id} empty content at token cap {token_cap} \
                     consecutive round(s); stopping early to save prefill budget"
                );
                final_content = format!(
                    "模型连续 {} 轮空输出且撞 max_tokens 上限（{token_cap}），续行回复未产出内容。\
                     请为该模型条目配置 max_output_tokens（真实输出上限），或调大 \
                     agents.defaults.max_tokens；若为思考型模型，思考 token 也计入该上限。\
                     也可检查模型健康度。",
                    empty_length_streak
                );
                break;
            }
            // 预算耗尽（同一 1..=20 池的最后一轮）仍截断 → 半截正文 +
            // 诚实注记终局。
            if iteration == max_iterations {
                warn!(
                    "[Continuation] task {task_id} continuation budget exhausted while \
                     truncated at max_tokens cap ({token_cap})"
                );
                final_content = format!(
                    "{}\n\n[输出反复超过 max_tokens 上限（{token_cap}）被截断，续行预算已耗尽。\
                     请调大该模型条目的 max_output_tokens，或让任务分段输出。]",
                    response.content
                );
                break;
            }
            // 续写：截断正文 assistant 入对话（丢弃 tool_calls），追加续写
            // 提示（与主循环同文），下一迭代接着生成。
            debug!(
                "[Continuation] task {task_id} truncated at max_tokens cap ({token_cap}); \
                 continue-generation {iteration}/{max_iterations}"
            );
            // +：续写再撞顶 → 翻倍升档（对齐主循环
            // length_escalation 公式：next = max(current × 2, 32K 地板)），
            // 受双闸约束：单档封顶 + 全局 ceiling（与主循环同源）。
            // 升档只影响下一迭代请求的 max_tokens；本轮已截断正文照常入
            // 对话续写（已有半截不丢）。升不了档（到顶）= 维持现档继续，
            // iteration 预算照旧兜底。
            // BUG-20261208-075：同源封顶钳至 wire u32::MAX 并用 checked_mul 防翻倍溢出与虚升档。
            let effective_ceiling = max_tokens_ceiling.min(u32::MAX as u64);
            if let Some(next) = effective_cap
                .checked_mul(2)
                .map(|n| n.max(crate::r#loop::length_escalation::ESCALATION_FLOOR))
                && cap_escalations < MAX_CAP_ESCALATIONS
                && next <= effective_ceiling
            {
                cap_escalations += 1;
                warn!(
                    "[Continuation] task {task_id} 续写撞 max_tokens 顶（{effective_cap}），\
                     翻倍至 {next} 续写（第 {cap_escalations}/{MAX_CAP_ESCALATIONS} 次升档，封顶 {effective_ceiling}）"
                );
                effective_cap = next;
            }
            messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: response.content.clone(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: response.reasoning_content.clone(),
                images: Vec::new(),
            });
            messages.push(LlmMessage {
                role: "user".to_string(),
                content: LENGTH_CONTINUE_PROMPT.to_string(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            });
            continue;
        }

        if response.tool_calls.is_empty() {
            final_content = response.content.clone();
            break;
        }

        // Build assistant message with tool calls.
        let assistant_msg = LlmMessage {
            role: "assistant".to_string(),
            content: response.content.clone(),
            tool_calls: Some(response.tool_calls.clone()),
            tool_call_id: None,
            reasoning_content: response.reasoning_content.clone(),
            images: Vec::new(),
        };
        messages.push(assistant_msg);

        // Execute tool calls.
        for tc in &response.tool_calls {
            let tool_start = std::time::Instant::now();
            let tool_result =
                execute_tool_for_continuation(tools, tc, &cont_data.channel, &cont_data.chat_id)
                    .await;
            let tool_duration = tool_start.elapsed();

            // Emit tool call observer event.
            if let Some(ref mgr) = observer_manager {
                let result_str = tool_result
                    .error
                    .clone()
                    .unwrap_or_else(|| tool_result.for_llm.clone());
                let event = crate::loop_executor::ObserverEvent::ToolCall {
                    trace_id: trace_id.clone(),
                    tool_name: tc.name.clone(),
                    success: tool_result.error.is_none(),
                    duration_ms: tool_duration.as_millis() as u64,
                    round: iteration as u32,
                    arguments: tc.arguments.clone(),
                    result: result_str,
                }
                .to_conversation_event();
                let mgr = Arc::clone(mgr);
                tokio::spawn(async move { mgr.emit(event).await });
            }

            // Send ForUser content if not silent.
            if !tool_result.silent && !tool_result.for_user.is_empty() {
                let outbound = nemesis_types::channel::OutboundMessage {
                    channel: cont_data.channel.clone(),
                    chat_id: cont_data.chat_id.clone(),
                    content: tool_result.for_user.clone(),
                    message_type: String::new(),
                    meta: nemesis_types::channel::OutboundMeta {
                        model: None,
                        // 会话键随行（快照带 session_key；旧快照可能为空）
                        session_key: (!cont_data.session_key.is_empty())
                            .then(|| cont_data.session_key.clone()),
                        // 中途工具回执不挂节点徽章——归属只在最终回复。
                        source_node: None,
                        // 项 C：中途回执不解除通知义务（义务针对任务结果本身）。
                        task_id: None,
                        sync_via: None,
                        note_kind: None,
                        // 中途工具回执 = 非回合产物（receipt=true），与
                        // 「不挂归属」同语义——按会话键等终局的消费方跳过。
                        // 瞬态帧不落盘 → 不占行号锚（行号锚漂移根修）。
                        receipt: true,
                        occupies: Some(false),
                    },
                };
                if let Err(e) = outbound_tx.send(outbound).await {
                    warn!(
                        "[Continuation] Failed to send continuation tool output: {}",
                        e
                    );
                }
            }

            // Handle nested async: save a new continuation.
            if tool_result.is_async
                && let Some(ref nested_task_id) = tool_result.task_id
            {
                // 嵌套异步的对端 ID —— 从 __ASYNC__:{task_id}:{target_id}:{name}
                // marker 里抠第 3 段；抠不到（老格式）回退继承当前快照的 peer_id。
                let nested_peer = tool_result
                    .for_llm
                    .strip_prefix("__ASYNC__:")
                    .and_then(|rest| rest.split(':').nth(1))
                    .unwrap_or(&cont_data.peer_id)
                    .to_string();
                manager
                    .save_continuation_with_images(
                        nested_task_id,
                        messages.clone(),
                        &tc.id,
                        &cont_data.channel,
                        &cont_data.chat_id,
                        &cont_data.session_key,
                        &nested_peer,
                        &cont_data.image_refs,
                    )
                    .await;
            }

            // Determine content for LLM.
            let content_for_llm = if tool_result.for_llm.is_empty() {
                tool_result.error.unwrap_or_default()
            } else {
                tool_result.for_llm
            };

            messages.push(LlmMessage {
                role: "tool".to_string(),
                content: content_for_llm,
                tool_calls: None,
                tool_call_id: Some(tc.id.clone()),
                reasoning_content: None,
                images: Vec::new(),
            });
        }
    }

    // 6. Send final response.
    // 空终文兜底（BUG-20261125-066）：LLM 空回复且无工具调用（break 落空
    // content）或迭代预算耗尽全程带工具调用（未 break）时 final_content
    // 为空——旧形态 !is_empty() 守卫整段跳过持久化+出站+打标，而下方
    // finish_handling 照常回收快照：用户静默收不到回复且无法重试。新主路
    // 同形态有兜底终文（turn.rs default_response 同文），legacy 迷你循环
    // 对齐（兜底后守卫恒真，保留 if 结构最小 diff）。
    if final_content.is_empty() {
        final_content = "I've completed processing but have no response to give.".to_string();
    }
    if !final_content.is_empty() {
        // Persist final reply to chat_log and session_store before sending
        // outbound. Skip when session_key is empty (legacy on-disk snapshots
        // saved before this field existed).
        if !cont_data.session_key.is_empty() {
            persist_final_reply(
                session_store,
                &cont_data.session_key,
                model,
                &final_content,
                source_node,
            );
            // HD：落库即打标（磁盘快照回写）——此后到
            // finish_handling 之间崩溃的重投递由 0b 幂等闸拦下。
            if let Some(store) = &manager.disk_store
                && let Ok(mut snapshot) = store.load(task_id)
            {
                snapshot.final_persisted = true;
                if let Err(e) = store.save(&snapshot) {
                    warn!(
                        task_id = %task_id,
                        error = %e,
                        "[Continuation] final_persisted 打标落盘失败（重投递时可能重复 append）"
                    );
                }
            }
        }

        let outbound = nemesis_types::channel::OutboundMessage {
            channel: cont_data.channel.clone(),
            chat_id: cont_data.chat_id.clone(),
            content: final_content.clone(),
            message_type: String::new(),
            meta: nemesis_types::channel::OutboundMeta {
                model: Some(model.to_string()),
                // 会话键随行——跨进程续行的最终回复同样要能被 chat.sync 补拉。
                session_key: (!cont_data.session_key.is_empty())
                    .then(|| cont_data.session_key.clone()),
                // 集群续行归属：干活的是远端节点，web 通道据此
                // 渲染「节点 X」徽章。None = 不写键，出站帧与历史行为一致。
                source_node: source_node.map(|s| s.to_string()),
                // 项 C：最终回复携带任务 id，通道投递结果据此
                // 记账到 deliveries（notify_state 三段：pending→accepted→confirmed）。
                task_id: Some(task_id.to_string()),
                sync_via: None,
                note_kind: None,
                // 续行最终回复 = 回合产物（receipt 缺省 false）。已由
                // persist_final_reply 落盘 → None 旧规则（assistant 占行）。
                receipt: false,
                occupies: None,
            },
        };
        if let Err(e) = outbound_tx.send(outbound).await {
            warn!(
                "[Continuation] Failed to send continuation final response: {}",
                e
            );
        }

        info!(
            "[Continuation] Continuation response sent: task_id={}, content_len={}, target_channel={}",
            task_id,
            final_content.len(),
            cont_data.channel
        );
    }

    // 7. 收口（发现 F 根修）：最终回复已持久化/投递，此刻才回收
    // 内存条目 + 磁盘快照（原 step 3 提前整删的替代落点）。
    manager.finish_handling(task_id).await;

    // Emit conversation_end observer event.
    let duration_ms = start_time.elapsed().as_millis() as u64;
    if let Some(ref mgr) = observer_manager {
        let event = crate::loop_executor::ObserverEvent::ConversationEnd {
            trace_id: trace_id.clone(),
            session_key: format!("continuation-{}", task_id),
            total_rounds: rounds_executed,
            duration_ms,
            content: final_content.clone(),
            channel: cont_data.channel.clone(),
            chat_id: cont_data.chat_id.clone(),
        }
        .to_conversation_event();
        mgr.emit_sync(event).await;
    }
}

/// Execute a single tool call during continuation processing.
///
/// TODO: DEL（续行回主路 2026-11-12）：随 [`handle_cluster_continuation`]
/// 退役——裸 `tool.execute` 绕过 dispatch 瀑布正是旧路径的结构性缺陷
/// （安全 8 层/审批/estop 全部缺席），新路径经主循环全管线执行。
async fn execute_tool_for_continuation<T: ToolLookup>(
    tools: &T,
    tc: &ToolCallInfo,
    channel: &str,
    chat_id: &str,
) -> ContinuationToolResult {
    let context = RequestContext::new(channel, chat_id, "continuation", "continuation_session");

    match tools.get_tool(&tc.name) {
        Some(tool) => match tool.execute(&tc.arguments, &context).await {
            Ok(output) => ContinuationToolResult {
                for_llm: output,
                ..Default::default()
            },
            Err(e) => ContinuationToolResult {
                error: Some(e.clone()),
                ..Default::default()
            },
        },
        None => ContinuationToolResult {
            error: Some(format!("Unknown tool '{}'", tc.name)),
            ..Default::default()
        },
    }
}

/// [`ContinuationStore::list_pending`] 的条目流注入核（BUG-20261223-044：
/// std ReadDir 两平台均无真 OS 确定性中途失败触发形态，逐项 Err 臂的回归
/// 锁经故障拼接注入）。中途 Err = warn 后按已枚举部分收尾——截断清单
/// 可能漏快照（恢复不完整可观测），不虚构、不崩。
fn list_pending_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
) -> Vec<String> {
    let mut task_ids = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                warn!(
                    "[Continuation] 挂起清单枚举中断：{e}——按已枚举部分收尾 \
                     （漏掉的快照本轮不恢复）"
                );
                break;
            }
        };
        let path = entry.path();
        if path.extension().map(|e| e == "json").unwrap_or(false)
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            task_ids.push(stem.to_string());
        }
    }
    task_ids
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

// 覆盖率补充批次：图片重水合 helpers / no-vision 投影 / stale_task_ids /
// 磁盘快照剥字节 / 内存 map 同步入口 / wait 双检。
#[cfg(test)]
mod cov_tests;

// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;

// Wave6B 覆盖率收尾批次：no-vision 重复占位跳过 / 磁盘快照逐轮重水合
// else 臂 / list_bg_spawn_pending_sync 三分支 / 单飞闸认领失败早退。
#[cfg(test)]
mod cov2_tests;

// save 原子写回归锁（往返/覆盖取最新/零 tmp 残留/崩溃残留
// 不进 pending）。
#[cfg(test)]
mod r14_atomic_save_tests;

// max_tokens 截断判定纯函数三态 + 续写循环行为面
// （续写追加 / 空内容 2 连停 / 预算耗尽注记 / 截断带 tool_calls 丢弃）。
#[cfg(test)]
mod truncation_tests;

// 续行回主路（2026-11-12）B1#2：apply_real_result_to_history 四场景
// （marker 原位替换 / 压缩折叠 user 兜底 / 合成快照 user 兜底 /
// task_failed Error 文本）+ 图片引用补挂 + 幂等覆盖。
#[cfg(test)]
mod apply_result_tests;

// BUG-20261130-100：effective_continuation_result 四态
// （占位被替换 / 真实幸存胜 not-found / 幂等重发 / 追加兜底）+
// 多槽位精确取位，均走 merge→effective 组合链。
#[cfg(test)]
mod effective_result_tests;
