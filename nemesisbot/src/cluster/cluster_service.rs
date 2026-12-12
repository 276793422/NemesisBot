//! Cluster service adapter for dynamic start/stop lifecycle management.
//!
//! Mirrors `AgentLoopServiceAdapter` — wraps the cluster module's components
//! (discovery, RPC, cluster agent) into a `LifecycleService` that can be
//! started and stopped at runtime without restarting the gateway.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nemesis_cluster::cluster::Cluster;
use nemesis_cluster::cluster_task::{ClusterTaskList, ClusterWorkQueue};
use nemesis_services::LifecycleService;

use crate::agent_factory::SharedResources;

// ---------------------------------------------------------------------------
// ClusterServiceState — mutable state protected by Mutex
// ---------------------------------------------------------------------------

struct ClusterServiceState {
    running: bool,
    agent_handle: Option<tokio::task::JoinHandle<()>>,
}

// ---------------------------------------------------------------------------
// ClusterServiceAdapter
// ---------------------------------------------------------------------------

/// Adapter that manages the cluster module's lifecycle.
///
/// On `start()`: starts cluster internals (RPC server, discovery), spawns
/// cluster agent loop, enables ClusterRpcTool.
///
/// On `stop()`: disables ClusterRpcTool, sends shutdown signal to agent loop,
/// stops cluster internals (RPC server, discovery, recovery/sync loops).
pub struct ClusterServiceAdapter {
    state: std::sync::Mutex<ClusterServiceState>,
    cluster: Arc<Cluster>,
    shared: Arc<SharedResources>,
    rt: tokio::runtime::Handle,
    #[allow(dead_code)]
    home: std::path::PathBuf,
    cluster_task_list: Arc<ClusterTaskList>,
    cluster_work_queue: Arc<ClusterWorkQueue>,
    // 收口：work-queue 路径的回调结果持久化（回调失败 →
    // set_result 落盘真结果；成功 → delete 清占位）。与 gateway 传给
    // peer_chat_handler 的是同一份 adapter（同一 result_store 真相源）。
    result_persister: Arc<dyn nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister>,
    // Swarm：看板讨论事件入站箱（BUG-20261118 统一 handler 后全员装配
    // ——worker 收唤醒、coordinator 同样可被点名参与）。每次 start 换入
    // 新管道（stop/start 周期安全）。
    discussion_inbox: Option<Arc<crate::cluster::cluster_agent::DiscussionInbox>>,
    // 回帖投递失败 → 本地注记回调（B.3 失败可见；None = board 裁剪 /
    // board_store 缺席）。
    reply_failure_note: Option<crate::cluster::cluster_agent::ReplyFailureNote>,
    shutdown_tx: tokio::sync::broadcast::Sender<()>,
    /// 发件箱（BUG-20261114-019）：terminal 停机链经
    /// [`Self::stop_push_loop`] 收口推送循环——spawn 点句柄已丢弃，
    /// 本槽是全进程唯一终止通路。board+cluster 裁剪组合下恒 None
    /// （无 outbox = 无推送循环 = 无可停）。
    transfer_outbox: Option<Arc<nemesis_cluster::outbox::TransferOutbox>>,
}

