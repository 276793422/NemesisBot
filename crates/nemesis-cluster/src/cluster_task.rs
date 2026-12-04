//! Cluster task management: work queue and task list for the cluster agent.
//!
//! The cluster agent processes peer_chat requests asynchronously via a work queue
//! and task list. Tasks can be new requests or resumed tasks (after async RPC callbacks).

use std::path::{Path, PathBuf};

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// Status of a cluster task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    WaitingRemote,
    Completed,
    Failed,
    /// A 侧（board coordinator）下行取消（task_cancel）。终态：
    /// 排队任务出队时直接报错回收；执行中任务经 CancellationToken 中断。
    Cancelled,
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "pending"),
            Self::Running => write!(f, "running"),
            Self::WaitingRemote => write!(f, "waiting_remote"),
            Self::Completed => write!(f, "completed"),
            Self::Failed => write!(f, "failed"),
            Self::Cancelled => write!(f, "cancelled"),
        }
    }
}

/// `cancel_task` 的结局（gateway task_cancel RPC handler 回 A 端的依据）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CancelOutcome {
    /// 无此任务（已完结回收或从未存在）。
    NotFound,
    /// 排队中（Pending/WaitingRemote）→ 已标 Cancelled，不会再执行。
    QueuedCancelled,
    /// 执行中 → 已标 Cancelled 并触发 CancellationToken（agent loop 尽快中断）。
    RunningCancelled,
    /// 已是终态（附具体状态串）——幂等无操作。
    AlreadyTerminal { status: String },
}

/// 出队执行结局（消费方出队序列原子化）。
#[derive(Debug, Clone)]
pub enum DequeueOutcome {
    /// 任务不存在（从未入册或已回收）。
    Missing,
    /// 出队时已被取消——终态保持 Cancelled 未被触碰，调用方走取消回收，
    /// **不得执行**（A 端已收到 QueuedCancelled 承诺）。
    Cancelled(ClusterTask),
    /// 已原子置 Running，返回任务快照，调用方照常执行。
    Started(ClusterTask),
}

/// Origin of a cluster task (who sent the request).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSource {
    /// Node ID of the request origin.
    pub node_id: String,
    /// RPC address of the origin node (for sending callbacks).
    pub rpc_address: String,
    /// Session key from the original request.
    pub session_key: String,
}

/// A task in the cluster agent's task list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterTask {
    /// Unique task identifier.
    pub task_id: String,
    /// Who sent this request.
    pub source: TaskSource,
    /// Current task status.
    pub status: TaskStatus,
    /// Original request content.
    pub content: String,
    /// Serialized conversation snapshot (saved when __ASYNC__ is detected).
    pub conversation: Option<serde_json::Value>,
    /// Child task ID we are waiting for (used for callback matching).
    pub waiting_for_task_id: Option<String>,
    /// Tool call ID that triggered __ASYNC__ (used for resume injection).
    pub waiting_tool_call_id: Option<String>,
    /// Callback result injected when the child task completes.
    pub callback_result: Option<String>,
    /// 集群专业职能框架：本任务要求的执行职能 slug（`family[:spec]`，
    /// 已由派发端归一小写）。None = 无职能需求（B 端仅渲染稳定前缀）。
    /// 职能文本从不跨越 RPC：A 端只传 slug，B 端从本节点磁盘/内置目录渲染。
    #[serde(default)]
    pub required_profession: Option<String>,
    /// 二期用量账（异步多跳根修）：async 挂起前已消耗的
    /// token 用量差值（`task_usage_delta` JSON 形态：input_tokens/output_tokens/
    /// requests/cost_usd）。此前首跳用量在 `execute_new_task` 检出 __ASYNC__
    /// 后随 `usage_before` 局部变量一起丢失，`resume_task` 重新快照后最终
    /// 回调只报续行轮差值——多跳任务的首跳消耗从未回传 A 端记账（注释还
    /// 谎称「已在 execute_new_task 成功回调时报过」——异步路径根本没有
    /// 成功回调）。resume 完成时合并（饱和加法）上报。
    #[serde(default)]
    pub async_usage_stash: Option<serde_json::Value>,
    /// b（三期）：mandate 执行期守卫投影——B 端前置闸验签
    /// 通过后从 mandate body 派生（[`crate::roaming::mandate::enforcement_from_body`]），
    /// 随任务进执行面（cluster_agent set 进
    /// AgentLoop guard 槽）。None = 无 mandate（旧节点兼容/verify 放行）。
    /// serde default 兼容旧任务记录/async state 回读。
    #[serde(default)]
    pub mandate: Option<nemesis_types::cluster::MandateEnforcement>,
    /// a ④：派发代际号——A 端 claim 时按该 issue 已有派发行数
    /// 计算（首派 0、第 N 次重派 N-1），随下行 payload 到 B 端存进任务，
    /// 回调时原样回声（`dispatch_generation` 键）。A 端写回闸据此拒绝旧代
    /// 迟到回调覆盖新一代派发状态。None = 上行 payload 无此键（旧 A 端
    /// 兼容），回声缺席 = A 端写回闸放行。
    #[serde(default)]
    pub dispatch_generation: Option<i64>,
    /// 无人值守自动放行旗标（BUG：无人值守看板 worker 会话不自动挂审批
    /// 放行）——A 端派发载荷顶层 `board_unattended`（true = 本任务是
    /// 无人值守看板任务），B 端按它给 `task.source.session_key` 挂会话级
    /// 全部放行守卫（cluster_agent 执行窗 RAII，审计归因保持
    /// `session_allow_all`）。None = 上行 payload 无此键（旧 A 端兼容，
    /// 不挂守卫 = 旧行为逐张审批卡）。
    #[serde(default)]
    pub board_unattended: Option<bool>,
    /// 受理时刻（RFC3339，本地时区）。崩溃恢复重提按它排序——FIFO 执行
    /// 顺序跨重启延续（DashMap iter 序是平台细节，2026-11-14 审查发现
    /// A）。serde default 兼容旧 tasks.json（缺键 = 空串，排序时解析
    /// 失败排最后，stable 同组保序不丢任务）。
    #[serde(default)]
    pub created_at: String,
}

