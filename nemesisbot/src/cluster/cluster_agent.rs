//! 【游离域标记 2026-12-11】集群/桥接域已归目录 cluster/（批0 2026-12-11），仍未回归底层
//! crate（nemesis-cluster）。未来要修复、独立、继续整合。
//!
//! Cluster agent event loop.
//!
//! Processes cluster tasks from the work queue using a full AgentLoop.
//! Supports new tasks (run_with_trace) and resumed tasks (resume_execution
//! after async callback). Detects __ASYNC__ results for multi-hop chain calls.
//!
//! Swarm （worker 被动响应）：第三 select 臂消费看板讨论唤醒事件
//! （[`nemesis_types::cluster::DiscussionEvent`]）——任务间隙跑一轮轻量
//! agent，[SILENT] 判定沉默，非静默回帖 master。讨论是分钟级不是秒级，
//! 忙碌时排队天然成立（诚实定位「任务间隙参与讨论」）。

use std::sync::Arc;
use std::time::Duration;

use nemesis_agent::context::RequestContext;
use nemesis_agent::instance::AgentInstance;
use nemesis_agent::r#loop::AgentLoop;
use nemesis_agent::turn_guard::ESCALATION_MARKER;
use nemesis_agent::types::AgentConfig;
use nemesis_agent::types::AgentEvent;
use nemesis_agent::types::ConversationTurn;
use nemesis_cluster::cluster_task::{
    ClusterTaskList, ClusterWorkQueue, DequeueOutcome, TaskStatus,
};
use nemesis_cluster::envelope::{self, Envelope, EnvelopeResponse};
use nemesis_cluster::rpc::client::RpcClient;
use nemesis_cluster::rpc::peer_chat_handler::{TaskResultPersister, send_callback_or_persist};
use nemesis_cluster::rpc_types::{ActionType, RPCRequest};
use nemesis_types::cluster::DiscussionEvent;

use crate::cluster::cluster_request_logger_observer::ClusterRequestLoggerObserver;
use crate::delivery::delivery_gate::{capture_task_delivery, delivery_base_tree};

/// turn_guard 退化三判 GiveUp 的兜底告知文案（`turn_guard::check_final_answer`
/// 在空答复重试耗尽时构造、以 Done 终局）。nemesis-agent 不导出该常量（crate
/// 边界），此处按值对齐；单真相源仍为 turn_guard——改文案须同步此处，否则
/// 空交付改判臂失配（wave_d 空交付测试会红，即回归锚）。
const DEGENERATE_GIVEUP_NOTICE: &str =
    "（模型多次未给出有效答复，已停止重试。请重试或换一种问法。）";

/// 六词失败纪律自报前缀（worker 契约 `cluster_worker.md` 失败纪律：失败上报
/// 首行 `失败类别：<六选一>`）。状态改判臂与 [`classify_terminal_failure`]
/// 的词→类桥共用（BUG-20261207-030：桥的可达前提）。
const FAILURE_REPORT_PREFIX: &str = "失败类别：";

/// GiveUp 兜底告知识别（段感知，2026-12-24 续跑吞结论修复配套）：worker turn
/// 终局的 GiveUp 通知可能带合成形态——`通知 + "\n" + 澄清行 + 分隔符 + 持有
/// 正文`（`nemesis_agent::held_text::compose_notice`，通知型合成恒通知在前）。
/// 首段（无持有 = 整串；有持有 = 通知+澄清行）与 [`DEGENERATE_GIVEUP_NOTICE`]
/// 对齐即命中——空交付改判臂对合成前后同口径。
fn is_degenerate_giveup(result: &str) -> bool {
    let seg = nemesis_agent::held_text::first_segment(result);
    let notice = nemesis_agent::held_text::NOTICE_HELD_CLARIFIER;
    seg.trim() == DEGENERATE_GIVEUP_NOTICE
        || seg.trim() == format!("{DEGENERATE_GIVEUP_NOTICE}\n{notice}")
}

// ---------------------------------------------------------------------------
// DiscussionInbox — 讨论事件入站箱（worker 生产者 → cluster agent loop）
// ---------------------------------------------------------------------------

/// 讨论事件入站箱：`nb_bus` handler / board.sync 补拉任务从这边投递，
/// cluster agent loop 的第三 select 臂从这边消费。
///
/// 为什么不直接传 Sender：cluster stop/start 周期会重新 spawn agent loop，
/// mpsc Receiver 无法二次取得；Inbox 里保存「当前活跃 loop 的 Sender」，
/// 每次 start 换入新的。stop 之后旧 Sender 随 loop 退出自然失联——send
/// 诚实失败（事件丢弃，board.sync 兜底补拉），不缓存不过期。
pub struct DiscussionInbox {
    tx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<DiscussionEvent>>>,
}

impl Default for DiscussionInbox {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscussionInbox {
    pub fn new() -> Self {
        Self {
            tx: std::sync::Mutex::new(None),
        }
    }

    /// 换入当前活跃 loop 的 sender（每次 adapter start 调用；旧 sender 随之丢弃）。
    pub fn set_sender(&self, tx: tokio::sync::mpsc::UnboundedSender<DiscussionEvent>) {
        *self
            .tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tx);
    }

    /// 投递事件。无活跃 loop（cluster 停了）/ 接收端已关闭（loop 刚退出）
    /// → Err，调用方记日志不重试（board.sync 是兜底）。
    // 消费方是 board_bus 的 worker handler（all(board, cluster) 门控）——
    // cluster-only 编译形态下无调用点，属预期裁剪而非死代码。
    #[cfg_attr(not(feature = "board"), allow(dead_code))]
    pub fn send(&self, event: DiscussionEvent) -> Result<(), String> {
        let guard = self
            .tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*guard {
            Some(tx) => tx
                .send(event)
                .map_err(|_| "discussion channel closed (loop exited)".to_string()),
            None => Err("no active cluster agent loop (cluster stopped)".to_string()),
        }
    }
}

/// 回帖投递失败 → 本地可见性注记回调（BUG-20261118 B.3 失败可见）。
/// 三参：唤醒事件 / 失败原因（人读）/ 回帖原文。实现面在 post_agent
/// 装配（写本节点 board.db 系统注记），None = 无注记通道（board 裁剪 /
/// board_store 缺席），投递点 WARN 兜底。类型刻意不引用 nemesis_board
/// ——cluster-only 编译形态（board feature 关）下本文件照常编译。
pub type ReplyFailureNote = Arc<dyn Fn(&DiscussionEvent, &str, &str) + Send + Sync>;

/// Run the cluster agent event loop.
///
/// This is the main entry point for the cluster agent. It loops forever,
/// taking tasks from the work queue and processing them one at a time
/// (讨论唤醒事件同队列串行——见模块注释).
///
/// **`config` vs `agent_loop`'s config**: these serve different purposes.
/// - `agent_loop`'s config: controls the LLM loop behavior (max_turns, provider, model).
/// - `config` parameter: 稳定前缀模板——system_prompt 由 agent_factory 装配
///   （IDENTITY/SOUL/EXPERTISE/worker 契约/Workspace 行，跨任务字节不变）；
///   每个任务经 [`task_system_prompt`] 在其上追加任务职能后缀
///   （集群专业职能框架）后构造 per-task `AgentInstance`。
#[allow(clippy::too_many_arguments)]
pub async fn cluster_agent_loop(
    agent_loop: Arc<AgentLoop>,
    config: AgentConfig,
    work_queue: Arc<ClusterWorkQueue>,
    task_list: Arc<ClusterTaskList>,
    rpc_client: Option<Arc<RpcClient>>,
    cluster_observer: Option<Arc<ClusterRequestLoggerObserver>>,
    // 收口：回调失败 → persister.set_result 落盘真实结果
    // （A 端恢复轮询可查）；回调成功 → persister.delete 清理占位。生产装配
    // 恒为 Some（gateway 传入与 peer_chat_handler 同一份 adapter）。
    result_persister: Option<Arc<dyn TaskResultPersister>>,
    // Swarm：看板讨论唤醒通道。None = 本节点不参与讨论（master
    // 本尊走主持人裁决 / board 裁剪 / cluster 未启用）。通道关闭（stop/start
    // 周期）时置 None 禁用本臂，防 recv() 返回 None 的自旋。
    mut discussion_rx: Option<tokio::sync::mpsc::UnboundedReceiver<DiscussionEvent>>,
    // 本节点 id（回复 board.comment.post 的 sender；来自 cluster.node_id()）。
    self_node_id: String,
    // 回帖投递失败 → 本地注记回调（B.3 失败可见；None = 无通道）。
    reply_failure_note: Option<ReplyFailureNote>,
    mut shutdown_rx: tokio::sync::broadcast::Receiver<()>,
) {
    tracing::info!("[ClusterAgent] Event loop started");

    loop {
        let task_id = tokio::select! {
            task = work_queue.next() => {
                match task {
                    Some(id) => id,
                    None => {
                        tracing::warn!("[ClusterAgent] Work queue closed, exiting event loop");
                        break;
                    }
                }
            }
            _ = shutdown_rx.recv() => {
                tracing::info!("[ClusterAgent] Shutdown signal received, exiting event loop");
                break;
            }
            event = async {
                match discussion_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    // 无通道：永久挂起（select 分支即被有效禁用）。
                    None => std::future::pending().await,
                }
            } => {
                match event {
                    Some(ev) => {
                        handle_discussion(
                            &agent_loop,
                            &config,
                            rpc_client.as_deref(),
                            cluster_observer.as_deref(),
                            &self_node_id,
                            reply_failure_note.as_ref(),
                            &ev,
                        )
                        .await;
                    }
                    None => {
                        // 通道关闭（cluster stop/start 换了新管道）——禁用本臂。
                        discussion_rx = None;
                    }
                }
                continue;
            }
        };
        // 出队执行原子化：旧序列 get_task → 内存检查
        // Cancelled → update_status(Running) 三步分离，task_cancel 落在检查
        // 与转移之间时终态被覆盖成 Running（A 端已收 QueuedCancelled 承诺，
        // 任务却照常执行到底）。begin_execution 在单个 get_mut 临界区内完成
        // 取消判定 + Running 转移 + 快照返回（inject_callback LOW-4 同款纪律）。
        let task = match task_list.begin_execution(&task_id) {
            DequeueOutcome::Missing => {
                tracing::warn!(
                    task_id = %task_id,
                    "[ClusterAgent] Task not found in task list, skipping"
                );
                continue;
            }
            // 排队期间被 task_cancel 下行取消的任务直接报错回收，不再执行
            // （cancel_task 只能标终态，回收靠出队；终态不被本侧覆盖）。
            DequeueOutcome::Cancelled(task) => {
                tracing::info!(
                    task_id = %task_id,
                    "[ClusterAgent] Dequeued task was cancelled, dropping"
                );
                handle_task_error(
                    &task_list,
                    rpc_client.as_deref(),
                    result_persister.as_deref(),
                    &task,
                    &self_node_id,
                    "cancelled",
                )
                .await;
                continue;
            }
            DequeueOutcome::Started(task) => task,
        };

        tracing::info!(
            task_id = %task_id,
            status = %task.status,
            "[ClusterAgent] Processing task"
        );

        // （goal）：出队开跑上报——master 把 dispatch 标 running
        // （queued vs executing 分界；重平衡只挪 queued 单）。fire-and-forget：
        // 失败只 debug（master 保守方向=不挪已标记的单，安全侧）。
        notify_task_started(rpc_client.as_deref(), &task, &self_node_id).await;

        if task.conversation.is_some() && task.callback_result.is_some() {
            // Resume a task that was waiting for a remote callback.
            match resume_task(
                &agent_loop,
                &config,
                &task_list,
                rpc_client.as_deref(),
                cluster_observer.as_deref(),
                result_persister.as_deref(),
                &task,
                &self_node_id,
            )
            .await
            {
                Ok(()) => {}
                Err(e) => {
                    tracing::error!(
                        task_id = %task_id,
                        error = %e,
                        "[ClusterAgent] Resume task failed"
                    );
                    handle_task_error(
                        &task_list,
                        rpc_client.as_deref(),
                        result_persister.as_deref(),
                        &task,
                        &self_node_id,
                        &e.to_string(),
                    )
                    .await;
                }
            }
        } else {
            // New task — execute from scratch.
            match execute_new_task(
                &agent_loop,
                &config,
                &task_list,
                rpc_client.as_deref(),
                cluster_observer.as_deref(),
                result_persister.as_deref(),
                &task,
                &self_node_id,
            )
            .await
            {
                Ok(()) => {}
                Err(e) => {
                    tracing::error!(
                        task_id = %task_id,
                        error = %e,
                        "[ClusterAgent] Execute task failed"
                    );
                    handle_task_error(
                        &task_list,
                        rpc_client.as_deref(),
                        result_persister.as_deref(),
                        &task,
                        &self_node_id,
                        &e.to_string(),
                    )
                    .await;
                }
            }
        }
    }
}