impl ClusterServiceAdapter {
    /// Create a new adapter with references to shared resources.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cluster: Arc<Cluster>,
        shared: Arc<SharedResources>,
        rt: tokio::runtime::Handle,
        home: std::path::PathBuf,
        cluster_task_list: Arc<ClusterTaskList>,
        cluster_work_queue: Arc<ClusterWorkQueue>,
        result_persister: Arc<dyn nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister>,
        discussion_inbox: Option<Arc<crate::cluster::cluster_agent::DiscussionInbox>>,
        reply_failure_note: Option<crate::cluster::cluster_agent::ReplyFailureNote>,
        transfer_outbox: Option<Arc<nemesis_cluster::outbox::TransferOutbox>>,
    ) -> Self {
        let (shutdown_tx, _) = tokio::sync::broadcast::channel(1);
        Self {
            state: std::sync::Mutex::new(ClusterServiceState {
                running: false,
                agent_handle: None,
            }),
            cluster,
            shared,
            rt,
            home,
            cluster_task_list,
            cluster_work_queue,
            result_persister,
            discussion_inbox,
            reply_failure_note,
            shutdown_tx,
            transfer_outbox,
        }
    }

    /// Check if the cluster service is running.
    #[allow(dead_code)]
    pub fn is_running(&self) -> bool {
        self.state.lock().unwrap().running
    }

    /// Get a reference to the cluster.
    #[allow(dead_code)]
    pub fn cluster(&self) -> &Arc<Cluster> {
        &self.cluster
    }

    /// 终态停机收口：取消发件箱推送循环（BUG-20261114-019）。
    ///
    /// **仅 gateway terminal 停机链（runtime.rs 收尾块）消费**——
    /// [`Self::stop`]（LifecycleService）是动态语义（tray/Dashboard
    /// start/stop 周期），不得触达：push loop 是进程生命周期常驻，
    /// 杀掉后无人重新 spawn，动态禁用→重启会永久失去推送能力。
    /// 空槽（board/cluster 裁剪组合）= 无循环 = 幂等 no-op。
    #[cfg(feature = "cluster")]
    pub fn stop_push_loop(&self) {
        if let Some(ref outbox) = self.transfer_outbox {
            outbox.stop_push_loop();
        }
    }

    /// Perform first-time cluster agent startup (called once from gateway.rs).
    ///
    /// Gateway already handles cluster.start(), rpc_server.start(), start_discovery().
    /// This method only: restores tasks from disk, spawns agent loop, sets enabled flag.
    /// Returns the agent handle for the caller to track.
    pub fn first_start(&self) -> Result<(), String> {
        // Task recovery from disk (crash recovery)
        if let Err(e) = self.cluster_task_list.restore_from_disk() {
            tracing::warn!("[ClusterAdapter] Failed to restore tasks from disk: {}", e);
        }
        let recovered = self.cluster_task_list.recover_task_ids();
        // 恢复重提改背压提交（2026-11-14 审查发现 A 根修）：旧实现
        // try_send 硬塞，队列容量（64）< 恢复任务数时第 65 个起只 warn
        // ——任务在 task list 是 Pending、队列里没有、无人重提，悬空到
        // 下次重启（192 父单 campaign 重启 worker 必触发）。现 spawn 补
        // 位任务用 async send（容量满自动等消费者腾位）——零丢失、顺序
        // 保持（recover_task_ids 已按 created_at 排序，FIFO 执行顺序跨
        // 重启延续）。受理路径保持 try_send 快速拒单语义不变（拒单有
        // 回滚 + error ACK 出口）。
        if !recovered.is_empty() {
            tracing::info!(
                count = recovered.len(),
                "[ClusterAdapter] Recovered {} tasks (backpressure re-submit)",
                recovered.len()
            );
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let work_queue = self.cluster_work_queue.clone();
                handle.spawn(async move {
                    for task_id in recovered {
                        if let Err(e) = work_queue.submit_backpressure(task_id).await {
                            // receiver 掉线 = 队列本体已 drop（停机窗口）——
                            // 剩余任务放弃（任务表持久化仍在，下次启动恢复）。
                            tracing::warn!(
                                error = %e,
                                "[ClusterAdapter] work queue closed; aborting re-submit"
                            );
                            return;
                        }
                    }
                });
            } else {
                // 无 tokio 运行时（gateway 内不会发生的兜底）：退回同步
                // 硬塞 + 失败诚实 warn（旧语义，保留该场景的可见性）。
                for task_id in recovered {
                    if let Err(e) = self.cluster_work_queue.submit(task_id.clone()) {
                        tracing::warn!(
                            task_id = %task_id,
                            error = %e,
                            "[ClusterAdapter] Failed to re-submit recovered task: {}",
                            e
                        );
                    }
                }
            }
        }

        // （集群韧性 goal）：rpc_cache/results 7 天 TTL 清扫 +
        // 磁盘结果回载（A 崩溃前本地完成的任务结果，轮询恢复时可直接命中）。
        // 返回值 (清扫数, 回载数) 由 helper 内部日志承载，此处无需消费。
        let _ = sweep_and_reload_stale_results(self.cluster.result_store());

        // （BUG-20261129-025）：运行期每日午夜 TTL 清扫——启动清扫是
        // results/ 唯一清扫点的缺口收口（长跑实例未消费结果文件运行期
        // 只增不减，直到下次重启）。
        spawn_results_midnight_sweeper(Arc::clone(&self.cluster));

        // （A 侧重启恢复链路）：把磁盘上未删除的续行快照重新登记进
        // TaskManager（Pending + peer_id），让恢复轮询（poll_stale_pending_tasks）
        // 能向 B 查询结果并回灌 bus → AgentLoop 拦截 cluster_continuation 完成
        // 回复。continuation 数据本体已由 agent_factory 的
        // ContinuationManager::with_disk_store 回载进内存，这里只补任务登记。
        {
            let workspace = self.cluster.workspace().clone();
            let cont_store = nemesis_agent::ContinuationStore::new(&workspace);
            let mut restored = 0usize;
            for task_id in cont_store.list_pending() {
                if self.cluster.task_manager().get_task(&task_id).is_some() {
                    continue; // 已登记，防重复提交
                }
                let snapshot = match cont_store.load(&task_id) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(
                            task_id = %task_id,
                            "[ClusterAdapter] Failed to load continuation snapshot: {}",
                            e
                        );
                        continue;
                    }
                };
                if snapshot.peer_id.is_empty() {
                    // 旧格式快照无 peer_id，无法向 B 发起查询；留给 TTL 清扫。
                    continue;
                }
                let task = nemesis_types::cluster::Task {
                    id: task_id.clone(),
                    status: nemesis_types::cluster::TaskStatus::Pending,
                    action: "peer_chat".to_string(),
                    peer_id: snapshot.peer_id,
                    payload: serde_json::json!({}),
                    result: None,
                    original_channel: snapshot.channel,
                    original_chat_id: snapshot.chat_id,
                    created_at: snapshot.created_at,
                    completed_at: None,
                };
                if let Err(e) = self.cluster.task_manager().submit(task) {
                    tracing::warn!(
                        task_id = %task_id,
                        "[ClusterAdapter] Failed to re-register pending continuation: {}",
                        e
                    );
                    continue;
                }
                restored += 1;
            }
            if restored > 0 {
                tracing::info!(
                    count = restored,
                    "[ClusterAdapter] Re-registered {} pending cluster tasks from continuation snapshots",
                    restored
                );
            }
        }

        // Build and spawn cluster agent loop
        let rpc_client = self.cluster.rpc_client_arc();
        let cluster_arc = self.cluster.clone();
        let result_persister = self.result_persister.clone();
        let reply_failure_note = self.reply_failure_note.clone();
        // 讨论通道：每次 start 造新管道换入 inbox（stop/start 周期安全）。
        let discussion_rx = match &self.discussion_inbox {
            Some(inbox) => {
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                inbox.set_sender(tx);
                Some(rx)
            }
            None => None,
        };
        let self_node_id = self.cluster.node_id().to_string();
        let handle = match crate::agent_factory::build_cluster_agent_loop(&self.shared, cluster_arc)
        {
            Ok((cluster_agent, cluster_config, cluster_observer)) => {
                let shutdown_rx = self.shutdown_tx.subscribe();
                let work_queue = self.cluster_work_queue.clone();
                let task_list = self.cluster_task_list.clone();
                let handle = tokio::spawn(async move {
                    crate::cluster::cluster_agent::cluster_agent_loop(
                        cluster_agent,
                        cluster_config,
                        work_queue,
                        task_list,
                        rpc_client,
                        cluster_observer,
                        Some(result_persister),
                        discussion_rx,
                        self_node_id,
                        reply_failure_note,
                        shutdown_rx,
                    )
                    .await;
                });
                tracing::info!("[ClusterAdapter] Agent event loop spawned");
                Some(handle)
            }
            Err(e) => {
                // ASM-08 复核：装配自检失败必须 loud——此前
                // `running=true` 但 `agent_handle=None` 是谎报（适配器自称
                // 在跑、B 端没有 agent loop、任务永久排队）。运行时故障
                // （端口占用等）维持降级不炸 gateway。chain 遍历防中间
                // context 包裹截断标记。
                let is_asm08 = e.chain().any(|c| c.to_string().contains("ASM-08"));
                if is_asm08 {
                    return Err(format!("[ClusterAdapter] {e:#}"));
                }
                tracing::warn!("[ClusterAdapter] Failed to build cluster agent: {}", e);
                None
            }
        };

        self.state.lock().unwrap().agent_handle = handle;
        self.state.lock().unwrap().running = true;

        if let Some(ref enabled) = *self.shared.cluster_rpc_enabled.read() {
            enabled.store(true, Ordering::Relaxed);
        }

        tracing::info!("[ClusterAdapter] First start completed");
        Ok(())
    }
}