// ---------------------------------------------------------------------------
// ClusterWorkQueue
// ---------------------------------------------------------------------------

/// 取证请求 marker（压测②统一定义）：master 评审链
/// （nemesisbot `board_review::build_selfcheck_prompt`）构造取证 prompt 的
/// 头部形态；worker 侧 PeerChatHandler 据此判定取证任务走优先通道
/// （[`ClusterWorkQueue::submit_priority`]）。改文案两处同源。
pub const SELFCHECK_PROMPT_MARKER: &str = "[取证请求 board_selfcheck:";

/// 试玩取证 marker（触点体系 P3 机器行为闸，与
/// [`SELFCHECK_PROMPT_MARKER`] 同源同形态）：master 评审链
/// （nemesisbot `board_review::prototype_gate`）构造试玩+红队取证 prompt
/// 的头部形态；worker 侧 PeerChatHandler 据此判定试玩任务走优先通道
/// （原型里程碑单的评审在 master 侧挂起等待，插队理由与取证同款）。
/// 改文案两处同源。
pub const PLAYTEST_PROMPT_MARKER: &str = "[试玩取证 board_playtest:";

/// FIFO work queue backed by an mpsc channel.
///
/// Producers (PeerChatHandler, callback handler) submit task IDs;
/// the cluster agent loop consumes them one at a time.
///
/// 压测②（三设备）：在普通 FIFO 之外带一条**取证优先通道**——
/// 评审链的 取证→回报→二段评审 与正式任务共用本队列时会被串行排队拖长
/// （/ 实测 50+ 分钟）。取证任务短平快且评审挂起等待时效敏感，
/// 消费侧绝对插队；正式任务不饿死（取证量是每单个位数的短任务）。
pub struct ClusterWorkQueue {
    tx: mpsc::Sender<String>,
    rx: Mutex<mpsc::Receiver<String>>,
    /// 取证优先通道（`submit_priority` 入口；`next` 先清空再 select）。
    prio_tx: mpsc::Sender<String>,
    prio_rx: Mutex<mpsc::Receiver<String>>,
}

impl ClusterWorkQueue {
    pub fn new(capacity: usize) -> Self {
        let (tx, rx) = mpsc::channel(capacity);
        let (prio_tx, prio_rx) = mpsc::channel(capacity);
        Self {
            tx,
            rx: Mutex::new(rx),
            prio_tx,
            prio_rx: Mutex::new(prio_rx),
        }
    }

    /// Submit a task ID to the queue (non-blocking).
    pub fn submit(&self, task_id: String) -> Result<(), String> {
        self.tx
            .try_send(task_id)
            .map_err(|e| format!("work queue full: {}", e))
    }

    /// Submit an evidence (board_selfcheck) task ID to the **priority**
    /// lane (non-blocking). 消费侧先清空优先通道再与普通通道 select——
    /// 正式任务执行期间到达的取证任务在下一轮取号时绝对插队。
    pub fn submit_priority(&self, task_id: String) -> Result<(), String> {
        self.prio_tx
            .try_send(task_id)
            .map_err(|e| format!("work queue full: {}", e))
    }

    /// 背压提交（async）：容量满时等待消费者腾位而不是立即失败。
    ///
    /// 供崩溃恢复重提路径使用（2026-11-14 审查发现 A 根修）：恢复的
    /// 排队任务超过队列容量时，旧路径 `submit`（try_send）硬塞，塞不进
    /// 的只 warn——任务在 task list 是 Pending、队列里没有、无人重提，
    /// 悬空到下次重启。恢复路径没有「拒单回滚 + error ACK」的出口
    /// （受理路径保持 [`Self::submit`] 快速拒单语义不变），必须背压
    /// 等待。`Err` 仅在 receiver 掉线（队列本体已 drop = 停机窗口）
    /// 时出现，调用方据此放弃剩余任务（任务表持久化仍在，下次启动
    /// 恢复）。
    pub async fn submit_backpressure(&self, task_id: String) -> Result<(), String> {
        self.tx
            .send(task_id)
            .await
            .map_err(|e| format!("work queue closed: {}", e))
    }

