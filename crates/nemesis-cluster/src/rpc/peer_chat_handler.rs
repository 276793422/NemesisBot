//! Peer chat handler - processes incoming peer_chat RPC requests.
//!
//! Handles the B-side of a peer_chat: receives the message, enqueues it to
//! the cluster agent's work queue, and the cluster agent processes it
//! asynchronously with full tool execution capability.
//!
//! Key behaviour:
//! - Immediately returns an ACK to the caller (non-blocking)
//! - Creates a ClusterTask and submits to the work queue
//! - The cluster agent loop picks up the task, runs it through AgentLoop
//! - Results are sent back via callback to the originating node

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::cluster_task::{ClusterTask, ClusterTaskList, ClusterWorkQueue, TaskSource, TaskStatus};
use crate::roaming::mandate::now_unix;
use crate::rpc::client::RpcClient;

/// Default LLM request timeout (2 hours).
/// This is the maximum time to wait for a single LLM API request to respond.
/// Configurable via `llm_timeout_secs` in config.cluster.json.
pub const DEFAULT_LLM_TIMEOUT: Duration = Duration::from_secs(2 * 3600);

/// `config.cluster.json` 的 `llm_timeout_secs` → B 端 LLM 等待超时
/// （集群完备性加固单一权威定义；此前 gateway 内联 0→24h、
/// 本 handler 默认 2h、文档写「0=不限」三方不一致）。
///
/// 语义以文档为准：**0 = 不限**（`Duration::MAX`，tokio timeout 永不触发）；
/// `>0` 原样透传。注意 A 端 stale 安全网（`Cluster::stale_task_safety_net`）
/// 仍按 0→2h 推导并有 24h 下限——安全网必须有界，不能跟着「不限」走。
pub fn llm_timeout_from_config_secs(secs: u64) -> Duration {
    if secs == 0 {
        Duration::MAX
    } else {
        Duration::from_secs(secs)
    }
}

/// Maximum callback retry attempts.
const MAX_CALLBACK_RETRIES: usize = 3;

/// Callback backoff base (multiplied by attempt number).
const CALLBACK_BACKOFF_SECS: u64 = 5;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Peer chat request payload (decoded from the RPC action payload).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerChatRequest {
    /// The type of peer chat (chat, request, task, query).
    /// Serialized as "type" in JSON to match Go's field name.
    #[serde(default = "default_request_type", rename = "type")]
    pub request_type: String,
    /// The message content to process.
    pub content: String,
    /// Additional context (chat_id, sender_id, etc.).
    #[serde(default)]
    pub context: serde_json::Value,
}

fn default_request_type() -> String {
    "request".into()
}

/// Immediate acknowledgment for a peer_chat request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerChatAck {
    /// Whether the request was accepted.
    pub status: String,
    /// Task ID for tracking the async processing.
    pub task_id: String,
    /// b：拒单原因（status=error 时给 A 端失败漏斗可读文案——board
    /// 派发侧把它带进 ⛔ 系统评论；None / 缺键 = 旧形态 wire 兼容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 判定 peer_chat 的 RPC 响应载荷是否为 B 端拒单（BUG-1）。
///
/// B 端工作队列满等场景同步返回 `{status:"error"}` ACK——传输层成功、
/// 载荷层拒单。A 端调用方（board 派发 / 评审取证 / Dashboard 手动
/// peer_chat）必须检查本形态并按送达失败收尾，否则任务悬挂等一个
/// 永不会来的回调（看板层吊到 dispatch_timeout sweep，Dashboard 吊到
/// stale 安全网）。ACK JSON 位于 `RPCResponse.result`（server 把 handler
/// 返回值经 `WireMessage::new_response` 包进 result 字段）。
pub fn peer_chat_ack_rejected(result: Option<&serde_json::Value>) -> bool {
    result
        .and_then(|v| v.get("status"))
        .and_then(|s| s.as_str())
        .is_some_and(|s| s == "error")
}