impl LifecycleService for ClusterServiceAdapter {
    fn is_running(&self) -> bool {
        self.state.lock().unwrap().running
    }

    fn start(&self) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if state.running {
            tracing::info!("[ClusterAdapter] start: already running, skipping");
            return Ok(());
        }

        let handle = tokio::task::block_in_place(|| {
            self.rt.block_on(start_cluster_components(
                &self.cluster,
                &self.shared,
                &self.cluster_task_list,
                &self.cluster_work_queue,
                &self.result_persister,
                self.discussion_inbox.as_ref(),
                self.reply_failure_note.clone(),
                self.shutdown_tx.clone(),
            ))
        })?;

        state.agent_handle = handle;
        state.running = true;

        if let Some(ref enabled) = *self.shared.cluster_rpc_enabled.read() {
            enabled.store(true, Ordering::Relaxed);
            tracing::info!("[ClusterAdapter] ClusterRpcTool enabled=true");
        }

        tracing::info!("[ClusterAdapter] Cluster started");
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if !state.running {
            tracing::info!("[ClusterAdapter] stop: already stopped, skipping");
            return Ok(());
        }

        // 1. Disable ClusterRpcTool FIRST — prevent new RPC calls during shutdown window.
        if let Some(ref enabled) = *self.shared.cluster_rpc_enabled.read() {
            enabled.store(false, Ordering::Relaxed);
            tracing::info!("[ClusterAdapter] ClusterRpcTool enabled=false");
        }