    /// Get the sender handle for cloning.
    pub fn sender(&self) -> mpsc::Sender<String> {
        self.tx.clone()
    }

    /// Wait for the next task ID (async, zero-cost when idle).
    ///
    /// Returns `None` if the sender side is dropped (all producers gone).
    /// The caller should handle `None` appropriately (e.g., break the event loop).
    pub async fn next(&self) -> Option<String> {
        // 优先通道先非阻塞清空（绝对插队）；剩余竞态窗口由下方 select 兜。
        {
            let mut prio = self.prio_rx.lock().await;
            if let Ok(id) = prio.try_recv() {
                return Some(id);
            }
        }
        // guard 必须绑定到 let 才能活得过语句（recv() future 借用它）。
        let mut prio_guard = self.prio_rx.lock().await;
        let prio_fut = prio_guard.recv();
        let mut normal_guard = self.rx.lock().await;
        let normal_fut = normal_guard.recv();
        tokio::select! {
            r = prio_fut => r,
            r = normal_fut => r,
        }
    }
}

// ---------------------------------------------------------------------------
// ClusterTaskList
// ---------------------------------------------------------------------------

/// Thread-safe task list backed by DashMap with optional disk persistence.
pub struct ClusterTaskList {
    tasks: DashMap<String, ClusterTask>,
    /// 执行中任务的取消令牌（per-task cancel）：task_id → token。
    /// cluster_agent 在 run 前 register、run 后 unregister；cancel_task 命中
    /// 执行中任务时 token.cancel() 让 agent loop 尽快中断。
    running_tokens: DashMap<String, tokio_util::sync::CancellationToken>,
    data_dir: PathBuf,
}

impl ClusterTaskList {
    /// Create a new task list. `data_dir` is the base directory for persistence.
    pub fn new<P: AsRef<Path>>(data_dir: P) -> Self {
        Self {
            tasks: DashMap::new(),
            running_tokens: DashMap::new(),
            data_dir: data_dir.as_ref().to_path_buf(),
        }
    }

    /// Create a new task and add it to the list.
    pub fn create_task(&self, task: ClusterTask) {
        tracing::info!(
            task_id = %task.task_id,
            status = %task.status,
            "[ClusterTaskList] Creating task"
        );
        self.tasks.insert(task.task_id.clone(), task);
    }

    /// 原子 check-and-insert：同 task_id 在途（Pending/Running/WaitingRemote）
    /// → `Err(existing_status)`；空位或终态残留 → 插入新任务并 `Ok`。
    ///
    /// BUG-20261114-024 并发投递窗口补强：RPC server 每帧 tokio::spawn，
    /// `PeerChatHandler::handle` 虽无 await 但多线程 runtime 下可真并行——
    /// 「get_task 检查 → create_task 插入」两步分离时，两个并发 handler
    /// 可在对方插入前各自通过检查 → 双登记双入队（顺序闸拦不住同时到达）。
    /// 检查与插入收进单个 DashMap entry 锁后，同 id 并发受理恰有一个胜者。
    /// 终态残留放行（覆盖）与顺序闸同纪律：complete_task 正常即移除，
    /// 残留视为异常态，宁可放行不可误伤合法重发。
    /// 注意：持有 entry 锁期间不做任何磁盘持久化——persist 面若内部
    /// `tasks.iter()`（见 persist_to_disk），与 entry 锁同 key 相互等待会
    /// 死锁（save_async_state 顶部注释同款纪律）；落盘在 entry guard 归还
    /// **之后**执行。
    ///
    /// NB-CODE-009 受理即落盘：此前首个持久化点在 save_async_state /
    /// inject_callback（任务真正开跑时）——B 端串行消费者的排队窗口（可被
    /// 长 LLM 任务拉长到 30 分钟级）内崩溃，排队任务在 tasks.json 无任何
    /// 记录，重启 restore_from_disk + recover_task_ids 重提队列时无物可
    /// 恢复，任务凭空丢失。受理成功即落盘后，「已受理的任务崩溃不丢」
    /// 成立：排队中崩溃 → 重启重提队列照常执行。落盘失败只 warn 不改
    /// 受理结果（内存任务照常排队执行；下一个持久化点 save_async_state /
    /// inject_callback 会重试全量落盘）。
    ///
    /// Returns `Err(existing_status)` when an in-flight task with the same id
    /// already exists; `Ok(())` when the new task was registered.
    pub fn create_task_if_absent(&self, task: ClusterTask) -> Result<(), TaskStatus> {
        use dashmap::mapref::entry::Entry;
        tracing::info!(
            task_id = %task.task_id,
            status = %task.status,
            "[ClusterTaskList] Creating task (atomic if-absent)"
        );
        let task_id = task.task_id.clone();
        let outcome = match self.tasks.entry(task_id.clone()) {
            Entry::Occupied(mut occupied) => {
                let existing_status = occupied.get().status;
                if matches!(
                    existing_status,
                    TaskStatus::Pending | TaskStatus::Running | TaskStatus::WaitingRemote
                ) {
                    Err(existing_status)
                } else {
                    occupied.insert(task);
                    Ok(())
                }
            }
            Entry::Vacant(vacant) => {
                vacant.insert(task);
                Ok(())
            }
        };
        // Entry guard 已归还——persist_to_disk 内部 iter 不再与 entry 锁互等。
        if outcome.is_ok()
            && let Err(e) = self.persist_to_disk()
        {
            tracing::warn!(
                task_id = %task_id,
                error = %e,
                "[ClusterTaskList] Failed to persist task index after create (queued task not crash-safe until next persist point)"
            );
        }
        outcome
    }