/// Result of the peer chat callback.
#[derive(Debug, Clone)]
pub struct PeerChatResult {
    pub task_id: String,
    pub status: String,
    pub response: String,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// LLM channel interface (decoupled from channels module)
// ---------------------------------------------------------------------------

/// Interface for sending a message through the local LLM pipeline.
/// Implemented by whatever provides the RPC channel in the production system.
pub trait LlmChannel: Send + Sync {
    /// Submit a message for LLM processing. Returns a receiver for the response.
    fn submit(
        &self,
        session_key: &str,
        content: &str,
        correlation_id: &str,
    ) -> Result<oneshot::Receiver<String>, String>;
}

// ---------------------------------------------------------------------------
// Task result persistence interface (B-side)
// ---------------------------------------------------------------------------

/// Interface for persisting task results when callback fails.
pub trait TaskResultPersister: Send + Sync {
    /// Mark a task as running.
    fn set_running(&self, task_id: &str, source_node: &str);
    /// Store the final result.
    fn set_result(
        &self,
        task_id: &str,
        status: &str,
        response: &str,
        error: &str,
        source_node: &str,
    ) -> Result<(), String>;
    /// Delete a task result (after successful callback).
    fn delete(&self, task_id: &str) -> Result<(), String>;
    /// 任务到达终态钩子（看板项目档案 goal；默认 no-op 兼容既有
    /// 实现与测试 fake）。无论回调成功/失败、无论 legacy/work-queue 路径，
    /// 任务终结时都会被调用——gateway 侧适配器在此触发执行档案入队
    /// （TransferOutbox::enqueue）。
    fn on_task_terminal(&self, _task_id: &str, _source_node_id: &str) {}
}

/// 任务接收钩子（看板项目档案 goal worker 侧档案工作副本）。work-queue
/// 路径在 `handle()` 收到任务时调用：payload 带 `_baseline_commit`（档案
/// 管线派发）= 解包基线工作副本并返回 prompt 工作目录段（追加进任务
/// content）；`None` = 非档案任务，既有行为零改动。
pub trait TaskReceiveHook: Send + Sync {
    fn on_task_received(&self, task_id: &str, payload: &serde_json::Value) -> Option<String>;
}

// ---------------------------------------------------------------------------
// PeerChatHandler
// ---------------------------------------------------------------------------

/// Handler for peer_chat actions on the receiving (B) side.
///
/// The handler is created once and reused for multiple requests.
/// It enqueues tasks to the cluster agent's work queue for full AgentLoop processing.
pub struct PeerChatHandler {
    node_id: String,
    timeout: Duration,
    llm_channel: Option<Arc<dyn LlmChannel>>,
    rpc_client: Option<Arc<RpcClient>>,
    result_persister: Option<Arc<dyn TaskResultPersister>>,
    ///  任务接收钩子（档案工作副本；None = 无档案语义）。
    task_receive_hook: Option<Arc<dyn TaskReceiveHook>>,
    /// Cluster agent work queue (preferred over llm_channel).
    cluster_task_list: Option<Arc<ClusterTaskList>>,
    cluster_work_queue: Option<Arc<ClusterWorkQueue>>,
    /// b：mandate 校验策略（workspace + posture；gateway 装配期注入）。
    /// `None` = 未装配 = 全放行（旧节点/旧装配兼容——mandate 缺失即旧行为，
    /// 在场即验需要 workspace 钉存钥面在场才有意义）。
    mandate_policy: Option<crate::roaming::mandate::MandatePolicy>,
    /// Track active async tasks for graceful shutdown.
    active_tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl PeerChatHandler {
    /// Create a new peer chat handler with the default 2-hour LLM timeout
    /// ([`DEFAULT_LLM_TIMEOUT`]；可经 config.cluster.json 的 `llm_timeout_secs`
    /// 覆盖，0 = 不设超时。修正：旧注释"59-minute"是错的，59 分钟是
    /// RPC Client 的 ACK 等待上限，与 B 端 LLM 处理超时是两回事）。
    pub fn new(node_id: String) -> Self {
        Self {
            node_id,
            timeout: DEFAULT_LLM_TIMEOUT,
            llm_channel: None,
            rpc_client: None,
            result_persister: None,
            task_receive_hook: None,
            cluster_task_list: None,
            cluster_work_queue: None,
            mandate_policy: None,
            active_tasks: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Create a handler with a custom timeout.
    pub fn with_timeout(node_id: String, timeout: Duration) -> Self {
        Self {
            timeout,
            task_receive_hook: None,
            ..Self::new(node_id)
        }
    }

    /// Set the LLM channel (legacy, used when cluster queue is not available).
    pub fn set_llm_channel(&mut self, channel: Arc<dyn LlmChannel>) {
        self.llm_channel = Some(channel);
    }

    /// Set the cluster agent work queue (preferred over LLM channel).
    pub fn set_cluster_queue(
        &mut self,
        task_list: Arc<ClusterTaskList>,
        work_queue: Arc<ClusterWorkQueue>,
    ) {
        self.cluster_task_list = Some(task_list);
        self.cluster_work_queue = Some(work_queue);
    }

    /// Set the RPC client for callbacks.
    pub fn set_rpc_client(&mut self, client: Arc<RpcClient>) {
        self.rpc_client = Some(client);
    }

    /// Set the task result persister.
    pub fn set_result_persister(&mut self, persister: Arc<dyn TaskResultPersister>) {
        self.result_persister = Some(persister);
    }

    /// Set the task receive hook（档案工作副本；gateway 装配期一次）。
    pub fn set_task_receive_hook(&mut self, hook: Arc<dyn TaskReceiveHook>) {
        self.task_receive_hook = Some(hook);
    }

    /// b：注入 mandate 校验策略（workspace 钉存钥面 + posture）。
    pub fn set_mandate_policy(&mut self, policy: crate::roaming::mandate::MandatePolicy) {
        self.mandate_policy = Some(policy);
    }

    /// Set the LLM request timeout（`Duration::MAX` = 不限，
    /// 经 [`llm_timeout_from_config_secs`] 从 config 换算）。
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Return the configured timeout.
    pub fn timeout_secs(&self) -> u64 {
        self.timeout.as_secs()
    }

    /// Return the node ID.
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    // -- Main entry point -----------------------------------------------------

    /// Handle an incoming peer_chat request.
    ///
    /// Validates the payload, extracts task/source info, returns an immediate
    /// ACK, and spawns an async task for LLM processing.
    pub fn handle(&self, payload: serde_json::Value, rpc_meta: Option<RpcMeta>) -> PeerChatAck {
        // 1. Parse payload
        let req: PeerChatRequest = match serde_json::from_value(payload.clone()) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "[PeerChat] Invalid peer_chat payload");
                return PeerChatAck {
                    status: "error".into(),
                    task_id: String::new(),
                    error: Some(format!("载荷解析失败: {e}")),
                };
            }
        };

        // 2. Validate
        if req.content.is_empty() {
            tracing::error!("[PeerChat] Missing content in peer_chat request");
            return PeerChatAck {
                status: "error".into(),
                task_id: String::new(),
                error: Some("missing content".into()),
            };
        }

        // 3. Extract task_id
        let task_id = payload
            .get("task_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let task_id = if task_id.is_empty() {
            format!("auto-{}", Uuid::new_v4())
        } else {
            task_id
        };

        // 4. Extract source info.
        //
        // `source_node_id` is taken from `rpc_meta.from` (injected by the RPC server
        // from the wire message's `from` field — authoritative source of the sender's
        // node ID). The `_source` payload field is preserved untouched for downstream
        // consumers (chat_id, channel, etc.).
        //
        // `chat_id` is taken from `_source.chat_id` (filled by the originating node).
        // Falls back to "default" when missing — all such requests share a single
        // session, which is acceptable degradation for legacy/non-dashboard paths.
        let source_info = payload.get("_source").cloned();
        let source_node_id = rpc_meta
            .as_ref()
            .and_then(|m| m.from.as_deref())
            .unwrap_or("")
            .to_string();
        let chat_id = source_info
            .as_ref()
            .and_then(|s| s.get("chat_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("default")
            .to_string();

        // 4.5 -b mandate 前置闸（四道校验：吊销/钉存/签名+绑定+时限；
        // 拒绝 = status:error ACK，任务不进 set_running/不入队——B 端零
        // 副作用，A 端既有失败漏斗收口）。拒绝文案带 `mandate 拒绝:` 前缀
        // 经 ack.error 透传（board 派发侧系统评论 / chat 派发侧错误直达）。
        let mandate_enforcement = match self.mandate_policy.as_ref() {
            Some(policy) => match policy.check(&source_node_id, &payload, &task_id, now_unix()) {
                Ok(enf) => enf,
                Err(v) => {
                    tracing::warn!(
                        task_id = %task_id,
                        source_node = %source_node_id,
                        violation = %v,
                        "[PeerChat] mandate 校验拒绝"
                    );
                    return PeerChatAck {
                        status: "error".into(),
                        task_id,
                        error: Some(v.to_string()),
                    };
                }
            },
            // 策略未装配 = verify 同语义放行（旧装配兼容；带 mandate 的
            // 载荷不验——验收面没有 workspace 钉存钥就无从验起，宁放行
            // 不误伤，与「缺失=旧行为」同方向）。
            None => None,
        };

        // 4.7 重复投递闸（BUG-20261114-024，防重复执行防线的 B 端入口块）：
        // 同 task_id 在途（Pending/Running/WaitingRemote）时再收，原先会
        // 静默覆盖在途任务条目（create_task=insert）+ 二次入队 → 同一任务
        // 双执行（双 LLM 成本、双回调）。链路其余各层都有防线：传输层
        // ResponseLost 帧写出后失败一律不重发（duplicate-execution guard）、
        // A 端 settle_task 幂等（重复回调不重复续行）、派发重试每次生成
        // 新 task_id——本闸把「B 端入口收到重复 id」从静默双执行变成显式
        // error ACK（A 端 sweep 按拒单收口后换新 id 重派，无死循环）。
        // 位置在 mandate 之后、set_running 之前：拒绝 = 零副作用，与 4.5
        // 同纪律。终态残留条目（complete_task 即移除，正常不存在）不拦——
        // 宁可放行不可误伤合法新任务。
        if let Some(task_list) = self.cluster_task_list.as_ref()
            && let Some(existing) = task_list.get_task(&task_id)
            && matches!(
                existing.status,
                TaskStatus::Pending | TaskStatus::Running | TaskStatus::WaitingRemote
            )
        {
            tracing::warn!(
                task_id = %task_id,
                source_node = %source_node_id,
                existing_status = %existing.status,
                "[PeerChat] 重复投递拒绝：task_id 已在途（防重复执行闸）"
            );
            return PeerChatAck {
                status: "error".into(),
                error: Some(format!(
                    "duplicate task_id: {task_id} 仍在排队/执行中（防重复执行闸），请换新 task_id 重试"
                )),
                task_id,
            };
        }

        // 5. Mark running in result persister
        if !source_node_id.is_empty()
            && let Some(ref persister) = self.result_persister
        {
            persister.set_running(&task_id, &source_node_id);
        }

        // 6. Determine session key suffix.
        //
        // The session_key (used for LLM conversation isolation) combines source_node_id
        // and chat_id with `/` as separator (not `:`, since chat_id like "web:abc123"
        // already contains colons and would muddy log readability).
        //
        // Isolation granularity:
        //   - Different source nodes → different sessions
        //   - Same node, different dashboard conversations → different sessions
        //   - Same node + same chat_id (multi-turn) → same session (intended)
        //
        // When source_node_id is empty (rpc_meta.from absent), fall back to chat_id
        // alone. When chat_id is also missing, it's already "default" from step 4.
        // BUG-20261204-045：node 段（空 from 分支 = chat 段）先经组件编码——
        // 含 `/` 的 id 不再与相邻对撞出同一会话键（跨会话串读）。
        let sender_id = if source_node_id.is_empty() {
            encode_session_component(&chat_id)
        } else {
            format!("{}/{}", encode_session_component(&source_node_id), chat_id)
        };

        // 7. Enqueue to cluster agent or fall back to legacy LLM channel
        let cluster_task_list = self.cluster_task_list.clone();
        let cluster_work_queue = self.cluster_work_queue.clone();
        if let (Some(ref task_list), Some(ref work_queue)) = (cluster_task_list, cluster_work_queue)
        {
            // /（看板项目档案 goal）：接收钩子——payload 带
            // `_baseline_commit` = 解包基线工作副本 + prompt 工作目录段。
            // legacy LLM 路径不接钩子（裸通道无文件工具，档案语义无从谈起）。
            let content = match self
                .task_receive_hook
                .as_ref()
                .and_then(|h| h.on_task_received(&task_id, &payload))
            {
                Some(appendix) => format!("{}{appendix}", req.content),
                None => req.content.clone(),
            };
            // Create a cluster task and enqueue to the work queue.
            // 集群专业职能框架：派发载荷顶层 `required_profession`
            // （board 派发端写入；旧 A 端不带该键 → None，优雅降级）。
            // 压测②（三设备）：取证任务（board 评审链的
            // board_selfcheck 取证请求）走优先通道插队——评审在 master
            // 侧挂起等待，被正式任务串行队列堵住会把评审链拖长数十分钟。
            // 触点体系 P3：试玩+红队取证（board_playtest）同款理由同通道
            // （原型里程碑单评审挂起等待机器行为闸结论）。
            let is_selfcheck = content.contains(crate::cluster_task::SELFCHECK_PROMPT_MARKER)
                || content.contains(crate::cluster_task::PLAYTEST_PROMPT_MARKER);
            let cluster_task = ClusterTask {
                task_id: task_id.clone(),
                source: TaskSource {
                    node_id: source_node_id.clone(),
                    rpc_address: String::new(), // Filled from discovery if needed.
                    session_key: format!("cluster_rpc:{}", sender_id),
                },
                status: TaskStatus::Pending,
                content,
                conversation: None,
                waiting_for_task_id: None,
                waiting_tool_call_id: None,
                callback_result: None,
                required_profession: required_profession_from_payload(&payload),
                async_usage_stash: None,
                // b：验签通过的执行面守卫投影随任务走（cluster_agent
                // set 进 AgentLoop guard 槽）；None = 无 mandate。
                mandate: mandate_enforcement,
                // a ④：派发代际号（可选键，旧 A 端不带 → None）。
                // 随任务存进 task_list，回调时原样回声给 A 端写回闸。
                dispatch_generation: payload.get("dispatch_generation").and_then(|v| v.as_i64()),
                // 无人值守自动放行旗标（可选键，旧 A 端不带 → None）。
                // true = 无人值守看板任务，cluster_agent 执行窗按它给
                // worker 会话挂会话级放行守卫。
                board_unattended: payload.get("board_unattended").and_then(|v| v.as_bool()),
                // 受理时刻——崩溃恢复重提按它排序（FIFO 跨重启延续）。
                created_at: chrono::Local::now().to_rfc3339(),
            };
            // 原子 check-and-create（BUG-20261114-024 并发投递窗口补强）：
            // 4.7 顺序闸拦不住并发到达的两帧——server 每帧 tokio::spawn，
            // handle 多线程 runtime 下可真并行，两个 handler 可在对方
            // create_task 之前各自通过 get 检查 → 双登记双入队。检查与插入
            // 收进单个 DashMap entry 锁后，输者在这里拿到 Err → error ACK，
            // 不入队不执行（双执行窗口归零）。输者在 4.7 后已做的 set_running
            // 是同 key 同值写，被胜者生命周期覆盖，良性。
            if let Err(existing_status) = task_list.create_task_if_absent(cluster_task) {
                tracing::warn!(
                    task_id = %task_id,
                    source_node = %source_node_id,
                    existing_status = %existing_status,
                    "[PeerChat] 并发重复投递拒绝：task_id 已在途（原子 check-and-create）"
                );
                return PeerChatAck {
                    status: "error".into(),
                    error: Some(format!(
                        "duplicate task_id: {task_id} 仍在排队/执行中（防重复执行闸），请换新 task_id 重试"
                    )),
                    task_id,
                };
            }
            // 压测②（三设备）：取证任务（board 评审链的
            // board_selfcheck 取证请求）走优先通道插队——评审在 master
            // 侧挂起等待，被正式任务串行队列堵住会把评审链拖长数十分钟。
            let submit_result = if is_selfcheck {
                work_queue.submit_priority(task_id.clone())
            } else {
                work_queue.submit(task_id.clone())
            };
            if let Err(e) = submit_result {
                tracing::error!(
                    task_id = %task_id,
                    error = %e,
                    "[PeerChat] Failed to submit to work queue"
                );
                // BUG-1：拒单即回滚先行的两处登记——
                // set_running 占位会对 A 端 query_task_result 持续回答
                // running（任务从未开始却吊住恢复轮询）；task_list 条目
                // 没有执行出口，complete_task 是唯一移除点，不回滚就是
                // 连同完整 prompt 永久驻留内存的 ghost Pending。
                if !source_node_id.is_empty()
                    && let Some(ref persister) = self.result_persister
                    && let Err(de) = persister.delete(&task_id)
                {
                    tracing::warn!(
                        task_id = %task_id,
                        error = %de,
                        "[PeerChat] Failed to roll back running placeholder"
                    );
                }
                task_list.complete_task(&task_id);
                return PeerChatAck {
                    status: "error".into(),
                    task_id: String::new(),
                    error: Some(format!("work queue 入队失败: {e}")),
                };
            }
            tracing::info!(
                task_id = %task_id,
                source_node = %source_node_id,
                priority = %is_selfcheck,
                "[PeerChat] Task enqueued to cluster agent work queue"
            );
        } else {
            // Legacy path: use LLM channel directly.
            let llm_channel = self.llm_channel.clone();
            let rpc_client = self.rpc_client.clone();
            let result_persister = self.result_persister.clone();
            let timeout = self.timeout;
            let node_id = self.node_id.clone();
            let source_info_clone = source_info.clone();
            let source_node_id_clone = source_node_id.clone();

            let task_id_clone = task_id.clone();
            let handle = tokio::spawn(async move {
                process_async(
                    &task_id_clone,
                    &req,
                    &sender_id,
                    &source_node_id_clone,
                    &source_info_clone,
                    llm_channel.as_deref(),
                    rpc_client.as_deref(),
                    result_persister.as_deref(),
                    timeout,
                    &node_id,
                )
                .await;
            });
            // LOW-17（四轮审计）：入队前清一遍已完成 handle
            // （is_finished 无消费副作用）——旧写法只增不清，legacy LLM
            // 路径长驻进程时 Vec 无界慢漏（每任务一个死 handle ≈ 几十字节
            // + 内核句柄残留到进程退出）。
            {
                let mut tasks = self.active_tasks.lock();
                tasks.retain(|h| !h.is_finished());
                tasks.push(handle);
            }
            tracing::info!(
                task_id = %task_id,
                source_node = %source_node_id,
                "[PeerChat] Peer chat task accepted (legacy LLM path)"
            );
        }

        PeerChatAck {
            status: "accepted".into(),
            task_id,
            error: None,
        }
    }

    /// Persist a task result to disk (called when callback fails).
    ///
    /// Mirrors Go's `PeerChatHandler.persistResult(taskID, resultStatus, response, errMsg, sourceNodeID)`.
    pub fn persist_result(
        &self,
        task_id: &str,
        status: &str,
        response: &str,
        error: &str,
        source_node_id: &str,
    ) {
        if let Some(ref persister) = self.result_persister
            && !source_node_id.is_empty()
        {
            if let Err(e) = persister.set_result(task_id, status, response, error, source_node_id) {
                tracing::error!(task_id = %task_id, error = %e, "[PeerChat] Failed to persist task result");
            } else {
                tracing::info!(task_id = %task_id, "[PeerChat] Task result persisted for recovery");
            }
        }
    }

    /// Delete a persisted task result (called after successful callback).
    ///
    /// Mirrors Go's `PeerChatHandler.deleteResult(taskID)`.
    pub fn delete_result(&self, task_id: &str) {
        if let Some(ref persister) = self.result_persister
            && let Err(e) = persister.delete(task_id)
        {
            tracing::error!(task_id = %task_id, error = %e, "[PeerChat] Failed to delete task result");
        }
    }

    /// Wait for all active async tasks to complete.
    pub async fn wait_for_tasks(&self) {
        let handles: Vec<_> = self.active_tasks.lock().drain(..).collect();
        for handle in handles {
            let _ = handle.await;
        }
    }

    /// Validate a peer chat request.
    pub fn validate(&self, req: &PeerChatRequest) -> Result<(), String> {
        if req.content.is_empty() {
            return Err("content is required".into());
        }
        Ok(())
    }
}

/// RPC metadata injected by the server (source node info).
#[derive(Debug, Clone)]
pub struct RpcMeta {
    pub from: Option<String>,
}

/// 集群专业职能框架：读派发载荷顶层 `required_profession`（slug，
/// trim + 归一小写；空白/缺失/非字符串 = None）。旧 A 端 payload 不带该键
/// → None = B 端仅渲染稳定前缀（优雅降级，零协议负担）。
pub fn required_profession_from_payload(payload: &serde_json::Value) -> Option<String> {
    payload
        .get("required_profession")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(nemesis_prompts::professions::meta::normalize_slug)
}

// ---------------------------------------------------------------------------
// Async processing
// ---------------------------------------------------------------------------

async fn process_async(
    task_id: &str,
    req: &PeerChatRequest,
    sender_id: &str,
    source_node_id: &str,
    source_info: &Option<serde_json::Value>,
    llm_channel: Option<&dyn LlmChannel>,
    rpc_client: Option<&RpcClient>,
    result_persister: Option<&dyn TaskResultPersister>,
    timeout: Duration,
    node_id: &str,
) {
    tracing::info!(task_id = %task_id, "[PeerChat] Async LLM processing started");

    // 1. Check LLM channel availability
    let llm_ch = match llm_channel {
        Some(ch) => ch,
        None => {
            tracing::error!("[PeerChat] RPC channel not available for peer_chat");
            send_callback_or_persist(
                rpc_client,
                result_persister,
                source_info,
                source_node_id,
                node_id,
                task_id,
                "error",
                "",
                "rpc channel not available",
                None,
                Some("exec_failed"),
                None,
                None,
            )
            .await;
            return;
        }
    };

    // 2. Build session key and correlation ID
    let session_key = format!("cluster_rpc:{}", sender_id);
    let correlation_id = format!(
        "peer-chat-{}-{:04}",
        chrono::Local::now().timestamp_nanos_opt().unwrap_or(0),
        rand::random::<u16>() % 10000
    );

    tracing::info!(
        session_key = %session_key,
        correlation_id = %correlation_id,
        "[PeerChat] Submitting to LLM channel"
    );

    // 3. Submit to LLM channel
    let mut rx = match llm_ch.submit(&session_key, &req.content, &correlation_id) {
        Ok(rx) => rx,
        Err(e) => {
            tracing::error!(error = %e, "[PeerChat] Failed to submit to LLM channel");
            send_callback_or_persist(
                rpc_client,
                result_persister,
                source_info,
                source_node_id,
                node_id,
                task_id,
                "error",
                "",
                &format!("failed to process: {}", e),
                None,
                Some("exec_failed"),
                None,
                None,
            )
            .await;
            return;
        }
    };

    // 4. Wait for response with timeout
    let response = match tokio::time::timeout(timeout, &mut rx).await {
        Ok(Ok(response)) => {
            tracing::info!(task_id = %task_id, "[PeerChat] LLM response received");
            response
        }
        Ok(Err(_)) => {
            tracing::error!(task_id = %task_id, "[PeerChat] Response channel closed");
            send_callback_or_persist(
                rpc_client,
                result_persister,
                source_info,
                source_node_id,
                node_id,
                task_id,
                "error",
                "",
                "response channel closed",
                None,
                Some("exec_failed"),
                None,
                None,
            )
            .await;
            return;
        }
        Err(_) => {
            tracing::error!(task_id = %task_id, "[PeerChat] LLM processing timeout");
            send_callback_or_persist(
                rpc_client,
                result_persister,
                source_info,
                source_node_id,
                node_id,
                task_id,
                "error",
                "",
                "LLM processing timeout",
                None,
                Some("llm_timeout"),
                None,
                None,
            )
            .await;
            return;
        }
    };

    // 5. Send callback with success
    send_callback_or_persist(
        rpc_client,
        result_persister,
        source_info,
        source_node_id,
        node_id,
        task_id,
        "success",
        &response,
        "",
        None,
        None,
        None,
        None,
    )
    .await;
}

/// Attempt to send the callback to the source node. If all retries fail,
/// persist the result locally.
///
/// 收口（集群韧性真机复验发现）：本函数是「回调成功 →
/// 删除已落盘结果 / 回调失败 → 落盘真实结果」语义的统一定义，legacy
/// 路径（process_async）与 work-queue 路径（cluster_agent）都必须走它。
/// 此前 work-queue 路径直连裸 [`send_callback`]，B 端结果从不落盘、成功
/// 后占位也不清理 → A 端恢复轮询永远拿到 running 占位，恢复链在
/// 生产路径下失效。
pub async fn send_callback_or_persist(
    rpc_client: Option<&RpcClient>,
    result_persister: Option<&dyn TaskResultPersister>,
    _source_info: &Option<serde_json::Value>,
    source_node_id: &str,
    self_node_id: &str,
    task_id: &str,
    status: &str,
    response: &str,
    error: &str,
    usage: Option<serde_json::Value>,
    fail_class: Option<&str>,
    delivery: Option<serde_json::Value>,
    dispatch_generation: Option<i64>,
) {
    let callback_ok = if !source_node_id.is_empty() {
        send_callback(
            rpc_client,
            source_node_id,
            self_node_id,
            task_id,
            status,
            response,
            error,
            usage,
            fail_class,
            delivery,
            dispatch_generation,
        )
        .await
    } else {
        tracing::error!(task_id = %task_id, "[PeerChat] No source node_id, cannot callback");
        false
    };

    if callback_ok {
        // Clean up persisted result
        if let Some(persister) = result_persister
            && let Err(e) = persister.delete(task_id)
        {
            tracing::error!(task_id = %task_id, error = %e, "[PeerChat] Failed to delete task result");
        }
    } else {
        // Persist locally for later recovery
        if let Some(persister) = result_persister
            && !source_node_id.is_empty()
        {
            if let Err(e) = persister.set_result(task_id, status, response, error, source_node_id) {
                tracing::error!(task_id = %task_id, error = %e, "[PeerChat] Failed to persist task result");
            } else {
                tracing::info!(task_id = %task_id, "[PeerChat] Task result persisted for recovery");
            }
        }
    }

    // 任务终态钩子（执行档案入队）：回调成功与否无关紧要——worker 侧
    // 档案推送不依赖 A 端是否收到本轮结果。source 为空时钩子内部诚实跳过。
    // 本调用立即返回：钩子实现（ClusterResultPersisterAdapter）内部已线程
    // 化重活（树杀+全树 diff，BUG-20261113-152），不在 async 上下文阻塞。
    if let Some(persister) = result_persister {
        persister.on_task_terminal(task_id, source_node_id);
    }
}

/// Send callback to source node with retries.
///
/// `usage`（全自动流转 / 二期）：worker 本轮 token 用量（input/output
/// JSON，serde 兼容——旧 master 忽略未知字段；无用量 = None，字段不落）。
/// `fail_class`（P2A，双端真机根修）：结构化终结失败
/// 分类（仅 error 回调携带，`None` = 不落字段——wire 兼容与 usage 同款）。
/// A 端验收重派决策据此避免同 worker 同模型盲重派（能力类失败重派必复现）。
/// `delivery`：worker 侧交付分支证据（ref/commit/tree/patch
/// 元数据 JSON，serde 兼容——旧 master 忽略未知字段；无交付 = None，
/// 字段不落）。
/// `dispatch_generation`（a ④）：派发代际号原样回声（None = 键
/// 不落——wire 兼容与 usage 同款；A 端写回闸对回声缺席 = 放行，旧 B 端
/// / legacy 路径 / 恢复路径均走该兼容臂）。
pub async fn send_callback(
    rpc_client: Option<&RpcClient>,
    source_node_id: &str,
    self_node_id: &str,
    task_id: &str,
    status: &str,
    response: &str,
    error: &str,
    usage: Option<serde_json::Value>,
    fail_class: Option<&str>,
    delivery: Option<serde_json::Value>,
    dispatch_generation: Option<i64>,
) -> bool {
    let client = match rpc_client {
        Some(c) => c,
        None => return false,
    };

    let mut payload = serde_json::json!({
        "task_id": task_id,
        "status": status,
        "response": response,
    });
    if !error.is_empty() {
        payload["error"] = serde_json::Value::String(error.into());
    }
    if let Some(u) = usage {
        payload["usage"] = u;
    }
    if let Some(fc) = fail_class {
        payload["fail_class"] = serde_json::Value::String(fc.into());
    }
    if let Some(d) = delivery {
        payload["delivery"] = d;
    }
    if let Some(g) = dispatch_generation {
        payload["dispatch_generation"] = serde_json::json!(g);
    }

    for attempt in 0..MAX_CALLBACK_RETRIES {
        let timeout = Duration::from_secs(30);
        let request = crate::rpc_types::RPCRequest {
            id: uuid::Uuid::new_v4().to_string(),
            action: crate::rpc_types::ActionType::Known(
                crate::rpc_types::KnownAction::PeerChatCallback,
            ),
            payload: payload.clone(),
            // 发送方身份必须显式填：RpcClient 不代填（wire 帧 from 直接抄
            // request.source），留空会让对端 `_rpc.from` 拿到空串——master
            // 用量记账键 `cluster_rpc:{worker}/{task_id}` 的 worker 段就此
            // 丢失（真机实证）。旧注释「filled by client」是谎话。
            source: self_node_id.to_string(),
            target: Some(source_node_id.into()),
        };

        // must-reach：回调是任务结果的唯一交付路径，走拨号穿透
        // （require_online=false）——registry 的 Offline 判定可能滞后于
        // 实际网络恢复（heal 后 announce/探针节奏内的窗口），门禁瞬断会
        // 让三次重试在 15s 内全部空转耗尽、已完成的任务结果丢失（T44C
        // 真机 iptables 注入 run2 实证：重派任务执行成功但回调全被
        // 「peer is offline」拒发，master 侧只能 sweep ⛔）。直连拨号本身
        // 就是可达性的真值判定：连上=交付，连不上=与门禁版同等失败。
        match client
            .call_probe_with_timeout(source_node_id, request, timeout)
            .await
        {
            Ok(_) => {
                tracing::info!(
                    task_id = %task_id,
                    source_node = %source_node_id,
                    "[PeerChat] Callback sent successfully"
                );
                return true;
            }
            Err(e) => {
                tracing::warn!(
                    task_id = %task_id,
                    attempt = attempt + 1,
                    max_retries = MAX_CALLBACK_RETRIES,
                    error = %e,
                    "[PeerChat] Callback attempt failed"
                );
                if attempt < MAX_CALLBACK_RETRIES - 1 {
                    let backoff = Duration::from_secs(CALLBACK_BACKOFF_SECS * (attempt as u64 + 1));
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }

    tracing::error!(
        task_id = %task_id,
        source_node = %source_node_id,
        "[PeerChat] All callback retries exhausted"
    );
    false
}

/// BUG-20261204-045：复合键组件编码——`%`→`%25`、`/`→`%2F`。
/// `%` 优先转义保单射（否则 "a%2Fb" 与转义后的 "a/b" 撞形）；输出无裸
/// `/`，使 `{node}/{chat}` join 对任意组件值单射（跨会话串读根修）；
/// 无 `%`/`/` 的常规 id 恒等 = 存量会话键零迁移。
fn encode_session_component(s: &str) -> String {
    if s.contains('%') || s.contains('/') {
        s.replace('%', "%25").replace('/', "%2F")
    } else {
        s.to_string()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests;