        // 2. Send shutdown signal to cluster agent loop (graceful: finish current task then exit)
        let _ = self.shutdown_tx.send(());

        // 3. Stop cluster internals: RPC server → discovery → recovery/sync loops
        self.cluster.stop();

        // 4. Abort agent handle (safety net — agent should have exited from shutdown signal)
        if let Some(handle) = state.agent_handle.take() {
            handle.abort();
            tracing::info!("[ClusterAdapter] Cluster agent task aborted");
        }

        state.running = false;
        tracing::info!("[ClusterAdapter] Cluster stopped");
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// rpc_cache/results TTL sweep + disk reload
// ---------------------------------------------------------------------------

/// （集群韧性 goal；提为自由函数以便链路测试）：
/// rpc_cache/results 7 天 TTL 清扫 + 磁盘结果回载（A 崩溃前本地完成的任务
/// 结果，轮询恢复时可直接命中）。返回 (清扫数, 回载数)。
///
/// 清扫判据是文件内 JSON 的 `stored_at`（RFC3339）；解析失败 fail-open 保留。
fn sweep_and_reload_stale_results(
    result_store: &nemesis_cluster::task_result_store::TaskResultStore,
) -> (usize, usize) {
    let swept = result_store.sweep_older_than(nemesis_cluster::task_result_store::RESULT_TTL);
    if swept > 0 {
        tracing::info!(
            count = swept,
            "[ClusterAdapter] Swept {} stale rpc_cache result files",
            swept
        );
    }
    let loaded = result_store.load_from_disk();
    if loaded > 0 {
        tracing::info!(
            count = loaded,
            "[ClusterAdapter] Loaded {} task results from disk",
            loaded
        );
    }
    (swept, loaded)
}

/// rpc_cache/results 运行期每日午夜 TTL 清扫（BUG-20261129-025）。
///
/// [`sweep_and_reload_stale_results`]（first_start 启动清扫）此前是
/// `rpc_cache/results/` 的唯一清扫点——长跑实例上未消费的结果文件
/// （confirm 送达失败 / 任务无人认领 / 崩溃恢复回载后未 confirm）在运行期
/// 只增不减，直到下次重启才被启动清扫收敛，与同仓库其他磁盘积攒面全有
/// 周期清扫的惯例脱节（continuation 快照每日本地午夜
/// `spawn_rpc_cache_cleanup` / workflow 每日 / logs 6h / transfer 30s）。
///
/// 形态对齐同族先例：进程级 once-guard（防 first_start 重入叠加 immortal
/// 循环）+ 每日本地午夜一拍（naive 墙钟差，令时跳变免疫）+
/// `terminal_loop_tick` 终态令牌等待点（BUG-20261114-019 家族纪律，terminal
/// 停机链取消令牌即退出）+ TTL 同源 [`nemesis_cluster::task_result_store::
/// RESULT_TTL`]。只清扫不回载（启动路径已负责磁盘→内存回载；午夜回载会把
/// 容量逐出的旧结果复活进内存，无消费价值）。TTL 判据是文件内 JSON 的
/// `stored_at`（RFC3339），解析失败 fail-open 保留（时钟偏移/格式变更不会
/// 误删新鲜数据）。
fn spawn_results_midnight_sweeper(cluster: Arc<Cluster>) {
    static RESULTS_SWEEPER_SPAWNED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if RESULTS_SWEEPER_SPAWNED.load(Ordering::SeqCst) {
        return;
    }
    // 无 tokio 运行时（first_start 的同步测试路径）：启动清扫已跑，周期
    // 清扫诚实跳过 + debug 留痕，不置闸——后续运行时内调用仍可 spawn。
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        tracing::debug!(
            "[ClusterAdapter] rpc_cache results midnight sweeper skipped: no tokio runtime"
        );
        return;
    };
    RESULTS_SWEEPER_SPAWNED.store(true, Ordering::SeqCst);
    rt.spawn(async move {
        loop {
            let sleep_secs =
                crate::agent_factory::secs_until_next_local_midnight(chrono::Local::now());
            let token = crate::commands::gateway::shutdown::terminal_cancel_token();
            if !crate::commands::gateway::shutdown::terminal_loop_tick(
                token,
                tokio::time::sleep(std::time::Duration::from_secs(sleep_secs)),
            )
            .await
            {
                tracing::info!(
                    "[ClusterAdapter] rpc_cache results midnight sweeper exited (terminal shutdown)"
                );
                break;
            }
            // BUG-20261207-001：清扫段 spawn_blocking offload——
            // sweep_older_than 逐条目韧性删除（睡眠退避）不堵 worker。
            let store = std::sync::Arc::clone(cluster.result_store());
            let swept = match tokio::task::spawn_blocking(move || sweep_stale_results_tick(&store))
                .await
            {
                Ok(n) => n,
                Err(e) => {
                    tracing::warn!(
                        "[ClusterAdapter] rpc_cache results midnight sweep join failed (skip): {e}"
                    );
                    0
                }
            };
            if swept > 0 {
                tracing::debug!(
                    "[ClusterAdapter] rpc_cache results midnight cleanup swept {} stale files",
                    swept
                );
            }
        }
    });
}