    /// Get a task by ID.
    pub fn get_task(&self, task_id: &str) -> Option<ClusterTask> {
        self.tasks.get(task_id).map(|r| r.value().clone())
    }

    /// Update the status of a task.
    pub fn update_status(&self, task_id: &str, status: TaskStatus) {
        if let Some(mut task) = self.tasks.get_mut(task_id) {
            task.status = status;
        }
    }

    /// Atomically save the async state when __ASYNC__ is detected.
    ///
    /// Sets conversation snapshot, waiting_for_task_id, waiting_tool_call_id,
    /// and status to WaitingRemote in a single DashMap entry update.
    ///
    /// 内存态更新为权威依据、照常先行；磁盘持久化（会话快照 + 任务索引）失败
    /// 聚合进返回值（NB-CODE-008）——恢复面静默失效必须让调用方可感知。
    pub fn save_async_state(
        &self,
        task_id: &str,
        child_task_id: String,
        tool_call_id: String,
        conversation: serde_json::Value,
    ) -> Result<(), String> {
        let mut persist_errors: Vec<String> = Vec::new();
        // Update task state and persist conversation in a single DashMap entry lock.
        // IMPORTANT: the persist_to_disk() call must happen AFTER the get_mut guard
        // is dropped, because persist_to_disk() calls self.tasks.iter() internally.
        // Holding get_mut + calling iter on the same DashMap causes a deadlock.
        {
            if let Some(mut task) = self.tasks.get_mut(task_id) {
                task.conversation = Some(conversation);
                task.waiting_for_task_id = Some(child_task_id);
                task.waiting_tool_call_id = Some(tool_call_id);
                task.callback_result = None;
                task.status = TaskStatus::WaitingRemote;
                tracing::info!(
                    task_id = %task_id,
                    "[ClusterTaskList] Saved async state"
                );
                // Persist conversation snapshot to disk (single file for large payload).
                if let Err(e) =
                    self.persist_conversation(task_id, task.conversation.as_ref().unwrap())
                {
                    persist_errors.push(format!("conversation snapshot: {e}"));
                }
            }
        }
        // Guard is dropped here — safe to iterate DashMap now.

        // Persist task index to disk so crash recovery can find this task on restart.
        // Without this, a crash during WaitingRemote means the task is lost permanently —
        // the requesting node would never receive a callback.
        if let Err(e) = self.persist_to_disk() {
            tracing::warn!(
                "[ClusterTaskList] Failed to persist task index after save_async_state: {}",
                e
            );
            persist_errors.push(format!("task index: {e}"));
        }

        if persist_errors.is_empty() {
            Ok(())
        } else {
            Err(persist_errors.join("; "))
        }
    }

    /// Find the parent task ID that is waiting for a given child task ID.
    /// Used by the callback handler to route callbacks.
    pub fn find_by_child_task_id(&self, child_task_id: &str) -> Option<String> {
        for entry in self.tasks.iter() {
            if entry.value().waiting_for_task_id.as_deref() == Some(child_task_id) {
                return Some(entry.key().clone());
            }
        }
        None
    }

    /// 写入 async 挂起前的用量暂存（二期多跳账）。调用方
    /// （cluster_agent）紧跟着调 [`Self::save_async_state`]——落盘的任务
    /// 索引自然带上本字段，崩溃恢复后 resume 仍能合并首跳用量。
    pub fn set_async_usage_stash(&self, task_id: &str, usage: Option<serde_json::Value>) {
        if let Some(mut task) = self.tasks.get_mut(task_id) {
            task.async_usage_stash = usage;
        }
    }