/// Execute a new task using run_with_trace().
/// （goal）：出队开跑上报（nb_bus ns="task" op="started"，目标=
/// 任务来源 master）。master 据此把 dispatch 标 running——重平衡只挪
/// queued 单。fire-and-forget：RPC 失败只 debug（重平衡保守方向=不挪）。
///
/// claim 竞速重试（实证）：master 的派发行在 submit ACK 之后才落库
/// （board.rs try_claim_dispatch 在 submit_peer_chat 之后），空闲 worker
/// 取即跑，started 上报可跑赢插行 → master 回 UNAVAILABLE。此时任务正在
/// 执行，退避 500ms 重报（上限 2 次重试；正常首试即中，最坏 +1s）；其余
/// 失败（transport / VALIDATION）维持 fire-and-forget 语义不重试。
async fn notify_task_started(
    rpc_client: Option<&RpcClient>,
    task: &nemesis_cluster::cluster_task::ClusterTask,
    self_node_id: &str,
) {
    let Some(rpc) = rpc_client else {
        return;
    };
    for attempt in 0..=2u32 {
        let payload = serde_json::json!({
            "v": nemesis_cluster::envelope::ENVELOPE_VERSION,
            "ns": "task",
            "op": "started",
            "corr_id": uuid::Uuid::new_v4().to_string(),
            "body": { "task_id": task.task_id },
        });
        let request = RPCRequest {
            id: uuid::Uuid::new_v4().to_string(),
            action: ActionType::Custom(nemesis_cluster::envelope::NB_BUS_ACTION.to_string()),
            payload,
            source: self_node_id.to_string(),
            target: Some(task.source.node_id.clone()),
        };
        match rpc.call(&task.source.node_id, request).await {
            Ok(resp) if started_reply_retryable(&resp) => {
                tracing::debug!(task_id = %task.task_id, attempt,
                    "[ClusterAgent] task.started 撞上 claim 竞速（UNAVAILABLE），退避重报");
            }
            Ok(_) => return,
            Err(e) => {
                tracing::debug!(task_id = %task.task_id, error = %e,
                    "[ClusterAgent] task.started notify skipped");
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    tracing::debug!(task_id = %task.task_id,
        "[ClusterAgent] task.started 重试耗尽（claim 竞速未解，放弃上报）");
}

/// master 对 started 上报的 UNAVAILABLE 回复（派发行未落库，可重试）。
fn started_reply_retryable(resp: &nemesis_cluster::rpc_types::RPCResponse) -> bool {
    resp.result.as_ref().map(|v| {
        v.get("ok").and_then(|b| b.as_bool()) == Some(false)
            && v.pointer("/error/code").and_then(|c| c.as_str())
                == Some(nemesis_cluster::envelope::error_code::UNAVAILABLE)
    }) == Some(true)
}

/// （集群无人值守硬化）：会话 token 预算拒接判定（重派入口）。
/// `agents.defaults.session_token_budget`（0 = 关，默认）读法经 loop 侧
/// `current_session_token_budget`（config.json 统一定义 fresh-read）；
/// 用量取 `aggregate_session_usage` absolute（口径 = 完整输入（prompt +
/// cache_creation + cache_read）+ output，与 loop 侧累计器同账本同公式）。
/// `None` = 关/无账/未超限（放行）。
fn session_budget_rejection(agent_loop: &AgentLoop, session_key: &str) -> Option<String> {
    let budget = agent_loop.current_session_token_budget();
    if budget == 0 {
        return None;
    }
    let ds = agent_loop.data_store()?;
    let agg = ds.aggregate_session_usage(session_key).ok()?;
    let used = u64::try_from(agg.input_tokens.max(0))
        .unwrap_or(u64::MAX)
        .saturating_add(u64::try_from(agg.output_tokens.max(0)).unwrap_or(u64::MAX));
    if used < budget {
        return None;
    }
    Some(nemesis_agent::token_budget::entry_reject_notice(
        used, budget,
    ))
}

async fn execute_new_task(
    agent_loop: &AgentLoop,
    config: &AgentConfig,
    task_list: &ClusterTaskList,
    rpc_client: Option<&RpcClient>,
    cluster_observer: Option<&ClusterRequestLoggerObserver>,
    result_persister: Option<&dyn TaskResultPersister>,
    task: &nemesis_cluster::cluster_task::ClusterTask,
    self_node_id: &str,
) -> Result<(), String> {
    let content_preview = truncate_str(&task.content, 200);
    nemesis_cluster::logger::log_task("exec_start", &task.task_id, &content_preview);
    let context = build_context(agent_loop, task);
    // 交付捕获前置：档案任务在 exec 副本内定格 git 基线（
    // 根修——副本是裸文件树，无基线则成功交付的捕获恒缺席）。基线 SHA
    // 接住透传给交付捕获——重入靠持久化锚点取回真基线，HEAD 会被 worker
    // 合法提交移动（BUG C 后半，实证）。失败 warn 后任务照常（交付
    // 证据缺席可观测，不阻断主链路）。
    let mut exec_baseline_sha: Option<String> = None;
    if let Some(dir) = context.tool_path_base.as_ref() {
        match crate::delivery::delivery_gate::ensure_exec_repo(dir) {
            Ok(sha) => exec_baseline_sha = Some(sha),
            Err(e) => tracing::warn!(
                task_id = %task.task_id,
                error = %e,
                "[ClusterAgent] exec 基线仓库就绪失败（交付证据将缺席，回调主链路不受影响）"
            ),
        }
    }
    let trace_id = format!("cluster-{}", &task.task_id);
    // Per-task AgentInstance：稳定前缀（装配期 system_prompt）+ 任务职能
    // 后缀。职能文本从不跨 RPC——slug 随任务走，契约本节点本地渲染。
    let instance = AgentInstance::new(task_system_prompt(config, agent_loop, task));

    // （集群无人值守硬化）：会话 token 预算入口拒接（根因的正解
    // 位——不进 loop 就不烧）。重派收敛到同一会话且带全量旧历史重入，预算
    // 耗尽后放进来每轮 prefill 都是纯消耗；此处早退 error 回调（classify
    // 识别 token_budget）→ master board_review 转人工不自动重派。
    if let Some(notice) = session_budget_rejection(agent_loop, &task.source.session_key) {
        tracing::info!(
            task_id = %task.task_id,
            session_key = %task.source.session_key,
            "[ClusterAgent] session token budget exhausted; task rejected at entry"
        );
        nemesis_cluster::logger::log_task("exec_budget_blocked", &task.task_id, &notice);
        send_task_callback(
            rpc_client,
            result_persister,
            task,
            self_node_id,
            "error",
            "",
            &notice,
            false,
            None,
            None,
            None,
            None,
        )
        .await;
        nemesis_utils::blocking::run_off_worker(|| task_list.complete_task(&task.task_id)); // BUG-20261207-001：守卫 offload，韧性删除睡眠退避不堵 worker
        return Ok(());
    }

    // 无人值守执行窗守卫（BUG 2026-12-03）：A 端无人值守判定随 wire
    // 下行（board_unattended 顶层键；旧 A 端缺席 = None = 旧行为逐张
    // 审批卡）。任务会话挂会话级全部放行，本函数任意退出臂（success/
    // error/async/cancel 回调）经 Drop 摘除。用户已手工接管 = 不接管；
    // 状态槽缺席（无 security 面）= 无守卫诚实降级。
    #[cfg(feature = "security")]
    let _unattended_guard = (task.board_unattended == Some(true))
        .then(|| {
            crate::approval::unattended_approval::UnattendedApprovalGuard::arm(
                &task.source.session_key,
            )
        })
        .flatten();
    #[cfg(not(feature = "security"))]
    let _unattended_guard = ();

    // b：mandate 执行面守卫装配（B 端前置闸验签产物随任务投影；任务无
    // mandate = 不装配 = 旧行为）。set/take 对称——run 结束摘除，违规记录
    // 随回调 response 追加块交回 master。
    if let Some(mandate) = task.mandate.as_ref() {
        agent_loop.set_mandate_guard(mandate.clone(), &task.source.session_key);
    }

    // Restore history from SessionStore (same pattern as main AgentLoop).
    // Without this, every peer_chat starts with empty context, so "give me the
    // code from last time" can't be answered — Alex would have no memory of
    // the previous task and would rewrite from scratch.
    let restored = restore_session_history(agent_loop, &instance, &task.source.session_key);
    if restored > 0 {
        tracing::info!(
            task_id = %task.task_id,
            session_key = %task.source.session_key,
            restored_msgs = restored,
            "[ClusterAgent] Restored history from SessionStore"
        );
    }

    let token = tokio_util::sync::CancellationToken::new();
    // per-task cancel：执行窗口内注册令牌，cancel_task 下行命中 Running
    // 时 token.cancel() 打断 LLM 循环；run 结束必须注销（防 DashMap 泄漏）。
    task_list.register_cancel_token(&task.task_id, token.clone());
    if let Some(obs) = cluster_observer {
        // 任务臂紧括号（2026-11-28 cluster-uat 根修）：上下文只在
        // emit_conversation_start 内被同步消费一次构造 per-task 目录
        // （档案功能数据源，outbox 按 `logs/cluster_logs/{device}/…_{task}`
        // 入队），start 后立即 clear——任何退出臂（cancel/async/error）
        // 都在 start 之后，紧括号天然无泄漏；讨论轮不设上下文 = 走会话臂。
        // 合成事件携带真实 worker 会话键（会话臂路由语义仍由它驱动）。
        obs.set_task_context(task.task_id.clone(), task.source.node_id.clone());
        obs.emit_conversation_start(
            &trace_id,
            &task.source.session_key,
            "cluster",
            &task.task_id,
            &task.source.node_id,
            &task.content,
        );
        obs.clear_task_context();
    }
    // 二期：执行前快照 session 用量（成功回调时取差值 = 本任务消耗）。
    let usage_before = snapshot_session_usage(agent_loop, &task.source.session_key);
    // 执行前快照基线 tree（git 形态才有；成功收口时按此 diff
    // ——先执行后快照会把任务自己的改动算进基线，diff 恒空证据失真）。
    let delivery_base = delivery_base_tree(agent_loop);
    // typed checks 块：任务窗口检查捕获开槽（`checks_capture` 模块文档是
    // 语义真相源）。证据窗口与交付 diff 窗口一致 = 本轮 run；async 首跳的
    // 记录随窗口丢弃，与 delivery_base 续行重照基线同语义（最终交付证据
    // = 最后一轮）。
    agent_loop.begin_checks_capture(&task.source.session_key);
    let events = agent_loop
        .run_with_trace(
            &instance,
            &task.content,
            &context,
            &trace_id,
            false,
            &token,
            None,
            &[],
        )
        .await;
    // BUG-20261207-031 work 桶收口：新任务腿与 resume 腿（BUG-20261106-039）
    // 同理——run_llm_loop 只 begin 不 finish，此处不取走桶会残留到进程结束；
    // cluster_rpc:* 会话经 persist_session_history 进 dashboard，任务完结后
    // 恒显幽灵「进行中」时间线。收口点先于 cancel/async/error/success 各臂
    // ——begin 只在 run_llm_loop 内，run 返回后全臂共用这一个收口。
    let _ = agent_loop.work_recorder().finish(&context.session_key);
    // typed checks：窗口关闭必摘槽（cancel/async/error/success 各臂共用
    // 这一份记录；只有 success 臂的交付捕获真正消费，其余臂诚实丢弃）。
    let checks = agent_loop.take_checks_capture(&task.source.session_key);
    // b：mandate 守卫摘槽（同窗对称；违规记录在最终回调臂追加进
    // response。cancel 臂不带——控制面回执不是工作交付；async 臂不带——
    // 任务未终局，续行腿重新装配守卫时重新计数）。
    let mandate_guard = agent_loop.take_mandate_guard();
    task_list.unregister_cancel_token(&task.task_id);
    if let Some(obs) = cluster_observer {
        let final_msg = extract_final_message(&events);
        let rounds = count_llm_rounds(&events);
        obs.emit_conversation_end(
            &trace_id,
            &task.source.session_key,
            "cluster",
            &task.task_id,
            rounds,
            &final_msg,
            false,
        );
    }

    // 取消检查：cancel_task 在执行窗口命中 → 中断后不走正常完成/
    // async 路径，发 error 回调（"cancelled"）回收任务。A 侧 dispatch 已终态，
    // 其写回会按 state != dispatched 幂等跳过。
    if token.is_cancelled() {
        tracing::info!(
            task_id = %task.task_id,
            "[ClusterAgent] Task was cancelled during execution"
        );
        nemesis_cluster::logger::log_task("exec_cancelled", &task.task_id, "");
        send_task_callback(
            rpc_client,
            result_persister,
            task,
            self_node_id,
            "error",
            "",
            "cancelled",
            false,
            None,
            None,
            None,
            None,
        )
        .await;
        nemesis_utils::blocking::run_off_worker(|| task_list.complete_task(&task.task_id)); // BUG-20261207-001：守卫 offload，韧性删除睡眠退避不堵 worker
        return Ok(());
    }

    let conversation = instance.get_history();
    if is_async_done(&conversation) {
        let conversation_json = serde_json::to_value(&conversation)
            .map_err(|e| format!("Failed to serialize conversation: {}", e))?;
        let (child_task_id, tool_call_id) =
            extract_async_info(&conversation).ok_or("Failed to extract async info")?;

        tracing::info!(
            task_id = %task.task_id,
            child_task_id = %child_task_id,
            "[ClusterAgent] Task went async, saving state"
        );

        nemesis_cluster::logger::log_task(
            "exec_async",
            &task.task_id,
            &format!("child={}", child_task_id),
        );

        // NB-CODE-008：磁盘恢复面静默失效必须可观测——内存态已就绪、任务继续
        // 异步挂起，但崩溃后该任务无法恢复。
        // 二期多跳账（根修）：async 挂起前已消耗的首跳用量随
        // usage_before 局部变量一起丢失——暂存进任务记录，resume 完成时
        // 合并上报（否则多跳任务的 A 端记账只含末跳差值）。
        let first_leg = extract_task_usage(agent_loop, &task.source.session_key, &usage_before);
        task_list.set_async_usage_stash(&task.task_id, first_leg);
        if let Err(e) = task_list.save_async_state(
            &task.task_id,
            child_task_id,
            tool_call_id,
            conversation_json,
        ) {
            tracing::error!(
                task_id = %task.task_id,
                error = %e,
                "[ClusterAgent] save_async_state disk persist failed — task continues in memory but will be lost on restart"
            );
        }
        return Ok(());
    }

    let mut result = extract_final_message(&events);
    // 同族：turn_guard 退化三判 GiveUp 的兜底告知不是工作
    // 交付——置空后走下方 (None, true) 空交付改判臂（error「worker 返回空
    // 结果…」），否则放弃告知会被当 success 交付给 A 端（同 P2A 升级硬停
    // 的改判理由）。文案对齐见 DEGENERATE_GIVEUP_NOTICE。合成形态
    // （通知+澄清行+分隔符+持有正文）同样置空——告知识别走段感知 helper。
    if is_degenerate_giveup(&result) {
        result.clear();
    }
    // Persist the full instance history + cache to SessionStore before sending
    // the callback. Async-path tasks skip this; they'll be persisted by
    // resume_task when the callback comes back and the task actually completes.
    persist_session_history(agent_loop, &instance, &task.source.session_key);
    // 任务粒度规则回收：任务终态摘除本任务会话的 🧷 任务内规则
    // （best-effort：失败只 WARN 不阻塞任务收尾；会话删除级联兜底）。
    purge_task_scoped_rules(agent_loop, &task.source.session_key);
    let usage = extract_task_usage(agent_loop, &task.source.session_key, &usage_before);
    // （真机日志分析）：失败终止的 turn（校验预算耗尽 / LLM 重试
    // 耗尽 / 升级硬停，末事件为 Error）必须发 error 回调，不得包装成 success
    // ——此前 7/7 真机样本都是空交付 success，A 端重派链拿不到失败信号。
    // 成功终止但最终文本为空同样按 error 上报（无内容可交付）。
    // P2A：turn_guard 升级硬停以 Done 终止（语义——文案带
    // 「已完成的工作已保存」），但交付内容只是停止告知，不是工作交付——按
    // error 上报（classify 为 escalation），A 端据此转人工而非把停止告知当
    // 交付评审后盲重派（同节点重放同一任务大概率复现同一循环）。
    let error_text = terminal_error(&events);
    let escalation_stop = error_text.is_none() && result.contains(ESCALATION_MARKER);
    // 六词失败纪律桥（BUG-20261207-030）：worker 按契约自报失败（最终回复
    // 首行 `失败类别：`）= 失败上报不是工作交付——按 error 上报，让
    // classify_terminal_failure 的词→类桥（解析优先级最高）真正可达。此前
    // 桥只在 status=="error" 时执行，而契约自报恒以 Done 终结 → success
    // 回调 → 桥死路径，A 端把失败上报当成功交付评审、重派策略拿不到类别
    // 信号。段感知（2026-12-24 续跑吞结论修复配套）：自报是最后一轮响应，
    // 可能落在合成文本的尾段（前文有续跑搁置段）——tail_from_last_segment_
    // starting_with 取最后一个自报段到串尾（无命中 None），trim_start 保证
    // classify 的 strip_prefix 命中。
    let worker_failure_tail = if error_text.is_none() {
        nemesis_agent::held_text::tail_from_last_segment_starting_with(
            &result,
            FAILURE_REPORT_PREFIX,
        )
    } else {
        None
    };
    let mut status = if escalation_stop {
        (result.clone(), "error")
    } else if let Some(tail) = worker_failure_tail {
        (tail.trim_start().to_string(), "error")
    } else {
        match (&error_text, result.trim().is_empty()) {
            (Some(err), _) => (err.clone(), "error"),
            (None, true) => (
                "worker 返回空结果：turn 正常结束但没有产出任何最终回复文本".to_string(),
                "error",
            ),
            (None, false) => (String::new(), "success"),
        }
    };
    // b：违规记录块追加（success/error 都带——master 评审/审计可见；
    // classify 按 Error 事件文本**前缀**识别 fail_class，尾部追加不影响）。
    if let Some(g) = mandate_guard.as_ref()
        && let Some(report) = g.violation_report()
    {
        if status.1 == "error" {
            status.0.push_str(&report);
        } else {
            result.push_str(&report);
        }
    }
    if status.1 == "error" {
        nemesis_cluster::logger::log_task("exec_failed", &task.task_id, &status.0);
    }
    // 成功交付才捕获分支（error/取消没有交付物可捕获）。
    // 失败 = None（是增强证据面，绝不阻断回调主链路）。
    let delivery = if status.1 == "success" {
        // 交付捕获路由（根修）：档案任务（tool_path_base =
        // exec 副本）从副本就地 diff——主 workspace 影子库 JSON 形态捕获恒
        // 缺席，改动与捕获对象错位；非 exec 任务走原主路径不变。
        match (context.tool_path_base.as_ref(), agent_loop.workspace_root()) {
            (Some(exec_dir), Some(ws)) => {
                // BUG-20261207-001：守卫 offload——捕获段含 heal/git 同步阻塞。
                nemesis_utils::blocking::run_off_worker(|| {
                    crate::delivery::delivery_gate::capture_task_delivery_exec(
                        exec_dir,
                        &ws,
                        &task.task_id,
                        self_node_id,
                        checks,
                        exec_baseline_sha.as_deref(),
                    )
                })
            }
            _ => {
                // 版本绑定：checks 窗口关闭时刻的实时影子 tree（与 capture 时刻
                // 的 tree 独立派生，评审门交叉对账「检查就在交付那棵树上跑的」）。
                let checks_head_tree = delivery_base_tree(agent_loop);
                capture_task_delivery(
                    agent_loop,
                    &task.task_id,
                    delivery_base.as_deref(),
                    self_node_id,
                    checks,
                    checks_head_tree.as_deref(),
                )
            }
        }
    } else {
        None
    };
    send_task_callback(
        rpc_client,
        result_persister,
        task,
        self_node_id,
        status.1,
        &result,
        &status.0,
        history_saw_security_denial(&conversation),
        usage,
        delivery,
        context.tool_path_base.as_deref(),
        agent_loop.workspace_root().as_deref(),
    )
    .await;
    nemesis_utils::blocking::run_off_worker(|| task_list.complete_task(&task.task_id)); // BUG-20261207-001：守卫 offload，韧性删除睡眠退避不堵 worker
    nemesis_cluster::logger::log_task(
        "exec_done",
        &task.task_id,
        &format!("events={}", events.len()),
    );
    Ok(())
}

/// Resume a task after receiving a callback from a remote node.
async fn resume_task(
    agent_loop: &AgentLoop,
    config: &AgentConfig,
    task_list: &ClusterTaskList,
    rpc_client: Option<&RpcClient>,
    cluster_observer: Option<&ClusterRequestLoggerObserver>,
    result_persister: Option<&dyn TaskResultPersister>,
    task: &nemesis_cluster::cluster_task::ClusterTask,
    self_node_id: &str,
) -> Result<(), String> {
    nemesis_cluster::logger::log_task("exec_resume", &task.task_id, "");
    // Per-task AgentInstance：与 execute_new_task 同源渲染（稳定前缀 + 任务
    // 职能后缀）——续行恢复不丢职能身份（ClusterTask 带着职能字段走）。
    let instance = AgentInstance::new(task_system_prompt(config, agent_loop, task));

    // Restore conversation history.
    let conversation_json = task
        .conversation
        .as_ref()
        .ok_or("No conversation snapshot")?;
    let conversation: Vec<nemesis_agent::types::ConversationTurn> =
        serde_json::from_value(conversation_json.clone())
            .map_err(|e| format!("Failed to deserialize conversation: {}", e))?;
    instance.set_history(conversation);

    // Inject the callback result as a tool result.
    // Use replace (not add): the snapshot already contains an async placeholder
    // tool message with the same tool_call_id. Appending would create duplicate
    // tool_call_ids and LLM APIs reject that with HTTP 400.
    let tool_call_id = task
        .waiting_tool_call_id
        .as_deref()
        .ok_or("No waiting_tool_call_id")?;
    let callback_result = task
        .callback_result
        .as_deref()
        .ok_or("No callback_result")?;
    instance.replace_tool_result(tool_call_id, callback_result);

    // 无人值守执行窗守卫（续行腿）：旗标随 ClusterTask serde 走（async 挂
    // 起快照往返保真），每腿独立挂/摘——同 execute_new_task 语义。
    #[cfg(feature = "security")]
    let _unattended_guard = (task.board_unattended == Some(true))
        .then(|| {
            crate::approval::unattended_approval::UnattendedApprovalGuard::arm(
                &task.source.session_key,
            )
        })
        .flatten();
    #[cfg(not(feature = "security"))]
    let _unattended_guard = ();

    // b：mandate 守卫续行腿重新装配（授权面不变；token 基线/调用计数
    // 按本腿重新快照——多跳任务的每腿预算口径是「本腿 delta」，终局时限
    // expires_at 仍全局约束）。
    if let Some(mandate) = task.mandate.as_ref() {
        agent_loop.set_mandate_guard(mandate.clone(), &task.source.session_key);
    }

    let context = build_context(agent_loop, task);
    // 交付捕获前置：档案任务 exec 副本基线就绪（续行/重派重入 = 优先读
    // 持久化锚点取回定格基线，幂等；HEAD 已可能被 worker 合法提交移动——
    // C 后半）。基线 SHA 接住透传给交付捕获。失败 warn 后
    // 任务照常（交付证据缺席可观测，不阻断主链路）。
    let mut exec_baseline_sha: Option<String> = None;
    if let Some(dir) = context.tool_path_base.as_ref() {
        match crate::delivery::delivery_gate::ensure_exec_repo(dir) {
            Ok(sha) => exec_baseline_sha = Some(sha),
            Err(e) => tracing::warn!(
                task_id = %task.task_id,
                error = %e,
                "[ClusterAgent] exec 基线仓库就绪失败（交付证据将缺席，回调主链路不受影响）"
            ),
        }
    }
    let trace_id = format!("cluster-resume-{}", &task.task_id);

    // per-task cancel：resume 路径同样注册令牌（token 透传给
    // resume_execution_with_token，cancel_task 可中断续行中的 LLM 循环）。
    let token = tokio_util::sync::CancellationToken::new();
    task_list.register_cancel_token(&task.task_id, token.clone());
    if let Some(obs) = cluster_observer {
        // 任务臂紧括号（同 execute_new_task，2026-11-28 cluster-uat 根修）：
        // 续行腿报文落同一任务目录（`…_{task_id}` 命名按多轮容忍匹配）。
        obs.set_task_context(task.task_id.clone(), task.source.node_id.clone());
        obs.emit_conversation_start(
            &trace_id,
            &task.source.session_key,
            "cluster",
            &task.task_id,
            &task.source.node_id,
            "(resume)",
        );
        obs.clear_task_context();
    }
    // 二期：续行前快照（差值 = 本续行轮消耗）。旧注释「原任务用量已在
    // execute_new_task 成功回调时报过」是假的——async 挂起路径没有成功回调，
    // 首跳用量自起由 async_usage_stash 随任务记录暂存，最终
    // 回调时合并上报（此前多跳任务的首跳消耗从未回传 A 端）。
    let carried_usage = task.async_usage_stash.clone();
    let usage_before = snapshot_session_usage(agent_loop, &task.source.session_key);
    // 续行同样先记基线（本续行轮的改动才是本轮交付）。
    let delivery_base = delivery_base_tree(agent_loop);
    // typed checks 块：续行窗口同 execute_new_task（开槽→run→摘槽，
    // 证据窗口与本轮交付 diff 窗口一致）。
    agent_loop.begin_checks_capture(&task.source.session_key);
    let events = agent_loop
        // turn_budget=None：B 端沿用全局预算，行为不变（续行回主路 2026-11-12）。
        .resume_execution_with_token(&instance, &context, &trace_id, &token, None)
        .await;
    // BUG-20261106-039 work 桶收口：finish 职责已从 resume_execution_with_token
    // 移交调用方（续行回主路 2026-11-12）——B 端续行回合不在 run_agent_loop_internal
    // 落盘链上，桶在此收口，不留跨 turn 残余。
    let _ = agent_loop.work_recorder().finish(&context.session_key);
    // typed checks：窗口关闭必摘槽（cancel/async/error/success 各臂共用）。
    let checks = agent_loop.take_checks_capture(&task.source.session_key);
    // b：mandate 守卫摘槽（同窗对称；违规记录在最终回调臂追加）。
    let mandate_guard = agent_loop.take_mandate_guard();
    task_list.unregister_cancel_token(&task.task_id);
    if let Some(obs) = cluster_observer {
        let final_msg = extract_final_message(&events);
        let rounds = count_llm_rounds(&events);
        obs.emit_conversation_end(
            &trace_id,
            &task.source.session_key,
            "cluster",
            &task.task_id,
            rounds,
            &final_msg,
            false,
        );
    }

    // 取消检查：续行被中断 → error 回调回收，不走 async/完成路径。
    if token.is_cancelled() {
        tracing::info!(
            task_id = %task.task_id,
            "[ClusterAgent] Resumed task was cancelled during execution"
        );
        nemesis_cluster::logger::log_task("exec_cancelled", &task.task_id, "");
        send_task_callback(
            rpc_client,
            result_persister,
            task,
            self_node_id,
            "error",
            "",
            "cancelled",
            false,
            None,
            None,
            None,
            None,
        )
        .await;
        nemesis_utils::blocking::run_off_worker(|| task_list.complete_task(&task.task_id)); // BUG-20261207-001：守卫 offload，韧性删除睡眠退避不堵 worker
        return Ok(());
    }

    let conversation = instance.get_history();
    if is_async_done(&conversation) {
        let conversation_json = serde_json::to_value(&conversation)
            .map_err(|e| format!("Failed to serialize conversation: {}", e))?;
        let (child_task_id, new_tool_call_id) =
            extract_async_info(&conversation).ok_or("Failed to extract async info")?;

        tracing::info!(
            task_id = %task.task_id,
            child_task_id = %child_task_id,
            "[ClusterAgent] Resumed task went async again"
        );

        nemesis_cluster::logger::log_task(
            "exec_async",
            &task.task_id,
            &format!("child={}", child_task_id),
        );

        // 二次 async：暂存更新为已承接首跳 + 本续行轮的累计（逐跳累加，
        // 最终回调一次合并上报）。本轮差值取不到（未装配 data_store）时
        // 保留已有暂存，不吞账。
        let merged = match extract_task_usage(agent_loop, &task.source.session_key, &usage_before) {
            Some(leg) => Some(task_usage_merge(carried_usage.as_ref(), &leg)),
            None => carried_usage.clone(),
        };
        task_list.set_async_usage_stash(&task.task_id, merged);
        if let Err(e) = task_list.save_async_state(
            &task.task_id,
            child_task_id,
            new_tool_call_id,
            conversation_json,
        ) {
            tracing::error!(
                task_id = %task.task_id,
                error = %e,
                "[ClusterAgent] save_async_state disk persist failed (resumed task) — task continues in memory but will be lost on restart"
            );
        }
        return Ok(());
    }

    let mut result = extract_final_message(&events);
    // 同族：续行轮同样把 turn_guard GiveUp 兜底告知按空交付
    // 处理（与 execute_new_task 同一段注释，此处走「续行正常结束」文案臂）。
    if is_degenerate_giveup(&result) {
        result.clear();
    }
    // Persist the full instance history + cache. The original user request and
    // the resumed turn's tool result / final response are all in the instance
    // history already, so no separate content args are needed.
    persist_session_history(agent_loop, &instance, &task.source.session_key);
    // 任务粒度规则回收（同 execute_new_task 终态臂）。
    purge_task_scoped_rules(agent_loop, &task.source.session_key);
    // 二期多跳账：本续行轮差值 + async 暂存的此前各跳累计 = 全程用量。
    let usage = extract_task_usage(agent_loop, &task.source.session_key, &usage_before)
        .map(|leg| task_usage_merge(carried_usage.as_ref(), &leg));
    // 续行轮同样按终态判定（与 execute_new_task 同一映射，见其注释）。
    // P2A：升级硬停（Done 终止 + 稳定前缀交付文本）同样改判 error——
    // 停止告知不是工作交付（详见 execute_new_task 同段注释）。
    let error_text = terminal_error(&events);
    let escalation_stop = error_text.is_none() && result.contains(ESCALATION_MARKER);
    // 六词失败纪律桥（BUG-20261207-030）：同 execute_new_task——续行腿的
    // 契约自报同样改判 error，词→类桥对多跳任务的最终腿同样可达；段感知
    // 取尾段自报（同 execute_new_task 注释）。
    let worker_failure_tail = if error_text.is_none() {
        nemesis_agent::held_text::tail_from_last_segment_starting_with(
            &result,
            FAILURE_REPORT_PREFIX,
        )
    } else {
        None
    };
    let mut status = if escalation_stop {
        (result.clone(), "error")
    } else if let Some(tail) = worker_failure_tail {
        (tail.trim_start().to_string(), "error")
    } else {
        match (&error_text, result.trim().is_empty()) {
            (Some(err), _) => (err.clone(), "error"),
            (None, true) => (
                "worker 返回空结果：续行正常结束但没有产出任何最终回复文本".to_string(),
                "error",
            ),
            (None, false) => (String::new(), "success"),
        }
    };
    // b：违规记录块追加（同 execute_new_task；续行腿的记录在此追加——
    // 首跳 async 臂的记录诚实丢弃，见 execute_new_task 摘槽注释）。
    if let Some(g) = mandate_guard.as_ref()
        && let Some(report) = g.violation_report()
    {
        if status.1 == "error" {
            status.0.push_str(&report);
        } else {
            result.push_str(&report);
        }
    }
    if status.1 == "error" {
        nemesis_cluster::logger::log_task("exec_failed", &task.task_id, &status.0);
    }
    // 同 execute_new_task——成功才捕获（diff 基线 = 本轮续行前
    // 快照）；失败 = None 不阻断回调主链路。
    let delivery = if status.1 == "success" {
        // 交付捕获路由（根修）：档案任务（tool_path_base =
        // exec 副本）从副本就地 diff——主 workspace 影子库 JSON 形态捕获恒
        // 缺席，改动与捕获对象错位；非 exec 任务走原主路径不变。
        match (context.tool_path_base.as_ref(), agent_loop.workspace_root()) {
            (Some(exec_dir), Some(ws)) => {
                // BUG-20261207-001：守卫 offload——捕获段含 heal/git 同步阻塞。
                nemesis_utils::blocking::run_off_worker(|| {
                    crate::delivery::delivery_gate::capture_task_delivery_exec(
                        exec_dir,
                        &ws,
                        &task.task_id,
                        self_node_id,
                        checks,
                        exec_baseline_sha.as_deref(),
                    )
                })
            }
            _ => {
                // 版本绑定：checks 窗口关闭时刻的实时影子 tree（与 capture 时刻
                // 的 tree 独立派生，评审门交叉对账「检查就在交付那棵树上跑的」）。
                let checks_head_tree = delivery_base_tree(agent_loop);
                capture_task_delivery(
                    agent_loop,
                    &task.task_id,
                    delivery_base.as_deref(),
                    self_node_id,
                    checks,
                    checks_head_tree.as_deref(),
                )
            }
        }
    } else {
        None
    };
    send_task_callback(
        rpc_client,
        result_persister,
        task,
        self_node_id,
        status.1,
        &result,
        &status.0,
        history_saw_security_denial(&conversation),
        usage,
        delivery,
        context.tool_path_base.as_deref(),
        agent_loop.workspace_root().as_deref(),
    )
    .await;
    nemesis_utils::blocking::run_off_worker(|| task_list.complete_task(&task.task_id)); // BUG-20261207-001：守卫 offload，韧性删除睡眠退避不堵 worker
    nemesis_cluster::logger::log_task(
        "exec_done",
        &task.task_id,
        &format!("events={}", events.len()),
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 职能渲染（集群专业职能框架：per-task system prompt = 稳定前缀 + 职能后缀）
// ---------------------------------------------------------------------------

/// 本节点宣告的职能清单（peers.toml `[node].professions`，身份编辑热改写；
/// 经 loop 持有的 cluster 引用读取）。cluster 引用缺席（测试/降级装配）=
/// 空清单——一切带职能任务按 fallback 注记诚实处理。
fn self_declared_professions(agent_loop: &AgentLoop) -> Vec<String> {
    agent_loop
        .get_cluster()
        .and_then(|c| c.downcast_ref::<nemesis_cluster::cluster::Cluster>())
        .map(nemesis_cluster::cluster::Cluster::professions)
        .unwrap_or_default()
}

/// （profession-capability-evolution）：讨论唤醒轮的工具围栏
/// 收窄。DiscussionEvent 无职能字段——讨论轮不是单一职能任务，按**本节点
/// 宣告职能的契约围栏交集**收窄（D 裁决）：讨论是节点以自己的专业身份参
/// 与，能力面 = 宣告职能围栏的公共部分。
///
/// - 无宣告职能 / 宣告职能契约都无围栏块 = 幺元跳过（None，不围）；
/// - 交集为空 = **不围**（fail-open，D 裁决——空交集是宣告组合的偶然形
///   态，不是契约作者的显式全禁意志，与任务装配的 Some(空) 语义刻意分
///   流）；讨论轮没有单一职能来源，也没有 Some(空) 哨兵形态；
/// - 总开关 `agents.profession_tool_fence` fresh-read 关 = 不围。
///
/// 返回 `Some(list)` 非空 = 讨论轮可用工具白名单（写 [`AgentConfig::tools`]，
/// `tool_fence_profession` 留 None——派发拒绝文案走无职能的通用措辞）。
fn discussion_tool_fence(agent_loop: &AgentLoop) -> Option<Vec<String>> {
    if !agent_loop.current_profession_tool_fence() {
        return None;
    }
    let declared = self_declared_professions(agent_loop);
    if declared.is_empty() {
        return None;
    }
    let ws = agent_loop.workspace_root();
    let mut acc: Option<Vec<String>> = None;
    for p in &declared {
        let slug = nemesis_prompts::professions::meta::normalize_slug(p);
        let (contract, _) = load_profession_assets(ws.as_deref(), &slug);
        let Some(fence) = contract
            .as_deref()
            .and_then(nemesis_prompts::professions::fence::parse_tool_fence)
        else {
            continue; // 幺元：该宣告职能无围栏块，不参与收窄
        };
        acc = Some(match acc {
            None => fence,
            Some(prev) => prev.into_iter().filter(|t| fence.contains(t)).collect(),
        });
    }
    let fence = acc.filter(|f| !f.is_empty())?;
    Some(fence)
}

/// 职能资产解析：内置目录优先（契约+专业方法论编译期内嵌），用户工作区
/// 扩展兜底（`<workspace>/cluster/professions/<family>/<spec>.md` 单文件，
/// 正文即契约+方法论）。内置命中时用户同名档案 WARN 忽略（内置赢）。
///
/// 安全闸：slug 先过 `validate_slug`（`^[a-z0-9_-]+([a-z0-9_-]+)?$`），
/// 非法（含 `..`/路径分隔符）一律落未知臂——绝不拼路径。
///
/// 优先级（翻转）：**用户同名档案赢过内置**——提示词
/// 可编辑、部署后可热改（改完下个任务生效，与用户自定义职能同链路）。
/// 路径约定：`cluster/professions/<family>/<spec>.md`；裸 family（无
/// spec 段）用 family 名作文件名（如 `product` → `product/product.md`）。
/// 遮蔽 WARN：提示遮蔽事实 + 基线注记对照（档案首部 `<!-- base: … -->`
/// vs 内置当前基线），删除用户文件即回内置；不做自动合并（诚实边界：
/// 版本漂移靠人）。
///
/// 返回 (契约, 方法论)；契约 None = 未知 slug（渲染端诚实注记）。
/// 用户档案遮蔽内置 slug 时方法论仍取内置（专业知识与角色契约正交，
/// 用户要换方法论直接写进档案正文）。
fn load_profession_assets(
    workspace: Option<&std::path::Path>,
    slug: &str,
) -> (Option<String>, Option<String>) {
    use nemesis_prompts::professions::meta::find_builtin;
    use nemesis_prompts::professions::meta::split_slug;
    use nemesis_prompts::professions::meta::validate_slug;
    if validate_slug(slug).is_err() {
        return (None, None);
    }
    // 统一的用户档案查找：内置 slug（遮蔽臂）与非内置 slug（自定义臂）
    // 走同一条读盘路径，一次读盘定优先级。
    if let Some(ws) = workspace
        && let Some((family, spec)) = split_slug(slug)
    {
        let file_name = format!("{}.md", spec.unwrap_or(family));
        let user_file = ws
            .join("cluster")
            .join("professions")
            .join(family)
            .join(file_name);
        let content = std::fs::read_to_string(&user_file).ok();
        if let Some(content) = content
            && !content.trim().is_empty()
        {
            if find_builtin(slug).is_some() {
                let user_base =
                    nemesis_prompts::professions::render::extract_base_annotation(&content)
                        .unwrap_or("未注记");
                tracing::warn!(
                    slug,
                    file = %user_file.display(),
                    user_base,
                    builtin_base = nemesis_prompts::professions::render::BUILTIN_BASE_ANNOTATION,
                    "[ClusterAgent] 用户职能档案遮蔽内置（删除该文件即回内置）；若基于旧内置副本定制，请对照内置最新版核对差异"
                );
            }
            return (
                Some(content),
                nemesis_prompts::professions::render::builtin_method(slug).map(str::to_string),
            );
        }
    }
    match find_builtin(slug) {
        Some(meta) => (
            Some(meta.contract.to_string()),
            nemesis_prompts::professions::render::builtin_method(slug).map(str::to_string),
        ),
        None => (None, None),
    }
}

/// per-task system prompt：稳定前缀（`config.system_prompt`，装配期字节
/// 不变）+ 任务职能后缀。无职能子单原样克隆 config（现状兼容，
/// 零成本路径）。
///
/// 渲染臂（诚实注记三臂，见 professions::render）：内置/用户契约 → 契约
/// 正文（未宣告节点加 fallback 注记）；未知 slug → 契约缺席 + 通用纪律，
/// 绝不空串。
///
/// （profession-capability-evolution）：职能工具围栏装配——
/// 契约文本内的 ` ```nemesis-tool-fence ` 块（能力边界跟职能文本放一
/// 处，用户自定义档案天然同款）解析为该任务的实例级工具白名单，写进
/// [`AgentConfig::tools`]（非空 = 供给/派发双闸的权威判据）。纪律：
/// **先 parse（原文）后 strip（渲染用）**——围栏块是装配元数据不是提示词，
/// yaml 永不进 LLM 上下文（开关关也剥）。开关 `agents.profession_tool_fence`
/// fresh-read（缺省 true）；`Some(空)` = 显式全禁，落成 `tools=["question"]`
/// 哨兵形态（豁免通道之外全禁的最小可表示集——AgentConfig 以「非空白名单」
/// 表达「围了」，空表是「没围」，两者不可混同）。无围栏块的职能（dev:*/
/// test-* fail-open）不写 tools = 不围，零行为变化。
///
/// ：职能工具供给裁剪 trim——`board.worker.tool_trim.enabled`
/// fresh-read（缺省 false = 零行为变化，D5 拍板做成开关）开闸且内置
/// CATALOG 对该 slug 声明了 `tool_trim` 清单时，从工具面**补集白名单**
/// 裁掉声明工具（base = fence 白名单，否则全注册表；question 豁免恒保
/// ——worker 向人求助的通道不裁）。与 fence 正交叠加：两者都写
/// `tool_fence_profession`（拒绝文案走既有 profession_fence_refusal_for）。
/// 用户自定义职能（非内置）无 trim 声明 = 零变化。讨论轮不裁（见
/// `discussion_tool_fence`——讨论不是单一职能任务）。
/// 稳定段拼接：按序过滤空白段、`\n\n---\n\n` 连接（内容原样拼入不 trim
/// ——稳定前缀字节不动保 prompt cache；正常形态两臂拼形与原 format! 逐
/// 字节一致，裁剪形态空段不参与、不留悬空分隔符）。
fn join_prompt_sections(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|p| !p.trim().is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

fn task_system_prompt(
    config: &AgentConfig,
    agent_loop: &AgentLoop,
    task: &nemesis_cluster::cluster_task::ClusterTask,
) -> AgentConfig {
    // 宿主环境事实段（标准有效性闸批 1）：B 端本地探测 + 本机 config
    // 现读（home = workspace 父目录，不跨 RPC 传大文本）——判据执行的
    // 硬约束与 A 端 planner 同源。注入在稳定前缀之后、职能后缀之前
    //（稳定前缀字节不动，prompt cache 前缀不变）。board 裁剪形态（无
    // board feature）：host_env 模块随域闸不编译——空段诚实缺席，不猜
    // 不造假段（join 助手过滤空段，稳定前缀字节不动、不留悬空分隔符）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let env_ctx = {
        let home = agent_loop
            .workspace_root()
            .and_then(|w| w.parent().map(|p| p.to_path_buf()));
        crate::board::host_env::host_env_context(home.as_deref()).unwrap_or_default()
    };
    #[cfg(not(all(feature = "board", feature = "cluster")))]
    let env_ctx = String::new();
    let Some(raw) = task
        .required_profession
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        // 无职能子单：稳定前缀 + 环境事实段（职能后缀缺席路径同注入——
        // 非职能任务同样要按宿主能力执行判据）。
        let mut cfg = config.clone();
        cfg.system_prompt = Some(join_prompt_sections(&[
            config.system_prompt.as_deref().unwrap_or(""),
            &env_ctx,
        ]));
        return cfg;
    };
    let slug = nemesis_prompts::professions::meta::normalize_slug(raw);
    let (contract, method) = load_profession_assets(agent_loop.workspace_root().as_deref(), &slug);
    let declared = self_declared_professions(agent_loop)
        .iter()
        .any(|p| nemesis_prompts::professions::meta::normalize_slug(p) == slug);
    tracing::info!(
        task_id = %task.task_id,
        slug = %slug,
        builtin = contract.is_some() && nemesis_prompts::professions::meta::find_builtin(&slug).is_some(),
        declared,
        "[ClusterAgent] Rendering profession suffix"
    );
    // 围栏先解析（原文），渲染用剥除后的正文（yaml 永不进 prompt）。
    let fence_tools = contract
        .as_deref()
        .and_then(nemesis_prompts::professions::fence::parse_tool_fence);
    let contract_rendered = contract
        .as_deref()
        .map(nemesis_prompts::professions::fence::strip_tool_fence);
    let suffix = nemesis_prompts::professions::render::render_profession_suffix(
        nemesis_prompts::professions::render::SuffixRender {
            slug: &slug,
            contract: contract_rendered.as_deref(),
            method: method.as_deref(),
            declared,
        },
    );
    let mut cfg = config.clone();
    let body = join_prompt_sections(&[
        config.system_prompt.as_deref().unwrap_or(""),
        &env_ctx,
        &suffix,
    ]);
    cfg.system_prompt = Some(body);
    // 工具面装配（先算后用）：fence 白名单打底（开关开且契约有围栏块），
    // 否则全注册表；trim 开闸 + CATALOG 有声明 → 从面里裁掉声明工具。
    // 显式全禁（Some(空)）→ question 哨兵形态（已是最大裁剪，trim 不叠加）。
    let trim = agent_loop
        .current_worker_tool_trim()
        .then(|| nemesis_prompts::professions::meta::find_builtin(&slug))
        .flatten()
        .map(|meta| meta.tool_trim)
        .filter(|t| !t.is_empty());
    let fence_whitelist = agent_loop
        .current_profession_tool_fence()
        .then_some(fence_tools)
        .flatten();
    if let Some(allowed) = fence_whitelist {
        cfg.tools = if allowed.is_empty() {
            vec![nemesis_agent::r#loop::FENCE_EXEMPT_TOOLS[0].to_string()]
        } else {
            apply_tool_trim(allowed, trim)
        };
        cfg.tool_fence_profession = Some(slug);
    } else if let Some(trim) = trim {
        let before = agent_loop.tools().len();
        let all: Vec<String> = agent_loop.tools().keys().cloned().collect();
        cfg.tools = apply_tool_trim(all, Some(trim));
        let trimmed_to = cfg.tools.len();
        tracing::info!(
            task_id = %task.task_id,
            slug = %slug,
            from = before,
            to = trimmed_to,
            "[ClusterAgent] tool_trim applied (no fence block): supply whitelist narrowed by profession declaration"
        );
        cfg.tool_fence_profession = Some(slug);
    }
    cfg
}

/// 从工具白名单裁掉职能声明的 `tool_trim` 清单（question 豁免恒保
/// ——FENCE_EXEMPT_TOOLS 成员不受裁剪）。trim 缺席（关闸/无声明）= 原样
/// 返回（零行为变化）。裁剪只动供给面白名单；调用面的诚实拒绝文案由
/// `tool_fence_profession` 标注走既有派发闸，无需此处额外注记。
fn apply_tool_trim(base: Vec<String>, trim: Option<&'static [&'static str]>) -> Vec<String> {
    let Some(trim) = trim else {
        return base;
    };
    base.into_iter()
        .filter(|t| {
            nemesis_agent::r#loop::FENCE_EXEMPT_TOOLS.contains(&t.as_str())
                || !trim.contains(&t.as_str())
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Truncate a string to at most `max_len` characters, respecting char boundaries.
fn truncate_str(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        return s.to_string();
    }
    match s.char_indices().nth(max_len) {
        Some((idx, _)) => {
            let mut truncated = s[..idx].to_string();
            truncated.push_str("...");
            truncated
        }
        None => s.to_string(),
    }
}

/// F-（实证）路径基准判定：档案管线任务（工作副本有基线 sidecar）
/// → Some(exec_dir)，否则 None。`build_context`（dispatch 层文件工具/执行
/// cwd 的相对路径基准）与 `deliver_files_back`（交付回传相对路径解析）
/// 共用——两处口径必须一致，否则 worker 按 tool_path_base 写对的相对
/// 路径，回传时却按进程 cwd 读不到（根修：交付回传面此前
/// 对相对路径形同虚设）。
///
/// **code/ 目录树形改造裁定（2026-12-03 计划 #3 实施偏差，评审留痕）**：
/// B 端基准**保持 exec_dir（仓库根相对）不切 code/**——worker 的文件
/// 工具相对路径、交付清单路径、`file:` 锚点三面共用**同一仓库根相对
/// 形态**（`code/src/main.rs`），零歧义。若基准切 code/（计划原文），
/// worker 照锚点形态把 `code/src/main.rs` 抄进 write_file 会静默落
/// `<exec>/code/code/src/main.rs`（围栏内无报错、位置错、锚点 MISS →
/// 假 FAIL 烧重派预算）——静默错位比 exec 摩擦（`cargo test` 在仓库根
/// 报 could not find Cargo.toml，worker 看得见会自愈 cd）危害大。
/// exec 摩擦已由评审端 exec 锚 cwd=code/（anchor.rs #4）覆盖；changeset
/// 落 code/ 子树的本意由 worker 契约布局行
///（nemesis-prompts professions/cluster_worker.md 工作区纪律）达成。
fn cluster_task_path_base(
    agent_loop: &AgentLoop,
    task: &nemesis_cluster::cluster_task::ClusterTask,
) -> Option<std::path::PathBuf> {
    let ws = agent_loop.workspace_root()?;
    let exec_dir = nemesis_cluster::exec_workspace::exec_dir_for(&ws, &task.task_id);
    (exec_dir
        .join(nemesis_cluster::exec_workspace::BASELINE_SIDECAR_NAME)
        .exists())
    .then_some(exec_dir)
}

/// Build a RequestContext for a cluster task.
///
/// `chat_id` 用稳定的 `session_key`（而不是 `node_id:task_id`），让同一对端节点的多次
/// peer_chat 共享 chat_id。这样下游工具（cluster_rpc 多跳传播、cron、spawn）拿到的
/// chat_id 不会每次变化，避免历史断裂和路由失效。
fn build_context(
    agent_loop: &AgentLoop,
    task: &nemesis_cluster::cluster_task::ClusterTask,
) -> RequestContext {
    let mut ctx = RequestContext::new(
        "cluster",
        &task.source.session_key,
        &task.source.node_id,
        &task.source.session_key,
    );
    // F-（UAT 实证）：档案管线任务（工作副本有基线 sidecar）→ dispatch
    // 层文件工具/执行 cwd 的相对路径基准 = 工作副本目录。worker 误用相对路径
    // 不再静默落到工作副本之外（变更集只扫 exec 目录——落外面=成果丢失）。
    // 非档案任务（无 sidecar）与普通会话一样 base 为空，零行为变化。
    ctx.tool_path_base = cluster_task_path_base(agent_loop, task);
    ctx
}

/// Restore conversation history from SessionStore into the given AgentInstance.
///
/// Mirrors `AgentLoop::get_or_create_instance`:
/// - Reads `StoredSession` by `session_key`
/// - If non-empty, converts messages to `ConversationTurn` and calls `set_history`
/// - Restores the summary cache (text + covers_up_to); legacy files (field
///   absent) map covers_up_to so all loaded messages are sent verbatim
///
/// Failures are silent (no panic) — cluster peer_chat must degrade gracefully
/// if SessionStore is unavailable or corrupt. Returns the number of restored
/// messages for logging.
fn restore_session_history(
    agent_loop: &AgentLoop,
    instance: &AgentInstance,
    session_key: &str,
) -> usize {
    let store = match agent_loop.session_store() {
        Some(s) => s,
        None => return 0,
    };
    let stored = store.get_or_create(session_key);
    if stored.messages.is_empty() {
        return 0;
    }
    let covers = store.get_summary_covers_up_to(session_key);
    let history: Vec<nemesis_agent::types::ConversationTurn> =
        stored.messages.into_iter().map(|m| m.into()).collect();
    let count = history.len();
    instance.set_history(history);
    if !stored.summary.is_empty() {
        let history = instance.get_history();
        if !history.is_empty() {
            let c = match covers {
                Some(c) => c.clamp(1, history.len()),
                None => history
                    .iter()
                    .take_while(|t| t.role == "system")
                    .count()
                    .max(1),
            };
            instance.set_summary_cache(Some(nemesis_agent::instance::SummaryCache {
                covers_up_to: c,
                text: stored.summary,
            }));
        }
    }
    count
}

/// 任务粒度规则回收：worker 任务终态（execute_new_task / resume_task
/// 的同步完成路径）摘除审批卡「🧷 本任务内允许」写入的任务内规则——
/// 规则 identity 是 (op, pattern, scope=session_key)，任务会话键不复用，
/// 残留规则永不命中但会随规则表膨胀。best-effort：workspace 缺席 /
/// 摘除失败只 WARN 不阻塞任务收尾；会话删除级联（handlers/sessions.rs）
/// 仍会兜底回收。DND/全局规则（scope=None）不受影响。
#[cfg(feature = "security")]
fn purge_task_scoped_rules(agent_loop: &AgentLoop, session_key: &str) {
    let Some(ws) = agent_loop.workspace_root() else {
        return;
    };
    let rules_path = nemesis_security::approval_rules::resolve_rules_path_in_workspace(&ws);
    match nemesis_security::approval_rules::purge_rules_for_scope(&rules_path, session_key) {
        Ok(0) => {}
        Ok(n) => tracing::info!(
            session_key = %session_key,
            removed = n,
            "[ClusterAgent] Purged task-scoped approval rules on task completion"
        ),
        Err(e) => tracing::warn!(
            session_key = %session_key,
            error = %e,
            "[ClusterAgent] Failed to purge task-scoped approval rules (best-effort)"
        ),
    }
}

/// 非 security 构建无规则表，回收面退化为 no-op。
#[cfg(not(feature = "security"))]
fn purge_task_scoped_rules(_agent_loop: &AgentLoop, _session_key: &str) {}

/// Persist the full instance history + summary cache for a session to
/// SessionStore.
///
/// Mirrors `AgentLoop::run_agent_loop_internal`'s save path (post-refactor):
/// the store holds the FULL instance history (not just a user/assistant log)
/// so the summary cache's covers_up_to index stays coherent across turns.
///
/// Used by both `execute_new_task` and `resume_task` on their sync-completion paths.
/// Async paths (task went async again) skip this — the next resume will write the
/// final response when it eventually completes. The user/assistant content is
/// already in the instance history (added by run_with_trace / the resume
/// snapshot), so no separate content args are needed.
fn persist_session_history(agent_loop: &AgentLoop, instance: &AgentInstance, session_key: &str) {
    let store = match agent_loop.session_store() {
        Some(s) => s,
        None => return,
    };
    store.get_or_create(session_key);
    // Set the cache BEFORE set_history: trim_to_limit reads covers_up_to to
    // decide which oldest messages are safe to drop and adjusts it downward;
    // setting it first keeps the store coherent (mirrors AgentLoop's save path).
    match instance.get_summary_cache() {
        Some(cache) => {
            store.set_summary(session_key, &cache.text);
            store.set_summary_covers_up_to(session_key, Some(cache.covers_up_to));
        }
        None => {
            store.set_summary(session_key, "");
            store.set_summary_covers_up_to(session_key, None);
        }
    }
    let stored: Vec<nemesis_agent::session::StoredMessage> = instance
        .get_history()
        .iter()
        .map(nemesis_agent::session::StoredMessage::from)
        .collect();
    store.set_history(session_key, stored);
    if let Err(e) = store.save(session_key) {
        tracing::warn!(
            session_key = %session_key,
            error = %e,
            "[ClusterAgent] Failed to persist session history"
        );
    }
}

/// Check if the last execution ended in an async cluster_rpc by inspecting
/// the conversation history for the `__CLUSTER_ASYNC__` marker.
///
/// Prior implementation matched the user-facing message text
/// ("已发送请求到远程节点"), which coupled detection to a specific wording.
/// After Plan C changed that template to "老爷，去找 X 帮个忙了，稍等哈~",
/// the detection broke. We replaced it with a structured check on the
/// tool_result marker — the marker is the load-bearing signal and is
/// independent of how the message is phrased for the user.
fn is_async_done(conversation: &[nemesis_agent::types::ConversationTurn]) -> bool {
    conversation
        .iter()
        .rev()
        .any(|t| t.role == "tool" && t.content.contains("__CLUSTER_ASYNC__"))
}

/// Extract child_task_id and tool_call_id from the conversation history.
///
/// Looks for the tool result containing `__CLUSTER_ASYNC__` JSON marker
/// (written by run_llm_loop when __ASYNC__ is detected) and the
/// preceding assistant turn's tool_calls[0].id.
///
/// Falls back to text-based "Task ID: " parsing for older format compatibility.
fn extract_async_info(
    conversation: &[nemesis_agent::types::ConversationTurn],
) -> Option<(String, String)> {
    let mut child_task_id = None;
    let mut tool_call_id = None;

    // Scan conversation in reverse to find the async markers.
    for (i, turn) in conversation.iter().enumerate().rev() {
        if turn.role == "tool" {
            // Try structured JSON marker first.
            if let Some(marker_start) = turn.content.find("__CLUSTER_ASYNC__") {
                let json_str = &turn.content[marker_start + "__CLUSTER_ASYNC__".len()..];
                if let Ok(info) = serde_json::from_str::<serde_json::Value>(json_str) {
                    child_task_id = info
                        .get("task_id")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                }
            }

            // Fallback: text-based "Task ID: " parsing.
            if child_task_id.is_none()
                && turn.content.contains("Task ID:")
                && let Some(pos) = turn.content.rfind("Task ID: ")
            {
                let rest = &turn.content[pos + "Task ID: ".len()..];
                child_task_id = rest.split_whitespace().next().map(String::from);
            }

            if child_task_id.is_some() {
                // Look at the preceding assistant turn for the tool_call_id.
                if i > 0
                    && let Some(prev) = conversation.get(i - 1)
                    && prev.role == "assistant"
                    && let Some(tc) = prev.tool_calls.first()
                {
                    tool_call_id = Some(tc.id.clone());
                }
                break;
            }
        }
    }

    match (child_task_id, tool_call_id) {
        (Some(ct), Some(tc)) => Some((ct, tc)),
        _ => None,
    }
}

/// Extract the final text message from agent events.
fn extract_final_message(events: &[AgentEvent]) -> String {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            AgentEvent::Done(msg) => Some(msg.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// （真机日志分析）：turn 终止原因 → 回调 status 映射。
///
/// 若事件流以 `Error` 终止（校验预算耗尽 / LLM 重试耗尽 / 升级硬停等
/// force_stop 路径），返回该错误文本——这类 turn 是失败终止，不能包装成
/// success 回调（真机 7/7 样本都是 0.6~1.5ms 内 success + 空交付）。
/// 只有末事件是 `Done`（或流为空但无 Error）时返回 None。
fn terminal_error(events: &[AgentEvent]) -> Option<String> {
    events.last().and_then(|e| match e {
        AgentEvent::Error(msg) => Some(msg.clone()),
        _ => None,
    })
}

/// Count LLM rounds from agent events (mirrors main agent's formula in loop.rs).
fn count_llm_rounds(events: &[AgentEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ToolCall(_)))
        .count()
        + 1
}

/// Send a callback for a completed task.
///
/// 收口：走 [`send_callback_or_persist`] 统一定义 ——
/// 回调成功 → `persister.delete(task_id)` 清理 set_running 占位；回调失败
/// （对端宕机等）→ `persister.set_result` 落盘真实结果，A 端重启后的恢复
/// 轮询（query_task_result）才能查到。此前直连裸 send_callback，真实结果
/// 从不落盘 → 恢复链在生产 work-queue 路径下失效（真机发现）。
async fn send_task_callback(
    rpc_client: Option<&RpcClient>,
    result_persister: Option<&dyn TaskResultPersister>,
    task: &nemesis_cluster::cluster_task::ClusterTask,
    self_node_id: &str,
    status: &str,
    response: &str,
    error: &str,
    saw_security_denial: bool,
    usage: Option<serde_json::Value>,
    delivery: Option<serde_json::Value>,
    path_base: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) {
    // P2A：终结失败分类随 error 回调上行（success =
    // None，字段不落），A 端验收重派决策据此避免同 worker 同模型盲重派。
    // 批3：deny 会话证据置顶覆盖（resolve_fail_class，识别即冻结）。
    let fail_class = resolve_fail_class(status, response, error, saw_security_denial);
    tracing::info!(
        task_id = %task.task_id,
        status = %status,
        fail_class = ?fail_class,
        has_delivery = delivery.is_some(),
        target_node = %task.source.node_id,
        "[ClusterAgent] Sending callback"
    );

    send_callback_or_persist(
        rpc_client,
        result_persister,
        &None,
        &task.source.node_id,
        self_node_id,
        &task.task_id,
        status,
        response,
        error,
        usage,
        fail_class,
        delivery,
        task.dispatch_generation,
    )
    .await;

    // G（goal）：成功交付 → 解析交付文本中的文件路径回传 master
    // （失败/取消不回传；解析/读取失败诚实降级——交付评论内联源码兜底）。
    // 相对路径按 path_base（= dispatch 层 tool_path_base 同源）解析（无
    // path_base 回落 workspace root，与文件工具相对路径解析同源）；解析
    // 结果强制过工作区围栏（BUG-20261129-049）。
    if status == "success" {
        deliver_files_back(
            rpc_client,
            task,
            self_node_id,
            response,
            path_base,
            workspace_root,
        )
        .await;
    }
}

/// 交付文件路径解析 + 工作区围栏（BUG-20261129-049，回归锁锚点）。
///
/// 相对路径 → path_base 拼接（与 dispatch 层 tool_path_base 同源）；无
/// path_base 回落 workspace root（与 worker 文件工具相对路径解析同源）；
/// 绝对路径原样。解析结果必须落在 worker workspace root 内——与文件
/// 工具围栏同源谓词 [`nemesis_agent::loop_tools::validate_workspace_path`]
/// （canonicalize 双侧比对，防 symlink escape / Windows 8.3 短名）。
/// 交付回传是证据通道而非用户定向读，围栏无条件强制（restrict=true，
/// 镜像集群 worker 装配 ASM-04 强制 restrict=true）——模型 authored 路径
/// 不得成为 worker 文件工具围栏的旁路（同信任形态：BUG-20261107-001
/// 模型 authored 内容 → 无闸敏感本地操作）。返回 None = 界外/无法解析，
/// 诚实跳过（交付评论内联源码兜底）。
fn resolve_delivery_path(
    authored: &str,
    path_base: Option<&std::path::Path>,
    workspace_root: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let p = std::path::Path::new(authored);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else {
        match path_base {
            Some(base) => base.join(p),
            None => workspace_root.join(p),
        }
    };
    let boundary = nemesis_agent::loop_tools::WorkspaceBoundary {
        root: workspace_root.to_path_buf(),
        restrict: true,
        extra_roots: Vec::new(),
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    };
    nemesis_agent::loop_tools::validate_workspace_path(
        &resolved.to_string_lossy(),
        &boundary,
        nemesis_agent::loop_tools::FenceOpFamily::Read,
    )
    .ok()
}

/// G（goal）交付文件回传：解析交付文本反引号里的路径（五段式「改动
/// 文件路径」清单），逐个（≤20 个、单文件 ≤8MB、需存在、**需落 worker
/// workspace root 内**）base64 后经 nb_bus ns="task" op="delivery.files"
/// 推给 master 落资产。fire-and-forget：失败只 debug（master 侧溯源线索
/// =交付评论里的内联源码与路径）。相对路径按 path_base 解析（与 dispatch
/// 层 tool_path_base 同源——[`cluster_task_path_base`]），无 path_base 回落
/// workspace root（与文件工具相对路径解析同源）；解析结果强制过工作区
/// 围栏（[`resolve_delivery_path`]，BUG-20261129-049）——否则档案管线里
/// worker 按工作副本根写的相对路径全部落空，且模型 authored 路径会绕过
/// worker 文件工具围栏读任意盘上文件。workspace_root 缺席 = 围栏无法
/// 裁决，整个回传通道诚实跳过。
async fn deliver_files_back(
    rpc_client: Option<&RpcClient>,
    task: &nemesis_cluster::cluster_task::ClusterTask,
    self_node_id: &str,
    delivery_text: &str,
    path_base: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) {
    use base64::Engine as _;
    const MAX_FILES: usize = 20;
    const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;

    let mut paths: Vec<String> = Vec::new();
    for seg in delivery_text.split('`') {
        let t = seg.trim();
        // 路径形态启发：含分隔符、无空白、非纯词（回退靠内联源码）。
        if (t.contains('/') || t.contains('\\'))
            && !t.contains(' ')
            && t.len() > 3
            && !paths.iter().any(|x| x == t)
        {
            paths.push(t.to_string());
            if paths.len() >= MAX_FILES {
                break;
            }
        }
    }
    if paths.is_empty() {
        return;
    }
    let Some(rpc) = rpc_client else {
        return;
    };
    // 工作区围栏前置（BUG-20261129-049）：workspace root 缺席 = 围栏无法
    // 裁决，整个回传通道诚实跳过（可观测，不静默读盘）。
    let Some(ws_root) = workspace_root else {
        tracing::debug!(task_id = %task.task_id,
            "[ClusterAgent] workspace root unavailable; delivery files channel skipped (fence requires it)");
        return;
    };

    let mut files = Vec::new();
    for p in &paths {
        // 相对路径 → path_base 拼接（无 path_base 回落 workspace root）；
        // 绝对路径原样；解析结果强制过工作区围栏——界外 = 跳过（诚实
        // 降级，交付评论内联源码兜底）。
        let Some(resolved) = resolve_delivery_path(p, path_base, ws_root) else {
            tracing::debug!(task_id = %task.task_id, path = %p,
                "[ClusterAgent] delivery path outside workspace fence; skipped");
            continue;
        };
        let Ok(meta) = std::fs::metadata(&resolved) else {
            continue;
        };
        if !meta.is_file() || meta.len() as usize > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&resolved) else {
            continue;
        };
        let name = p.rsplit(['/', '\\']).next().unwrap_or("file").to_string();
        files.push(serde_json::json!({
            "name": name,
            "content_b64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        }));
    }
    if files.is_empty() {
        return;
    }

    let payload = serde_json::json!({
        "v": nemesis_cluster::envelope::ENVELOPE_VERSION,
        "ns": "task",
        "op": "delivery.files",
        "corr_id": uuid::Uuid::new_v4().to_string(),
        "body": { "task_id": task.task_id, "files": files },
    });
    let request = RPCRequest {
        id: uuid::Uuid::new_v4().to_string(),
        action: ActionType::Custom(nemesis_cluster::envelope::NB_BUS_ACTION.to_string()),
        payload,
        source: self_node_id.to_string(),
        target: Some(task.source.node_id.clone()),
    };
    if let Err(e) = rpc.call(&task.source.node_id, request).await {
        tracing::debug!(task_id = %task.task_id, error = %e,
            "[ClusterAgent] 交付文件回传失败（交付评论内联源码兜底）");
    } else {
        tracing::info!(task_id = %task.task_id, count = files.len(),
            "[ClusterAgent] 交付文件已回传 master");
    }
}

/// P2A（双端真机根修）：终结失败分类——error 回调负载
/// 携带结构化 `fail_class`，A 端验收重派决策据此避免同 worker 同模型盲目
/// 重派（能力类失败重派同节点大概率原样复现：校验预算耗尽连烧两轮
/// 重派预算）。分类权威 = 各终结路径的稳定文本前缀（loop.rs 生成侧与此
/// 处消费侧同步演化，tests 钉死契约）：
/// - `validation_budget`：工具参数校验连续失败（loop.rs 校验预算耗尽停轮）
/// - `escalation`：turn_guard 升级硬停（稳定前缀
///   [`nemesis_agent::turn_guard::ESCALATION_MARKER`]）
/// - `llm_timeout` / `llm_failure`：LLM 调用终结失败（transient 重试耗尽 /
///   非瞬态错误），超时形态单列（撞墙检测的跨端可观测面；尽力匹配——
///   provider 错误文案不受本侧控制）
/// - `llm_rate_limit`：上游 429 限流重试耗尽
///   （loop.rs 重试环终局文案含「rate limited」），评审重派决策据此避免
///   同 worker 同模型盲重派
/// - `empty_result`：turn 正常结束但无交付文本
/// - `token_budget`（集群无人值守硬化）：会话 token 预算耗尽——
///   loop 硬停与入口拒接两类文案同前缀
///   [`nemesis_agent::token_budget::SESSION_TOKEN_BUDGET_MARKER`]；master
///   board_review 识别后转人工不重派
/// - `mandate_violation`（b，三期）：mandate 执行面守卫
///   终局（时限/token 预算/调用次数超限，稳定前缀
///   [`nemesis_agent::mandate_guard::MANDATE_VIOLATION_MARKER`]）——授权
///   状态不变时重放大概率复现，board_review 按能力类失败处理；②b 起
///   worker 自报 `失败类别：权限不足` 亦归此类（授权面语义，换节点或转人工）
/// - `environmental`（② fail_class 扩展，b）：执行环境缺失——
///   worker 自报 `失败类别：环境缺失`（六词失败纪律解析桥）或 exec 兜底
///   文本命中窄环境特征（permission denied / command not found /
///   connection refused 等）。换节点重试有意义（不同节点环境不同）
/// - `resource_conflict`（② b）：worker 自报 `失败类别：资源冲突`
///   ——[TOUCH] 声明外的并发资源竞争；换节点或错峰重派有意义
/// - `unknown_side_effect`（② b）：副作用后果不明——当前无 B 端自动
///   生产者（worker 六词无对应项，留待人工标记/Replanner 面），
///   A 端 KNOWN 白名单 + 冻结策略映射已备（识别即冻结不自动重派）
/// - `exec_failed`：其它失败（兜底；环境特征不命中仍落此类）。success 回
///   调返回 None（不落字段）。
///
/// 解析顺序：worker 六词自报桥（`失败类别：` 前缀，最具体的信号）优先于
/// 系统侧稳定前缀——worker 明确说了类别，系统侧前缀不覆盖。
/// deny 反馈证据扫描（批3 处置闭环，worker 侧）：会话历史 tool 轮命中
/// 安全管线 deny 稳定签名 = 本任务执行期间有工具调用被安全 8 层拦停。
/// deny 文本回灌对话是模型能看到它的前提（tool_dispatch deny 臂渲染），
/// 因此 tool 轮内容（原始工具输出，不裁剪不溢出）是可靠证据点；
/// assistant/user 轮的引用不认（模型复述/告知用户的文本不算执行证据
/// ——防「模型讨论 deny」误触发）。
#[cfg(all(feature = "board", feature = "cluster"))]
fn history_saw_security_denial(history: &[ConversationTurn]) -> bool {
    history.iter().any(|t| {
        t.role == "tool"
            && t.content
                .contains(crate::board::review::SECURITY_DENY_SIGNATURE)
    })
}

/// board 裁剪形态（无 board feature）：deny 处置闭环（批3）随域闸不编译
/// ——无签名常量可扫，诚实无证据 = false = 批3 前分类链原样（不是静默
/// 换语义，是该证据点在裁剪形态本就不存在）。
#[cfg(not(all(feature = "board", feature = "cluster")))]
fn history_saw_security_denial(_history: &[ConversationTurn]) -> bool {
    false
}

/// 终结失败分类裁决（批3 置顶覆盖）：会话证据命中安全拦截签名时
/// fail_class 钉死 `security_denied`（优先于六词自报桥与系统前缀——系统
/// 逐字证据 > 模型自述；无人值守窗内残余 deny = 用户显式 deny 规则 /
/// 结构性硬墙 / fail-closed，绕用户 deny 规则改道不是无人值守职权）。
/// 无 deny 证据 = 既有分类链原样（兼容不变）。success 回调不受影响
/// （success-with-deny 的温和报告路径由 A 端评论扫描停车臂兜住）。
fn resolve_fail_class(
    status: &str,
    response: &str,
    error: &str,
    saw_security_denial: bool,
) -> Option<&'static str> {
    if status == "error" && saw_security_denial {
        return Some("security_denied");
    }
    classify_terminal_failure(status, response, error)
}

fn classify_terminal_failure(status: &str, response: &str, error: &str) -> Option<&'static str> {
    if status != "error" {
        return None;
    }
    let text = if error.is_empty() { response } else { error };
    // 六词失败纪律桥（a worker 契约 + b 解析）：worker 失败上报
    // 第一行自报类别 → fail_class。词→类映射与 board_review 的重派策略
    // 对齐（环境缺失/资源冲突→环境类换节点、参数问题→escalation 改写
    // 任务、超时→transient 加时长、权限不足→授权面）。类别词后可跟一句
    // 话事实，故用 starts_with。
    if let Some(cat) = text.strip_prefix(FAILURE_REPORT_PREFIX) {
        return Some(if cat.starts_with("环境缺失") {
            "environmental"
        } else if cat.starts_with("资源冲突") {
            "resource_conflict"
        } else if cat.starts_with("参数问题") {
            "escalation"
        } else if cat.starts_with("超时") {
            "llm_timeout"
        } else if cat.starts_with("权限不足") {
            "mandate_violation"
        } else {
            // 其他（六词兜底）：现象不明，保守按 exec_failed。
            "exec_failed"
        });
    }
    if text.starts_with("工具参数校验连续失败") {
        Some("validation_budget")
    } else if text.starts_with(nemesis_agent::turn_guard::ESCALATION_MARKER) {
        Some("escalation")
    } else if text.starts_with(nemesis_agent::token_budget::SESSION_TOKEN_BUDGET_MARKER) {
        Some("token_budget")
    } else if text.starts_with(nemesis_agent::mandate_guard::MANDATE_VIOLATION_MARKER) {
        Some("mandate_violation")
    } else if text.starts_with("worker 返回空结果") {
        Some("empty_result")
    } else if text.starts_with("Error:") {
        let lower = text.to_ascii_lowercase();
        if lower.contains("timed out") || lower.contains("timeout") || text.contains("超时") {
            Some("llm_timeout")
        } else if lower.contains("rate limited") || lower.contains("429") {
            Some("llm_rate_limit")
        } else {
            Some("llm_failure")
        }
    } else {
        // exec 兜底细分（② b）：窄环境特征命中 → environmental（换
        // 节点重试有意义）；不命中仍按 exec_failed（能力类保守）。「not
        // found」太宽不收（任务级缺文件 ≠ 环境缺失），只收强环境信号。
        // 段感知（2026-12-24）：合成响应的持有段（历史轮正文）可能含
        // 环境词噪声——只扫首段（Error 契约面不合成，first_segment = 原文
        // 同口径；合成响应首段 = 本轮通知 / 首个搁置段）。
        let probe = nemesis_agent::held_text::first_segment(text);
        let lower = probe.to_ascii_lowercase();
        if [
            "permission denied",
            "access is denied",
            "command not found",
            "is not recognized",
            "connection refused",
        ]
        .iter()
        .any(|p| lower.contains(p))
            || probe.contains("拒绝访问")
        {
            Some("environmental")
        } else {
            Some("exec_failed")
        }
    }
}

/// 本轮 token 用量提取（二期）：run 前后各取一次 session 聚合，差值 =
/// 本任务消耗（饱和减法防下溢——并发清扫/rollup 可能削行）。设计裁决：
/// AgentEvent 事件流目前不携带 usage，走 goal 钦定的 fallback 查
/// data_store（两次聚合查询代价可忽略）；未装配 data_store = None。
fn extract_task_usage(
    agent_loop: &AgentLoop,
    session_key: &str,
    before: &nemesis_data::SessionUsageAgg,
) -> Option<serde_json::Value> {
    let ds = agent_loop.data_store()?;
    let after = ds.aggregate_session_usage(session_key).ok()?;
    Some(task_usage_delta(before, &after))
}

/// 纯差值（单测钉死）：after - before 逐字段饱和减法（防下溢——retention
/// 清扫 / rollup 可能在任务执行窗口削行）。
fn task_usage_delta(
    before: &nemesis_data::SessionUsageAgg,
    after: &nemesis_data::SessionUsageAgg,
) -> serde_json::Value {
    // B74：reasoning 差值。None 语义保真（「未上报」≠「上报零」）：
    // after 未上报 → null（窗口内没有新上报行）；before 未上报 → 原样取
    // after；两侧都有 → 饱和差（削行钳 0）。
    let reasoning = match (before.reasoning_tokens, after.reasoning_tokens) {
        (_, None) => None,
        (None, Some(a)) => Some(a),
        (Some(b), Some(a)) => Some((a - b).max(0)),
    };
    serde_json::json!({
        // 负差钳 0（saturating_sub 只防 i64 下溢，不防语义负值——retention
        // 清扫/rollup 削行时 after 可能小于 before）。
        "input_tokens": (after.input_tokens - before.input_tokens).max(0),
        "output_tokens": (after.output_tokens - before.output_tokens).max(0),
        "requests": (after.requests - before.requests).max(0),
        "cost_usd": (after.total_cost_usd - before.total_cost_usd).max(0.0),
        "reasoning_tokens": reasoning,
    })
}

/// 多跳用量合并（异步多跳根修）：async 暂存的此前各跳累计 +
/// 本轮差值，逐字段饱和加法。`carried` 缺失/字段缺失按 0 处理（旧任务
/// 记录无 stash、旧 delta 形态缺字段都兼容）。
fn task_usage_merge(
    carried: Option<&serde_json::Value>,
    leg: &serde_json::Value,
) -> serde_json::Value {
    let num = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
    let fnum = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
    let empty = serde_json::Value::Null;
    let c = carried.unwrap_or(&empty);
    let sat_add = |a: i64, b: i64| a.saturating_add(b);
    // B74：reasoning 合并——两侧都缺失/null → null（全链未上报不冒充零）；
    // 任一侧有值 → 缺侧按 0 计入合计（SQL SUM 同语义）。旧 delta 形态
    // 无该键 = 未上报，兼容。
    let opt_num = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_i64());
    let reasoning = match (
        opt_num(c, "reasoning_tokens"),
        opt_num(leg, "reasoning_tokens"),
    ) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
    };
    serde_json::json!({
        "input_tokens": sat_add(num(c, "input_tokens"), num(leg, "input_tokens")),
        "output_tokens": sat_add(num(c, "output_tokens"), num(leg, "output_tokens")),
        "requests": sat_add(num(c, "requests"), num(leg, "requests")),
        "cost_usd": fnum(c, "cost_usd") + fnum(leg, "cost_usd"),
        "reasoning_tokens": reasoning,
    })
}

/// 执行前快照 session 用量（[`extract_task_usage`] 的前半；未装配 = 全零）。
fn snapshot_session_usage(
    agent_loop: &AgentLoop,
    session_key: &str,
) -> nemesis_data::SessionUsageAgg {
    agent_loop
        .data_store()
        .and_then(|ds| ds.aggregate_session_usage(session_key).ok())
        .unwrap_or_default()
}

/// Handle task execution error: mark as failed and send error callback.
async fn handle_task_error(
    task_list: &ClusterTaskList,
    rpc_client: Option<&RpcClient>,
    result_persister: Option<&dyn TaskResultPersister>,
    task: &nemesis_cluster::cluster_task::ClusterTask,
    self_node_id: &str,
    error_msg: &str,
) {
    let error_preview = truncate_str(error_msg, 200);
    nemesis_cluster::logger::log_task("exec_failed", &task.task_id, &error_preview);
    task_list.update_status(&task.task_id, TaskStatus::Failed);
    send_task_callback(
        rpc_client,
        result_persister,
        task,
        self_node_id,
        "error",
        "",
        error_msg,
        false,
        None,
        None,
        None,
        None,
    )
    .await;
    nemesis_utils::blocking::run_off_worker(|| task_list.complete_task(&task.task_id)); // BUG-20261207-001：守卫 offload，韧性删除睡眠退避不堵 worker
}

// ---------------------------------------------------------------------------
// Board discussion（Swarm：worker 被动响应）
// ---------------------------------------------------------------------------

/// 消费一条讨论唤醒事件：线程上下文 + 节点身份 + 唤醒原因 → 轻量
/// AgentInstance 跑一轮 → [SILENT] 判定沉默 / 非静默回帖 master。
///
/// estop 覆盖：跑在与 work queue 同一个 agent loop 上（build 阶段已
/// set_estop）——estop 冻结时 LLM 调用被拒/中断，最终回复为空，静默丢弃。
async fn handle_discussion(
    agent_loop: &AgentLoop,
    config: &AgentConfig,
    rpc_client: Option<&RpcClient>,
    cluster_observer: Option<&ClusterRequestLoggerObserver>,
    self_node_id: &str,
    reply_failure_note: Option<&ReplyFailureNote>,
    event: &DiscussionEvent,
) {
    let thread_key = format!("{}:{}", event.thread_kind, event.thread_id);
    tracing::info!(
        target: "board_bus",
        thread = %thread_key,
        seq = event.seq,
        wake = %event.event,
        from = %event.from_node,
        "[ClusterAgent] Discussion wake, running one agent round"
    );

    // Per-round AgentInstance：与 work queue 任务同款（吃集群身份 system
    // prompt）。会话不落 SessionStore——讨论状态真相源在 master 台账，每轮
    // 上下文由 wake 包随带（幂等重放安全：同 seq 不重复入队）。
    // 工具围栏（profession-capability-evolution）：讨论轮按
    // 本节点宣告职能的契约围栏交集收窄工具面（D 裁决）。tool_fence_
    // profession 留 None——派发拒绝文案走无职能的通用措辞（讨论无单一职
    // 能来源）。
    let mut cfg = config.clone();
    if let Some(allowed) = discussion_tool_fence(agent_loop) {
        cfg.tools = allowed;
    }
    let instance = AgentInstance::new(cfg);
    let prompt = build_discussion_prompt(self_node_id, event);
    let session_key = format!("board:discussion:{thread_key}");
    let trace_id = format!("board-disc-{}-{}", event.thread_id, event.seq);
    let context = RequestContext::new("board", &session_key, &event.from_node, &session_key);
    let token = tokio_util::sync::CancellationToken::new();
    // Swarm：讨论轮同样落报文（v3 批次 3 B6：真实会话键
    // `board:discussion:{thread_key}` 驱动会话臂路由，报文落会话 home/llm/；
    // 讨论轮是会话形态——每轮上下文由 wake 包随带但会话键稳定，可安全
    // 铸 home）；并补 start/end——run_with_trace 只发
    // LlmRequest/LlmResponse，缺 start 则全部事件被静默丢弃（与 worker
    // 任务同一处置）。会话臂成立的前提 = 无任务臂上下文残留——worker 腿
    // 的 set/clear 紧括号保证（见 execute_new_task 注释）。
    if let Some(obs) = cluster_observer {
        obs.emit_conversation_start(
            &trace_id,
            &session_key,
            "board",
            &thread_key,
            &event.from_node,
            &prompt,
        );
    }
    let events = agent_loop
        .run_with_trace(
            &instance,
            &prompt,
            &context,
            &trace_id,
            false,
            &token,
            None,
            &[],
        )
        .await;
    // BUG-20261207-031 work 桶收口：讨论臂同新任务/resume 腿——单轮讨论的
    // work 键（board:discussion:*）run_llm_loop 只 begin 不 finish，不取走
    // 会残留到进程结束。cancelled/empty/[SILENT] 提前臂同样要收口，故紧贴
    // run 返回放置。
    let _ = agent_loop.work_recorder().finish(&session_key);

    // 先闭合观察者 trace（所有退出路径都要收尾，防 active 表泄漏），
    // 再走取消/沉默判定。
    let reply = extract_final_message(&events);
    if let Some(obs) = cluster_observer {
        let rounds = count_llm_rounds(&events);
        obs.emit_conversation_end(
            &trace_id,
            &session_key,
            "board",
            &thread_key,
            rounds,
            &reply,
            false,
        );
    }

    if token.is_cancelled() {
        tracing::debug!(target: "board_bus", thread = %thread_key,
            "[ClusterAgent] Discussion round cancelled, dropping");
        return;
    }

    let trimmed = reply.trim();
    if trimmed.is_empty() {
        tracing::debug!(target: "board_bus", thread = %thread_key,
            "[ClusterAgent] Discussion round produced empty reply, dropping");
        return;
    }
    // [SILENT] 判定从宽（子串匹配，防人格 system prompt 前后缀污染——
    // 与 master 主持人裁决同一语义）。
    if trimmed.contains("[SILENT]") {
        tracing::debug!(target: "board_bus", thread = %thread_key,
            "[ClusterAgent] Discussion chose silence");
        return;
    }

    post_discussion_reply(rpc_client, self_node_id, reply_failure_note, event, trimmed).await;
}

/// 发送者身份标签：board 开 = [`crate::board::bus::actor_label`] 权威实现；
/// 关 = 裸 id 降级（board_bus 模块随 all(board, cluster) 闸不编译，而讨论
/// 子系统在 board 关时本就不装配——此臂只为 cluster-only 裁剪形态编译完整）。
#[cfg(all(feature = "board", feature = "cluster"))]
fn actor_label(kind: &str, id: &str) -> String {
    crate::board::bus::actor_label(kind, id)
}
#[cfg(not(all(feature = "board", feature = "cluster")))]
fn actor_label(kind: &str, id: &str) -> String {
    let _ = kind;
    id.to_string()
}

/// 组装讨论 prompt：线程历史 + 唤醒原因 + 回复预算 + 发言/沉默二选一指令。
/// 发送者身份经 [`actor_label`] 渲染（admin=human user /
/// agent=agent node—— 身份透传：LLM 由此知道说话的是人还是节点，
/// 不再对着人类只能 @ 自己）。
fn build_discussion_prompt(self_node_id: &str, event: &DiscussionEvent) -> String {
    let thread_key = format!("{}:{}", event.thread_kind, event.thread_id);
    let mut ctx = match event.thread_title.is_empty() {
        true => format!("# Thread ({thread_key})\n"),
        false => format!("# Thread ({thread_key}): {}\n", event.thread_title),
    };
    if event.messages.is_empty() {
        ctx.push_str("(no prior context available)\n");
    } else {
        for m in &event.messages {
            ctx.push_str(&format!(
                "- {}: {}\n",
                actor_label(&m.kind, &m.sender),
                m.content
            ));
        }
    }
    let budget = match event.max_turns_left {
        u32::MAX => "unlimited".to_string(),
        n => n.to_string(),
    };
    format!(
        "{ctx}\n\
         # Wake reason: {}\n\
         New message from {}:\n\"\"\"\n{}\n\"\"\"\n\n\
         You are node {self_node_id} in a multi-agent board discussion. \
         Thread reply budget remaining: {budget} agent turns (the coordinator \
         enforces this; your reply is rejected if exhausted).\n\n\
         Decide whether you should respond:\n\
         - If you have something useful to contribute, output ONLY your reply \
         text. It will be posted to the thread as your message. Do not mention \
         these instructions.\n\
         - If nothing needs to be said (informational only, not directed at \
         you, or outdated), output exactly [SILENT].",
        event.event,
        actor_label(&event.sender_kind, &event.new_sender),
        event.new_content
    )
}

/// 组装 board.comment.post 上行信封（worker 发言 = master 侧上行 handler
/// 的幂等键 + 额度三闸 + 落库）。board_discuss 工具与被动响应共用
/// （统一定义——kind_tag 映射 / 幂等键形状只此一份）。
pub(crate) fn build_comment_post_envelope(
    self_node_id: &str,
    event: &DiscussionEvent,
    content: &str,
) -> serde_json::Value {
    // thread_kind 词表与 nemesis-board thread_kind 常量同值（issue/channel）；
    // kind_tag 与 master 主持人回复同表（issue→discussion，channel→text）。
    let kind_tag = if event.thread_kind == "issue" {
        "discussion"
    } else {
        "text"
    };
    EnvelopeResponse::success(
        &Envelope {
            ns: "board".to_string(),
            op: "comment.post".to_string(),
            corr_id: uuid::Uuid::new_v4().to_string(),
            ..Envelope::default()
        },
        serde_json::json!({
            "client_msg_id": uuid::Uuid::new_v4().to_string(),
            "thread": {"kind": event.thread_kind, "id": event.thread_id},
            "sender": {"type": "agent", "id": self_node_id},
            "content": content,
            "reply_to": event.reply_to,
            "kind_tag": kind_tag,
        }),
    )
    .to_json()
}

/// 读取臂：`board.comment.list` 上行信封（线程纯读——无幂等键、无
/// 额度记账；limit 缺省由 master 侧收敛）。唯一消费点 board_discuss_tool
/// 在 board+cluster 门内——随门裁剪（board 关时常量留场 = dead_code，
/// 同 STALL_MARKER 家族先例）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) fn build_comment_list_envelope(
    thread_kind: &str,
    thread_id: i64,
    limit: i64,
) -> serde_json::Value {
    EnvelopeResponse::success(
        &Envelope {
            ns: "board".to_string(),
            op: "comment.list".to_string(),
            corr_id: uuid::Uuid::new_v4().to_string(),
            ..Envelope::default()
        },
        serde_json::json!({
            "thread": {"kind": thread_kind, "id": thread_id},
            "limit": limit,
        }),
    )
    .to_json()
}

/// 找在线 coordinator（≠本节点）。master 地址每次现查——节点表鲜活，
/// 重选主 / 离线切换不需要重启调用方。board_discuss 与 board_claim 两
/// 工具同源。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) fn find_online_coordinator(
    cluster: &nemesis_cluster::cluster::Cluster,
    self_node_id: &str,
) -> Result<String, String> {
    cluster
        .list_nodes()
        .into_iter()
        .find(|n| {
            n.base.role == nemesis_types::cluster::NodeRole::Coordinator
                && n.base.id != self_node_id
                && n.is_online()
        })
        .map(|n| n.base.id)
        .ok_or_else(|| {
            "no online coordinator known (cluster not started, or master offline \
             — the board.sync backfill channel will retry later)"
                .to_string()
        })
}

/// 回帖发帖节点（单次尝试：RPC 失败 / 被额度拒 → 日志诚实可见，不重试
/// ——下行幂等游标已推进，重试只会造重复发言）。失败时经 `note` 回调落
/// 本地系统注记（B.3 失败可见——发帖侧界面能感知「远端回了但没送到」），
/// 注记失败只增日志不产生新失败路径。
async fn post_discussion_reply(
    rpc_client: Option<&RpcClient>,
    self_node_id: &str,
    note: Option<&ReplyFailureNote>,
    event: &DiscussionEvent,
    content: &str,
) {
    let Some(rpc) = rpc_client else {
        tracing::warn!(target: "board_bus",
            "[ClusterAgent] Discussion reply skipped: no rpc client");
        if let Some(note) = note {
            note(event, "本节点无 RPC 客户端（集群未运行）", content);
        }
        return;
    };
    let payload = build_comment_post_envelope(self_node_id, event, content);
    let thread_key = format!("{}:{}", event.thread_kind, event.thread_id);
    match send_nb_bus(rpc, self_node_id, &event.from_node, payload).await {
        Ok(body) => {
            // 信封响应：ok=false 时错误码诚实可见（quota_exhausted 等）。
            let ok = body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if ok {
                tracing::debug!(target: "board_bus", thread = %thread_key,
                    "[ClusterAgent] Discussion reply posted");
            } else {
                let code = body
                    .pointer("/error/code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                let msg = body
                    .pointer("/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                tracing::warn!(target: "board_bus", code, message = %msg,
                    thread = %thread_key,
                    "[ClusterAgent] Discussion reply rejected by master");
                if let Some(note) = note {
                    note(event, &format!("被对方拒绝（{code}）：{msg}"), content);
                }
            }
        }
        Err(e) => {
            tracing::warn!(target: "board_bus", error = %e, thread = %thread_key,
                "[ClusterAgent] Discussion reply delivery failed");
            if let Some(note) = note {
                note(event, &format!("RPC 投递失败：{e}"), content);
            }
        }
    }
}

/// nb_bus 单次 RPC 往返（信封 payload 进、信封响应 JSON 出）。
/// 被动回帖与 board_discuss 工具共用（统一定义——action 名 / 幂等不做 /
/// result 解空只此一份）。
pub(crate) async fn send_nb_bus(
    rpc: &RpcClient,
    source: &str,
    target: &str,
    payload: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let request = RPCRequest {
        id: uuid::Uuid::new_v4().to_string(),
        action: ActionType::Custom(envelope::NB_BUS_ACTION.to_string()),
        payload,
        source: source.to_string(),
        target: Some(target.to_string()),
    };
    let resp = rpc
        .call(target, request)
        .await
        .map_err(|e| format!("nb_bus rpc to {target}: {e}"))?;
    Ok(resp.result.unwrap_or(serde_json::Value::Null))
}

// ---------------------------------------------------------------------------
// （机制加固）：cluster ask 看板可见化——审批等待不再无声
// ---------------------------------------------------------------------------

/// 从审批 ask 的 chat_id 提取看板单号。worker 侧 cluster 会话键形态
/// `cluster_rpc:{source_node}/board:{n}`（peer_chat_handler 原样拼接；
/// board 派发 chat_id = `board:{number}`，board.rs / board_review.rs 两个
/// 派发点同源）；`board:NB-{n}` 形态无生产产出方，容忍兼容不信任其存在。
/// 非看板会话（dashboard peer_chat 等）/单号非法 → None（调用方静默跳过）。
#[cfg_attr(not(all(feature = "security", feature = "cluster")), allow(dead_code))]
pub(crate) fn issue_number_from_cluster_chat_id(chat_id: &str) -> Option<i64> {
    let board = chat_id.rsplit("/").next()?.trim();
    let n = board.strip_prefix("board:")?;
    let n = n.strip_prefix("NB-").unwrap_or(n);
    n.parse::<i64>().ok().filter(|v| *v > 0)
}

/// 主入口：cluster ask 触发时向 master 权威看板 issue 线程投递系统
/// 注记（审批等待可见化半步）。非看板会话静默跳过；投递单次尝试，失败
/// WARN 不重试（同 `post_discussion_reply` 语义——审批等待不依赖注记到达）。
/// 同步入口（Composite 观察者在审批等待的同步上下文里触发）：有 tokio
/// runtime 则 spawn 后台投递，无 runtime（纯同步测试环境）诚实记日志跳过。
#[cfg(all(feature = "security", feature = "cluster"))]
pub(crate) fn spawn_board_ask_notice(
    cluster: Arc<nemesis_cluster::cluster::Cluster>,
    chat_id: &str,
    request_id: &str,
    operation: &str,
    target: &str,
    risk_level: &str,
    reason: &str,
    timeout_secs: u64,
) {
    let Some(issue_number) = issue_number_from_cluster_chat_id(chat_id) else {
        return; // 非看板 cluster 会话（无 issue 可注记），静默。
    };
    let self_node_id = cluster.node_id().to_string();
    let request_id = request_id.to_string();
    let operation = operation.to_string();
    let target = target.to_string();
    let risk_level = risk_level.to_string();
    let reason = reason.to_string();
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::info!(
            "[BoardAsk] request {request_id}（{operation} → {target}）无可投递 runtime，注记跳过"
        );
        return;
    };
    handle.spawn(async move {
        if let Err(e) = post_board_ask_notice(
            cluster,
            &self_node_id,
            issue_number,
            &request_id,
            &operation,
            &target,
            &risk_level,
            &reason,
            timeout_secs,
        )
        .await
        {
            tracing::warn!("[BoardAsk] issue NB-{issue_number} 审批注记投递失败（不重试）：{e}");
        }
    });
}

/// 注记投递本体：找在线 coordinator（≠本节点）→ board.comment.post 信封
/// → nb_bus RPC。master 额度三闸拒绝 / RPC 失败都算投递失败（诚实 Err）。
#[cfg(all(feature = "security", feature = "cluster"))]
async fn post_board_ask_notice(
    cluster: Arc<nemesis_cluster::cluster::Cluster>,
    self_node_id: &str,
    issue_number: i64,
    request_id: &str,
    operation: &str,
    target: &str,
    risk_level: &str,
    reason: &str,
    timeout_secs: u64,
) -> Result<(), String> {
    let coordinator = cluster
        .list_nodes()
        .into_iter()
        .find(|n| {
            n.base.role == nemesis_types::cluster::NodeRole::Coordinator
                && n.base.id != self_node_id
                && n.is_online()
        })
        .map(|n| n.base.id)
        .ok_or_else(|| "no online coordinator known（注记无投递目标）".to_string())?;
    let rpc = cluster
        .rpc_client_arc()
        .ok_or_else(|| "rpc client unavailable（cluster 未启动）".to_string())?;
    let short_id: String = request_id.chars().take(8).collect();
    // 策略理由截断（防长策略刷屏；120 字符足够定位是哪条规则）。
    let reason_short: String = reason.chars().take(120).collect();
    let content = format!(
        "⚠ [审批等待] 执行中遇到需人工放行的操作（审批单 {short_id}，风险 {risk_level}）\n\
         - 操作：{operation} → {target}\n\
         - 策略理由：{reason_short}\n\
         - {timeout_secs}s 内未裁决将自动拒绝，任务可能因此失败/重派\n\
         - 处理入口：节点 {self_node_id} 的 Dashboard 审批卡（或其 approval_rules 预放行）"
    );
    let event = DiscussionEvent {
        thread_kind: "issue".to_string(),
        thread_id: issue_number,
        ..DiscussionEvent::default()
    };
    let payload = build_comment_post_envelope(self_node_id, &event, &content);
    let body = send_nb_bus(&rpc, self_node_id, &coordinator, payload).await?;
    if body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        tracing::info!(
            "[BoardAsk] issue NB-{issue_number} 审批注记已投递（request {short_id}，{operation}）"
        );
        Ok(())
    } else {
        // error 位是对象 {code, message}（envelope.rs 单一真相）——as_str()
        // 对对象恒 None，拒绝原因会恒显 "unknown"（诊断信息丢失）。与
        // post_discussion_reply 同款 pointer 解析。
        let code = body
            .pointer("/error/code")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let msg = body
            .pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        Err(format!("master 拒绝注记（额度/校验）：{code} {msg}"))
    }
}

#[cfg(test)]
mod tests;