/// 午夜清扫的单拍动作（提为自由函数以便行为测试，BUG-20261129-025）：
/// `sweep_older_than(RESULT_TTL)`——TTL 同源单一真相源；**只 sweep 不
/// reload**（启动路径已负责磁盘→内存回载；午夜回载会把容量逐出的旧结果
/// 复活进内存，无消费价值）。返回清扫数。
fn sweep_stale_results_tick(
    result_store: &nemesis_cluster::task_result_store::TaskResultStore,
) -> usize {
    let swept = result_store.sweep_older_than(nemesis_cluster::task_result_store::RESULT_TTL);
    if swept > 0 {
        tracing::info!(
            count = swept,
            "[ClusterAdapter] Swept {} stale rpc_cache result files (midnight tick)",
            swept
        );
    }
    swept
}

// ---------------------------------------------------------------------------
// start_cluster_components — reusable startup function
// ---------------------------------------------------------------------------

/// Restart cluster runtime components after a stop().
///
/// This is called by `LifecycleService::start()` to restart all components
/// that were stopped by a previous `stop()` call:
/// - cluster.start() (registers local node, RPC client, recovery/sync loops)
/// - RPC server.start() (re-bind TCP listener)
/// - start_discovery() (re-start UDP broadcast/listen)
/// - spawn cluster agent loop
async fn start_cluster_components(
    cluster: &Arc<Cluster>,
    shared: &Arc<SharedResources>,
    cluster_task_list: &Arc<ClusterTaskList>,
    cluster_work_queue: &Arc<ClusterWorkQueue>,
    result_persister: &Arc<dyn nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister>,
    discussion_inbox: Option<&Arc<crate::cluster::cluster_agent::DiscussionInbox>>,
    reply_failure_note: Option<crate::cluster::cluster_agent::ReplyFailureNote>,
    shutdown_tx: tokio::sync::broadcast::Sender<()>,
) -> Result<Option<tokio::task::JoinHandle<()>>, String> {
    // 1. Start cluster (registers local node, creates RPC client, starts sync/recovery loops)
    cluster.start();
    tracing::info!("[ClusterComponents] cluster.start() done");

    // 2. Start RPC server (bind TCP listener + accept loop)
    if let Some(server) = cluster.rpc_server() {
        let server = server.clone();
        server
            .start()
            .await
            .map_err(|e| format!("RPC server start: {}", e))?;
        tracing::info!("[ClusterComponents] RPC server started");
    }

    // 3. Start UDP discovery
    cluster.start_discovery(cluster.clone());
    tracing::info!("[ClusterComponents] Discovery started");

    // 3.5 动态停启孤儿恢复：上次 stop() 的 abort 硬杀留下的 Running/
    // WaitingRemote 孤儿重置 Pending 重提队列（动态 start 不跑 first_start
    // 的 restore/recover 链——任务表是共享内存态，孤儿只在此收口；不收口
    // 则 master 重派撞 create_task_if_absent 非终态拒收，卡死到进程重启）。
    // 背压提交与 first_start 同纪律（队列满自动等消费者腾位）。
    let orphans = cluster_task_list.requeue_orphan_running();
    if !orphans.is_empty() {
        let work_queue = cluster_work_queue.clone();
        tokio::spawn(async move {
            for task_id in orphans {
                if let Err(e) = work_queue.submit_backpressure(task_id).await {
                    tracing::warn!(
                        error = %e,
                        "[ClusterComponents] work queue closed; aborting orphan re-queue"
                    );
                    return;
                }
            }
        });
    }

    // 4. Build cluster agent loop and spawn
    let rpc_client = cluster.rpc_client_arc();
    let cluster_arc = cluster.clone();
    // 讨论通道：每次 start 造新管道换入 inbox（stop/start 周期安全）。
    let discussion_rx = match discussion_inbox {
        Some(inbox) => {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            inbox.set_sender(tx);
            Some(rx)
        }
        None => None,
    };
    let self_node_id = cluster.node_id().to_string();
    match crate::agent_factory::build_cluster_agent_loop(shared, cluster_arc) {
        Ok((cluster_agent, cluster_config, cluster_observer)) => {
            let shutdown_rx = shutdown_tx.subscribe();
            let work_queue = cluster_work_queue.clone();
            let task_list = cluster_task_list.clone();
            let result_persister = result_persister.clone();
            let handle = tokio::spawn(async move {
                crate::cluster::cluster_agent::cluster_agent_loop(
                    cluster_agent,
                    cluster_config,
                    work_queue,
                    task_list,
                    rpc_client,
                    cluster_observer,
                    Some(result_persister),
                    discussion_rx,
                    self_node_id,
                    reply_failure_note,
                    shutdown_rx,
                )
                .await;
            });
            tracing::info!("[ClusterComponents] Agent event loop spawned");
            Ok(Some(handle))
        }
        Err(e) => {
            // ASM-08 复核：装配自检失败经 `?` 传播给调用方
            // （LifecycleService::start 的 Result 通道），不再吞成 Ok(None)。
            // 运行时故障维持降级。
            if e.chain().any(|c| c.to_string().contains("ASM-08")) {
                return Err(format!("[ClusterComponents] {e:#}"));
            }
            tracing::warn!("[ClusterComponents] Failed to build cluster agent: {}", e);
            Ok(None)
        }
    }
}