    /// Atomically inject a callback result into a waiting task.
    ///
    /// Sets callback_result, clears waiting_for_task_id (we've received the callback),
    /// and sets status back to Pending so the work queue can pick it up.
    ///
    /// Note: `waiting_for_task_id` is intentionally cleared because:
    /// 1. The callback for this child task has arrived — we no longer wait for it.
    /// 2. If resume_execution triggers another __ASYNC__, save_async_state will set a
    ///    new waiting_for_task_id for the next hop (e.g., B→C→D chain).
    /// 3. Prevents a stale child_task_id from matching future callbacks with the same ID.
    ///
    /// 注入后立即落盘（NB-CODE-007）：内存态 Pending + callback_result 若只存在于
    /// 内存，父任务 resume（LLM 分钟级）窗口内崩溃 → 重启恢复成 WaitingRemote →
    /// 回调结果丢失 → 父任务重跑、子任务重复执行。落盘把该窗口收窄到 resume
    /// 执行中崩溃（走 快照链的固有窗口）。失败透传给调用方（NB-CODE-008 同款
    /// 诚实化）。
    pub fn inject_callback(&self, task_id: &str, response: &str) -> Result<(), String> {
        // 取消守卫：任务已被 task_cancel 下行取消（终态）→ 迟到的
        // 回调不得把它复活回 Pending（防多跳回调链重新入队）；直接回收清理。
        // LOW-4（四轮审计）：取消判定放进 get_mut guard **内**
        // 原子完成——旧「先 get 读状态、drop 后再 get_mut 写」与 cancel_task
        // 的 update_status 交错（读在取消前、写在取消后）可把刚取消的任务
        // 复活回 Pending（重跑一次）。注意不能在 guard 持有期间调
        // complete_task（其内部 remove/iter 同一把 DashMap）——取消分支先
        // 记录、guard 归还后再清理。
        let was_cancelled = match self.tasks.get_mut(task_id) {
            Some(mut task) => {
                if task.status == TaskStatus::Cancelled {
                    true
                } else {
                    task.callback_result = Some(response.to_string());
                    task.waiting_for_task_id = None;
                    task.status = TaskStatus::Pending;
                    tracing::info!(
                        task_id = %task_id,
                        "[ClusterTaskList] Injected callback, status → Pending"
                    );
                    false
                }
            }
            None => false,
        };
        if was_cancelled {
            tracing::info!(
                task_id = %task_id,
                "[ClusterTaskList] Late callback for cancelled task — dropping and cleaning up"
            );
            self.complete_task(task_id);
            return Ok(());
        }
        // Guard is dropped — safe to iterate DashMap（persist_to_disk 内部 iter）。
        self.persist_to_disk().map_err(|e| {
            tracing::warn!(
                task_id = %task_id,
                error = %e,
                "[ClusterTaskList] Failed to persist task index after inject_callback"
            );
            format!("persist after inject_callback: {e}")
        })
    }

    // -- per-task cancel-------------------------------------------

    /// 执行前注册取消令牌（cluster_agent 的 execute_new_task / resume 路径
    /// 在 run_with_trace 前调用；run 结束后必须 unregister）。
    pub fn register_cancel_token(&self, task_id: &str, token: tokio_util::sync::CancellationToken) {
        self.running_tokens.insert(task_id.to_string(), token);
    }

    /// 执行后注销取消令牌（任务离开执行态即清——避免 DashMap 泄漏）。
    pub fn unregister_cancel_token(&self, task_id: &str) {
        self.running_tokens.remove(task_id);
    }

    /// 取消任务（A 侧 task_cancel 下行落点）。按任务当前状态分派：
    /// - Pending/WaitingRemote → 直接标 Cancelled（排队中不会被执行；
    ///   WaitingRemote 的迟到回调由 inject_callback 的取消守卫拦下）。
    /// - Running → 标 Cancelled + token.cancel()（agent loop 尽快中断）。
    /// - Completed/Failed/Cancelled → AlreadyTerminal（幂等无操作）。
    ///
    /// 原子裁决（BUG-20261108-015，inject_callback LOW-4 / begin_execution
    /// BUG-20261029-140 同族第三成员）：旧实现「get 读快照 → update_status
    /// 写 Cancelled」两步分离，begin_execution 的原子 get_mut 落在窗口内时
    /// 先赢得 Pending→Running，本方基于过期快照仍走排队分支覆盖为
    /// Cancelled 并返回 QueuedCancelled——承诺「不会再执行」为假、任务已
    /// Started 且 token 永不发射。现把「状态判定 + 转移 + 分支回报」收进
    /// 单个 get_mut 临界区：cancel 与 begin 谁先拿锁谁赢，败方读到胜方
    /// 结果如实分派（QueuedCancelled ⟺ 任务确实没被执行；RunningCancelled
    /// ⟺ token 必发射）。token 发射在临界区外——running_tokens 是独立
    /// DashMap 无锁序交叉，remove 与 unregister_cancel_token 竞态幂等
    /// （拿不到即对方已清，跳过无害）；guard 持有期间不做任何可能 iter
    /// 本 map 的调用（LOW-4 纪律）。
    pub fn cancel_task(&self, task_id: &str) -> CancelOutcome {
        let mut should_cancel_token = false;
        let outcome = match self.tasks.get_mut(task_id) {
            None => CancelOutcome::NotFound,
            Some(mut task) => match task.status {
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled => {
                    CancelOutcome::AlreadyTerminal {
                        status: task.status.to_string(),
                    }
                }
                TaskStatus::Pending | TaskStatus::WaitingRemote => {
                    let was = task.status;
                    task.status = TaskStatus::Cancelled;
                    tracing::info!(
                        task_id = %task_id,
                        "[ClusterTaskList] Cancelled queued task (was {was})"
                    );
                    CancelOutcome::QueuedCancelled
                }
                TaskStatus::Running => {
                    task.status = TaskStatus::Cancelled;
                    should_cancel_token = true;
                    CancelOutcome::RunningCancelled
                }
            },
        };
        if should_cancel_token && let Some((_, token)) = self.running_tokens.remove(task_id) {
            token.cancel();
            tracing::info!(
                task_id = %task_id,
                "[ClusterTaskList] Cancelled running task (token fired)"
            );
        }
        outcome
    }

    /// 出队执行原子化（inject_callback 的 LOW-4 同族）：
    /// 旧消费序列 get_task 读快照 → 内存检查 Cancelled → update_status(Running)
    /// 三步分离，cancel_task 落在检查与转移之间时（读 Pending → 过检 → 写
    /// Cancelled）终态被随后的 update_status(Running) 无条件覆盖——A 端已收
    /// QueuedCancelled 承诺（「不会再执行」），任务却照常执行到底。本方法把
    /// 「取消判定 + 状态转移 + 快照返回」收进单个 get_mut 临界区：Cancelled →
    /// 拒绝执行且终态不被触碰；其余状态（Pending/WaitingRemote/恢复路径任意
    /// 非终态）→ 原子置 Running 并返回快照（与旧无条件转移等价）；不存在 →
    /// Missing。guard 持有期间不调 persist_to_disk/complete_task（内部 iter
    /// 同一把 DashMap，LOW-4 注释同款纪律）；与 update_status 同为纯内存态，
    /// 落盘语义随任务既有的 persist 节点。
    pub fn begin_execution(&self, task_id: &str) -> DequeueOutcome {
        match self.tasks.get_mut(task_id) {
            Some(mut task) => {
                if task.status == TaskStatus::Cancelled {
                    return DequeueOutcome::Cancelled(task.clone());
                }
                task.status = TaskStatus::Running;
                DequeueOutcome::Started(task.clone())
            }
            None => DequeueOutcome::Missing,
        }
    }

    /// Mark a task as completed and clean up resources.
    ///
    /// Removes the conversation snapshot from memory and disk, removes the task entry,
    /// then updates the task index on disk so stale entries don't accumulate across restarts.
    pub fn complete_task(&self, task_id: &str) {
        // Delete conversation file from disk.
        // LOW-5（四轮审计）：韧性删除——Windows 瞬时句柄对单文件
        // 同理成立，裸 remove_file 单发失败 = 残留文件（AV/索引器释放后无人
        // 再清）。
        let conv_path = self.conversation_path(task_id);
        if conv_path.exists() && !crate::fsutil::remove_file_resilient(&conv_path) {
            tracing::warn!(
                path = %conv_path.display(),
                "[ClusterTaskList] Failed to delete conversation file（重试耗尽，残留）"
            );
        }
        self.tasks.remove(task_id);
        tracing::info!(
            task_id = %task_id,
            "[ClusterTaskList] Task completed and removed"
        );

        // Update disk index after removal. If we skip this and the process crashes,
        // the next restart would restore a completed task that no longer has a
        // conversation file — it would fail immediately on resume, which is harmless
        // but noisy. Keeping the index clean avoids this.
        if let Err(e) = self.persist_to_disk() {
            tracing::warn!(
                "[ClusterTaskList] Failed to persist task index after complete_task: {}",
                e
            );
        }
    }

    /// 防御性清扫内存中残留的终态任务（BUG-3）。
    ///
    /// 正常路径 [`Self::complete_task`] 在所有执行出口移除条目（成功/失败/
    /// 取消-出队），终态条目本不应驻留内存——磁盘持久化同样过滤终态。
    /// 残留只可能来自退化情形（如拒绝回滚遗漏、未来路径忘记清理），
    /// 见即清扫、无需时间戳。逐条走 `complete_task`（连带删除会话快照
    /// 文件 + 单次索引落盘）。返回清扫条数。
    pub fn remove_terminal_tasks(&self) -> usize {
        let stale: Vec<String> = self
            .tasks
            .iter()
            .filter(|e| {
                matches!(
                    e.value().status,
                    TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
                )
            })
            .map(|e| e.key().clone())
            .collect();
        let n = stale.len();
        for task_id in &stale {
            self.complete_task(task_id);
        }
        if n > 0 {
            tracing::info!(
                count = n,
                "[ClusterTaskList] Swept {} leftover terminal task(s)",
                n
            );
        }
        n
    }

    // -- Persistence helpers ------------------------------------------------