/// master 重启后从看板在途派发行重建 TaskManager Pending。
///
/// 根因：TaskManager 纯内存，重启即空；board 派发无续行快照（只救 chat
/// 任务）→ 恢复轮询对 board 在途单失明，worker 落盘的真实结果无人查询
/// （7 天 TTL 蒸发）+ 派发超时 sweep 按「超时无回报」误标（实际可能已完成）。
///
/// 重建后恢复轮询自然接管查询；查回结果经恢复交付回调写回看板。
///
/// 身份兜底（双身份教训）：新派发行 worker_id 已是 real id（写前
/// canonical 归一）；存量行可能是 peer 名——`canonical_peer_id` 先按 id 查
/// registry、再按 name 扫描，两形态通吃；解析失败（对端不在 registry，如
/// 只靠 UDP 发现且尚未 announce 的节点）→ 跳过 + WARN，留给既有超时 sweep
/// 路径诚实收口。
///
/// 超安全网的行不登记（恢复轮询首 tick 就会判安全网失败）——留给派发超时
/// sweep 走既有收口，避免已知死任务的查询噪音。返回重建条数（日志承载
/// 其余计数）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub fn rebuild_pending_from_board_dispatches(
    cluster: &Cluster,
    board_store: &Option<std::sync::Arc<nemesis_board::BoardStore>>,
) -> usize {
    let Some(store) = board_store.as_ref() else {
        return 0;
    };
    let active = match store.list_active_dispatches() {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("[ClusterAdapter] CD4 board 在途派发行读取失败：{e}");
            return 0;
        }
    };
    if active.is_empty() {
        return 0;
    }

    // 安全网与恢复轮询同源（Cluster::start 推导并写入 pending_timeout）。
    let safety_net = cluster.task_manager().pending_timeout();
    let now = chrono::Local::now();
    let mut rebuilt = 0usize;
    let mut skipped_unresolvable = 0usize;
    let mut skipped_expired = 0usize;

    for record in active {
        if cluster.task_manager().get_task(&record.task_id).is_some() {
            continue; // 已登记（续行重建同 id / 重复调用幂等）
        }
        // dispatched_at 是 unix 秒（BoardStore::now = Utc timestamp）。
        let dispatched_at = match chrono::DateTime::from_timestamp(record.dispatched_at, 0) {
            Some(dt) => dt.with_timezone(&chrono::Local),
            None => continue,
        };
        let age = now - dispatched_at;
        if age > safety_net {
            skipped_expired += 1;
            continue;
        }
        let peer_id = match cluster.canonical_peer_id(&record.worker_id) {
            Some(id) => id,
            None => {
                skipped_unresolvable += 1;
                tracing::warn!(
                    task_id = %record.task_id,
                    worker_id = %record.worker_id,
                    "[ClusterAdapter] CD4 派发行 worker 身份无法解析（registry 无此节点），跳过重建"
                );
                continue;
            }
        };
        let task = nemesis_types::cluster::Task {
            id: record.task_id.clone(),
            status: nemesis_types::cluster::TaskStatus::Pending,
            action: "peer_chat".to_string(),
            peer_id,
            payload: serde_json::json!({}),
            result: None,
            original_channel: String::new(),
            original_chat_id: String::new(),
            created_at: dispatched_at.to_rfc3339(),
            completed_at: None,
        };
        if cluster.task_manager().submit(task).is_ok() {
            rebuilt += 1;
        }
    }

    if rebuilt > 0 || skipped_unresolvable > 0 || skipped_expired > 0 {
        tracing::info!(
            rebuilt,
            skipped_unresolvable,
            skipped_expired,
            "[ClusterAdapter] CD4 看板在途派发重建完成（查回结果经恢复交付回调写回看板）"
        );
    }
    rebuilt
}

#[cfg(test)]
mod tests;