    fn conversation_path(&self, task_id: &str) -> PathBuf {
        // （三轮审计）：task_id 在 B 端来自远端载荷——路径
        // 成分前消毒（crate 单一包装），否则 `data_dir/cluster/{task_id}.json`
        // 裸拼让认证对端可任意路径写（persist_conversation）/删
        // （complete_task）。写入（persist）与恢复（restore_from_disk 按
        // tasks.json 索引里的原 id 反查）都走本函数，映射自动对称。
        self.data_dir.join("cluster").join(format!(
            "{}.json",
            crate::fsutil::safe_task_file_name(task_id)
        ))
    }

    fn persist_conversation(
        &self,
        task_id: &str,
        conversation: &serde_json::Value,
    ) -> Result<(), String> {
        let path = self.conversation_path(task_id);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_string_pretty(conversation) {
            Ok(json) => {
                // 统一原子写入。
                nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
                    .map_err(|e| {
                        tracing::warn!(
                            path = %path.display(),
                            error = %e,
                            "[ClusterTaskList] Failed to persist conversation"
                        );
                        format!("write {}: {e}", path.display())
                    })
            }
            Err(e) => {
                tracing::warn!(
                    task_id = %task_id,
                    error = %e,
                    "[ClusterTaskList] Failed to serialize conversation"
                );
                Err(format!("serialize conversation: {e}"))
            }
        }
    }

    /// Restore tasks and conversations from disk.
    /// Called at startup to recover from crashes.
    pub fn restore_from_disk(&self) -> Result<(), String> {
        let tasks_path = self.data_dir.join("cluster").join("tasks.json");
        if !tasks_path.exists() {
            return Ok(());
        }

        let data = std::fs::read_to_string(&tasks_path)
            .map_err(|e| format!("Failed to read tasks.json: {}", e))?;

        let tasks: Vec<ClusterTask> = serde_json::from_str(&data)
            .map_err(|e| format!("Failed to parse tasks.json: {}", e))?;

        let mut restored = 0;
        for task in tasks {
            let task_id = task.task_id.clone();
            let status = task.status;

            // Try to restore conversation from disk if needed.
            // Pending 也要补：inject_callback 落盘（NB-CODE-007）后崩溃恢复的
            // 任务是 Pending + callback_result——resume 执行同样需要 conversation。
            let mut task = task;
            if task.conversation.is_none()
                && matches!(status, TaskStatus::Pending | TaskStatus::WaitingRemote)
            {
                let conv_path = self.conversation_path(&task_id);
                // 写侧 write_file_atomic 原子，读侧遇到的损坏
                // 只剩外部篡改/历史残留/磁盘问题——正是需要第一个可见信号的场景
                // （session 坏档 WARN 同族口径， 的漏网点）。跳过
                // 语义不变：不炸、任务照常恢复，但丢上下文必须 loud 留痕。
                if conv_path.exists() {
                    match std::fs::read_to_string(&conv_path) {
                        Ok(conv_data) => match serde_json::from_str(&conv_data) {
                            Ok(conv) => task.conversation = Some(conv),
                            Err(e) => tracing::warn!(
                                task_id = %task_id,
                                path = %conv_path.display(),
                                "[ClusterTaskList] Corrupt conversation file, task restored \
                                 without context: {}",
                                e
                            ),
                        },
                        Err(e) => tracing::warn!(
                            task_id = %task_id,
                            path = %conv_path.display(),
                            "[ClusterTaskList] Failed to read conversation file, task \
                             restored without context: {}",
                            e
                        ),
                    }
                }
            }

            // Only restore tasks that are still in progress.
            if matches!(status, TaskStatus::Pending | TaskStatus::WaitingRemote) {
                tracing::info!(
                    task_id = %task_id,
                    status = %status,
                    "[ClusterTaskList] Restoring task from disk"
                );
                self.tasks.insert(task_id, task);
                restored += 1;
            }
        }

        tracing::info!("[ClusterTaskList] Restored {} tasks from disk", restored);
        Ok(())
    }

    /// Return all Pending task IDs and reset WaitingRemote tasks to Pending.
    ///
    /// Called at startup after `restore_from_disk()` to re-submit recovered tasks
    /// into the work queue.
    ///
    /// **Why WaitingRemote becomes Pending**: if we crashed while waiting for a
    /// remote callback, that callback is lost — the remote node already sent it
    /// while we were down. By resetting to Pending, the cluster agent will pick
    /// the task back up. If the remote node hasn't sent the callback yet, it will
    /// arrive later via `inject_callback()` and the task will be re-queued then.
    /// In the worst case (callback truly lost), the task will time out on the
    /// requesting node, which is the correct degradation.
    pub fn recover_task_ids(&self) -> Vec<String> {
        // 收集带 created_at（排序键）——DashMap iter 序是平台/插入序细节，
        // 恢复顺序必须是任务创建顺序：FIFO 语义跨重启延续，first_start
        // 逐条重提 work queue，顺序即执行顺序（2026-11-14 审查发现 A）。
        let mut recovered: Vec<(String, String)> = Vec::new(); // (created_at, task_id)
        for mut entry in self.tasks.iter_mut() {
            match entry.value().status {
                TaskStatus::Pending => {
                    tracing::info!(
                        task_id = %entry.key(),
                        "[ClusterTaskList] Recovering Pending task"
                    );
                    recovered.push((entry.value().created_at.clone(), entry.key().clone()));
                }
                TaskStatus::WaitingRemote => {
                    tracing::info!(
                        task_id = %entry.key(),
                        "[ClusterTaskList] Recovering WaitingRemote task → Pending (callback may be lost)"
                    );
                    entry.value_mut().status = TaskStatus::Pending;
                    recovered.push((entry.value().created_at.clone(), entry.key().clone()));
                }
                _ => {}
            }
        }

        // 按 created_at 排序（RFC3339 解析比较，不受时区偏移字面序误导；
        // 解析失败排最后——stable sort 保持同组原序，不丢任务）。
        recovered.sort_by(|a, b| {
            let ka = chrono::DateTime::parse_from_rfc3339(&a.0).ok();
            let kb = chrono::DateTime::parse_from_rfc3339(&b.0).ok();
            match (ka, kb) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
        });
        let task_ids: Vec<String> = recovered.into_iter().map(|(_, id)| id).collect();

        // Persist the status changes (WaitingRemote → Pending) to disk.
        if !task_ids.is_empty()
            && let Err(e) = self.persist_to_disk()
        {
            tracing::warn!("[ClusterTaskList] Failed to persist after recovery: {}", e);
        }

        tracing::info!(
            count = task_ids.len(),
            "[ClusterTaskList] Recovered {} tasks for re-queuing",
            task_ids.len()
        );
        task_ids
    }

    /// Re-queue orphaned non-terminal tasks after a dynamic stop/start cycle.
    ///
    /// 动态停启周期（tray/Dashboard）的孤儿恢复：`LifecycleService::stop`
    /// 在 graceful 信号后立即 abort agent loop——正执行中的任务在 await 点
    /// 被硬杀，状态残留在 Running（完成回调/complete_task 都没跑到）；
    /// WaitingRemote（async 挂起）若回调恰在停机窗口丢失则同样无人再触达。
    /// 而动态 start 不跑 restore_from_disk/recover_task_ids（那是进程启动
    /// 路径），孤儿无人消费；master 重派撞上 `create_task_if_absent` 的
    /// 非终态拒收（Err(Running)）→ 任务卡死到进程重启。
    ///
    /// 与 `recover_task_ids` 的 WaitingRemote→Pending 同语义（执行中断
    /// 但非终态 → 重提队列重跑，回调/结果丢失由 A 端超时重派兜底）——
    /// 本方法覆盖动态周期；进程启动路径无内存孤儿（tasks map 全新），
    /// 不需要本方法。Pending 不触碰（它们仍在队列里，新 loop 继续消费）。
    /// 返回重提的 task_id 列表（调用方负责入队）。
    pub fn requeue_orphan_running(&self) -> Vec<String> {
        let mut orphans: Vec<String> = Vec::new();
        for mut entry in self.tasks.iter_mut() {
            match entry.value().status {
                TaskStatus::Running => {
                    tracing::info!(
                        task_id = %entry.key(),
                        "[ClusterTaskList] Re-queuing orphaned Running task (dynamic stop/start cycle)"
                    );
                    entry.value_mut().status = TaskStatus::Pending;
                    orphans.push(entry.key().clone());
                }
                TaskStatus::WaitingRemote => {
                    tracing::info!(
                        task_id = %entry.key(),
                        "[ClusterTaskList] Re-queuing orphaned WaitingRemote task → Pending (callback may be lost)"
                    );
                    entry.value_mut().status = TaskStatus::Pending;
                    orphans.push(entry.key().clone());
                }
                _ => {}
            }
        }
        if !orphans.is_empty()
            && let Err(e) = self.persist_to_disk()
        {
            tracing::warn!(
                "[ClusterTaskList] Failed to persist after orphan re-queue: {}",
                e
            );
        }
        orphans
    }

    /// Persist all active tasks to disk.
    pub fn persist_to_disk(&self) -> Result<(), String> {
        let dir = self.data_dir.join("cluster");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create cluster dir: {}", e))?;

        let active_tasks: Vec<ClusterTask> = self
            .tasks
            .iter()
            .filter(|e| {
                !matches!(
                    e.value().status,
                    TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
                )
            })
            .map(|e| e.value().clone())
            .collect();

        let json = serde_json::to_string_pretty(&active_tasks)
            .map_err(|e| format!("Failed to serialize tasks: {}", e))?;

        let path = dir.join("tasks.json");
        // 统一原子写入。
        nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
            .map_err(|e| format!("Failed to write tasks.json: {}", e))?;

        tracing::info!(
            count = active_tasks.len(),
            "[ClusterTaskList] Persisted {} active tasks to disk",
            active_tasks.len()
        );
        Ok(())
    }
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
