//! 入站门控：ConcurrentMode/GateOutcome/TurnAdmission/SessionBusyState/SentInRoundTracker、parse_approval_reply、route/gate/process_direct/heartbeat/inbound_message、会话忙/取消/收件箱族、persist_busy_refusal。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
use super::*;

/// Concurrent request handling mode.
///
/// D (多会话并行清账)：本枚举**只决定忙时会话处置语义**，不再
/// 决定泵调度——泵已统一为「gate 内联 + turn spawn」（跨会话并发、同会话
/// 保序，任何模式下成立；`run_bus_impl`）。历史版本里 Reject 曾意味着泵级
/// 串行（上一条 turn 不结束下一条消息不出队），导致主 loop 上一个长 turn
/// 堵死所有会话——那个耦合正是本轮清账的根因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConcurrentMode {
    /// Session busy → 立即回执拒绝（诚实留痕：user 行 + busy 回实行均落
    /// chat_log，见 gate_inbound 忙分支）。
    #[default]
    Reject,
    /// Queue messages when session is busy — processed after the current turn.
    Queue,
    /// Queue + steer: `!`-prefixed messages are injected into the RUNNING
    /// turn before its next LLM call. The prefix is a routing
    /// signal on every timing: busy → claim/transfer strips it; idle →
    /// `process_admitted` strips it pre-persist. `!!` escapes to a
    /// literal `!` (single-strip rule, shell convention).
    Steer,
}

/// outcome of the synchronous inbound gate (`gate_inbound`).
#[derive(Debug)]
pub(crate) enum GateOutcome {
    /// `cluster_continuation` marker — the pump handles it inline via
    /// `dispatch_continuation` (serial, unchanged from the legacy loop).
    Continuation(String),
    /// Short-circuit reply (busy receipt / busy bounce / queue-full / slash
    /// command response). No session was acquired.
    ///
    /// `occupies`（2026-11-11 行号锚漂移根修）：正文是否对应 jsonl 落盘行
    /// （帧键语义见 `OutboundMeta.occupies`）。`Some(false)` = 瞬态回执
    /// （⏳ 排队 / ⚡ 插话 / slash 静态确认——前端不占行号锚）；
    /// `Some(true)` = 落盘留痕（💤 暂停排队回执的 system 行、忙时回绝
    /// 成对的 bounce 行）；`None` = 不带帧键（旧行为）。
    ///
    /// `note_kind`（2026-11-20 插话打断感根修）：瞬态回执的展示形态标记，
    /// 直通 `OutboundMeta.note_kind` → server 投影 role=system → 前端
    /// 完成清算（清 busy / 冻结时间线 / 扫停止按钮）不再误触发。只标
    /// **busy 期间发射、必被在途回合终局回复跟扫**的四个臂（/compact /clear
    /// 忽略、远程派发忽略、⏳ 排队、⚡ 插话）= `Some("busy_receipt")`；
    /// 其余（slash 确认 / 落盘留痕 bounce 等）保持 `None`（渲染与清算
    /// 语义不变——idle 时发 slash 回执无完成语义可误触，无需改族）。
    Immediate {
        agent_id: String,
        response: String,
        occupies: Option<bool>,
        note_kind: Option<&'static str>,
    },
    /// （cron 合闸）：同 job 重复 tick 在 busy 闸被丢弃——
    /// 无回执、无落盘（cron tick 是系统自消息，D-2 用户消息留痕契约不适
    /// 用；触发真相源在 cron 服务自身日志 + 触发账本）。泵侧只 debug 记
    /// 一笔。job id 走 tracing 字段。
    Coalesced { cron_job_id: String },
    /// 系统通告 stash（2026-11-21 幻影通告根治）：带 `system_notice`
    /// metadata 的消息在 busy 闸被暂存（`Inbox::stash_notice`）——零回执、
    /// 零落盘、零队列占位，轮边界合并注入（`claim_steer_messages` 通告
    /// drain）/ turn 收口合成通告轮（`drain_next_turn_queue` 残留 drain）。
    /// 与 Coalesced 的区别：内容**不丢**（暂存待合并），cron tick 是重复
    /// 信号可直接丢。 Reject 模式同样 stash——通告不是用户消息，弹回+
    /// 留痕契约（D-2）不适用（弹回一条「后台任务完成」= 信息丢失 + 噪声
    /// 行，正是本批根治的病灶）。
    NoticeStashed { session_key: String },
    /// 暂停期系统通告静默排队（2026-11-21 复查残余门）：snoozed 会话收到
    /// 带 `system_notice` 章的通告 → 落 pending sidecar（唤醒重放投递，
    /// metadata 随全量 InboundMessage 序列化往返保真）——零回执零弹回。
    /// 假 💤 排队回执 = bot「确认」一条没人发的消息（幻影同病灶）；Err
    /// 臂（pending 拒收）= 响亮 warn + 丢弃（cron Err 臂同姿态）。泵/
    /// 串行尾零出站零落盘。与 NoticeStashed 的区别：投递机制是唤醒重放
    /// 不是轮边界合并（暂停会话无回合可蹭）。
    SnoozeQueued { session_key: String },
    /// 指令注入静默排队（msg_class §9 政策表，2026-11-21）：Instruction
    /// class 在 busy 闸（含 Reject 模式）一律入 next_turn 队——零回执零
    /// 弹回（⏳/Reject 弹回是用户消息语义，不作用内部指令；Steer 不认领，
    /// 指令必须开完整真轮）。泵/串行尾零出站零落盘（与 SnoozeQueued 同
    /// 姿态；排队事实由 claim 后真轮呈现）。队满丢弃臂同走本 outcome
    /// （闸门侧响亮 warn 区分——丢失事实在 gate 日志，不在出站面）。
    InstructionQueued { session_key: String },
    /// `/compact` / `/clear` — 会话维护命令。gate 的同步
    /// 短路点拿不到 instance（LLM 摘要是 async），但会话已在此获取（防
    /// 并发回合与压缩互相踩摘要推进）；pump/serial tail 派发到
    /// `handle_maintenance`，回执经 `finish_message` 走正常出站路径。
    Maintenance {
        kind: SessionMaintenance,
        session_key: String,
        receipt: String,
    },
    /// (devtool-upgrade): 用户直发远程编码任务派发——
    /// `/build <task> repo:<node>`。会话已在 gate 获取（Maintenance 同款，
    /// 防并发回合踩会话）；tail 走 `process_user_dispatch`：经
    /// `handle_tool_call` 全管线（安全 8 层 / estop / Plan 闸）提交
    /// `cluster_rpc`，ACK 后存自足续行快照，完成回调经
    /// `run_continuation_turn`（续行回主路）呈现结果并回原通道。
    UserDispatch {
        task_text: String,
        node_id: String,
        session_key: String,
    },
    /// System (non-continuation) / history-request passthrough — async
    /// handling, no session semantics.
    Ungated,
    /// Normal chat message: the session is already acquired and the cancel
    /// token minted. The tail (`process_admitted`) owns release + drain.
    Admitted(TurnAdmission),
}

/// admission minted by the gate — everything the turn tail needs that
/// the gate acquired on the message's behalf.
#[derive(Debug)]
pub(crate) struct TurnAdmission {
    pub(crate) agent_id: String,
    pub(crate) session_key: String,
    pub(crate) cancel_token: tokio_util::sync::CancellationToken,
    /// 本回合在 `begin_turn_checkpoint`（Admitted 构造点）begin 的
    /// checkpoint turn 序号（无 store 挂载时 None）。随 admission 穿针到
    /// 行落盘点——不能落盘时反查 `cur`（后 begin 只在
    /// 真回合发生，指针归属稳定；该防御注释保留说明历史形态）。
    cp_turn: Option<usize>,
}
/// (b): IM 审批卡回执语法——`/approve <id>` / `/deny <id>`。命中返回
/// 静态确认文案（gate Immediate 短路，不进 agent）；格式不符返回 None
/// 落普通轮。真实裁决与无效 id 的诚实提示由 gateway 审批回执 watcher 负责。
/// 语法全权委托 `nemesis_types::utils::parse_approval_reply`（单一权威，
/// BUG-20261205-005：此前本副本自创「纯字母数字 ≤64」假设，与生产短编号
/// 形态（`limit-`/`creduse-` 等前缀带连字符）冲突——带连字符回执被闸
/// 拒绝后漏进 agent 起无意义对话轮，watcher 却照常裁决）。
fn parse_approval_reply(content: &str) -> Option<String> {
    nemesis_types::utils::parse_approval_reply(content).map(|(approved, id)| match approved {
        true => format!("✓ 已收到审批回复（同意 {id}），结果另行通知。"),
        false => format!("✓ 已收到审批回复（拒绝 {id}），结果另行通知。"),
    })
}
/// Per-session busy state with queue length.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionBusyState {
    pub(crate) busy: bool,
    pub(crate) queue_length: usize,
}
/// Tracks whether a message has already been sent in the current LLM round.
/// This prevents double-sending when the agent loop also publishes outbound.
#[derive(Debug, Default)]
pub(crate) struct SentInRoundTracker {
    /// session_key -> whether a tool already sent a message this round.
    sent: parking_lot::Mutex<std::collections::HashSet<String>>,
}

impl SentInRoundTracker {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Mark that a message was sent for the given session key this round.
    pub(crate) fn mark_sent(&self, session_key: &str) {
        self.sent.lock().insert(session_key.to_string());
    }

    /// Check if a message was already sent for the given session key.
    pub(crate) fn has_sent_in_round(&self, session_key: &str) -> bool {
        self.sent.lock().contains(session_key)
    }

    /// Clear the sent flag for a session (start of new round).
    pub(crate) fn clear(&self, session_key: &str) {
        self.sent.lock().remove(session_key);
    }

    /// Clear all sent flags.
    #[allow(dead_code)]
    pub(crate) fn clear_all(&self) {
        self.sent.lock().clear();
    }
}

/// 会话历史闸的 RAII 释放守卫（[`AgentLoop::under_history_gate`] 专用）：
/// 持有 session_busy 旗标直到 drop——操作体 `?` 早退、panic 展开都保证
/// 释放，不留「永久 busy、会话从此全拒」的死会话（clear_session_busy 的
/// 注释记录过这类事故形态）。只负责释放；排队消息的排空是 async，由
/// under_history_gate 在 drop 后显式做。
///
/// 扩展为共用守卫：turn 任务体（process_admitted /
/// 维护泵臂 / process_user_dispatch）同款事故形态——任务体任何一点 panic
/// 跳过尾巴显式 release，会话从此永久 busy 直到 agent 重启。守卫在任务体
/// 头部构造；正常路径在**原释放点**（drain 之前）显式 drop（= 旧的
/// release_session），panic 路径由展开 Drop 兜底。守卫必须在 drain 前
/// 结束：drain 重注入的队首消息要能通过 gate 的 busy 判定拿到会话，
/// 守卫若跨 drain 存活，会在新 turn 拿到会话后把它误释放（并发不变量
/// 破坏）。
pub(crate) struct SessionBusyGuard<'a> {
    loop_ref: &'a AgentLoop,
    session_key: String,
}

impl Drop for SessionBusyGuard<'_> {
    fn drop(&mut self) {
        self.loop_ref.release_session(&self.session_key);
    }
}

impl<'a> SessionBusyGuard<'a> {
    pub(crate) fn new(loop_ref: &'a AgentLoop, session_key: &str) -> Self {
        Self {
            loop_ref,
            session_key: session_key.to_string(),
        }
    }
}

impl AgentLoop {
    /// Clear all session busy states.
    ///
    /// Called after a forced stop (task abort) to release sessions that were
    /// mid-processing when the agent was killed. Without this, those sessions
    /// remain permanently locked ("busy") and all subsequent messages for them
    /// are rejected.
    pub fn clear_session_busy(&self) {
        let cleared_busy: Vec<String> = {
            let mut map = self.session_busy.lock();
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, s)| s.busy)
                .map(|(k, _)| k.clone())
                .collect();
            let count = map.len();
            map.clear();
            if count > 0 {
                tracing::warn!(
                    "[AgentLoop] Cleared {} session busy states (agent was stopped mid-processing)",
                    count
                );
            }
            keys
        };
        // 强停（任务中止）清掉的 busy 会话逐个发 busy=false：侧栏徽标随
        // 事件退场，不等重播种快照兜底。
        for key in &cleared_busy {
            self.emit_session_busy_changed(key, false);
        }
    }

    /// 会话忙/闲翻转事件发布（2026-12-10 会话列表实时状态显示）。
    /// 只在状态转移函数内部调用；`agent_event_tx` 未装配（CLI / B 端
    /// worker）= no-op（SystemNotice 同款纪律）。chat_id 在转移函数处
    /// 不可得恒空串——路由靠 web pump 按 `session_key` 注入
    /// `dashboard_session_id`。
    fn emit_session_busy_changed(&self, session_key: &str, busy: bool) {
        if let Some(tx) = self.agent_event_tx.read().as_ref() {
            let _ = tx.send(nemesis_types::agent::AgentEvent::SessionBusyChanged {
                session_key: session_key.to_string(),
                chat_id: String::new(),
                busy,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Observer event emission helpers
    // -----------------------------------------------------------------------

    /// Process a direct message without the bus.
    /// Mirrors Go's `ProcessDirect()`.
    pub async fn process_direct(&self, content: &str, session_key: &str) -> Result<String, String> {
        self.process_direct_with_channel(content, session_key, "cli", "direct")
            .await
    }

    /// Process a direct message with explicit channel/chat ID.
    /// Mirrors Go's `ProcessDirectWithChannel()`.
    pub async fn process_direct_with_channel(
        &self,
        content: &str,
        session_key: &str,
        channel: &str,
        chat_id: &str,
    ) -> Result<String, String> {
        let trace_id = format!(
            "direct-{}-{}",
            session_key,
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        );
        let start_time = std::time::Instant::now();

        // Emit conversation_start observer event.
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationStart {
            trace_id: trace_id.clone(),
            session_key: session_key.to_string(),
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
            sender_id: "direct".to_string(),
            content: content.to_string(),
        })
        .await;

        let instance = self.get_or_create_instance(session_key);
        let context = RequestContext::new(channel, chat_id, "cron", session_key);

        let token = tokio_util::sync::CancellationToken::new();
        let events = self
            .run_with_trace(
                &instance,
                content,
                &context,
                &trace_id,
                false,
                &token,
                None,
                &[],
            )
            .await;
        // BUG-20261207-031 work 桶收口：本函数直调 run_with_trace（不经
        // finalize_turn_shared 的 finish 收口点），不取走桶会残留到进程结束。
        let _ = self.work_recorder.finish(session_key);

        // Extract final response for the conversation end event.
        let final_response = events
            .iter()
            .rev()
            .find_map(|e| {
                if let AgentEvent::Done(msg) = e {
                    Some(msg.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        // Emit conversation_end observer event.
        let duration_ms = start_time.elapsed().as_millis() as u64;
        let rounds = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ToolCall(_)))
            .count() as u32
            + 1;
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationEnd {
            trace_id: trace_id.clone(),
            session_key: session_key.to_string(),
            total_rounds: rounds,
            duration_ms,
            content: final_response,
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
        })
        .await;

        // Extract final response from events.
        for event in events.iter().rev() {
            if let AgentEvent::Done(msg) = event {
                return Ok(msg.clone());
            }
        }
        for event in events.iter().rev() {
            if let AgentEvent::Error(msg) = event {
                return Err(msg.clone());
            }
        }
        Ok(String::new())
    }

    /// Process a heartbeat request without session history.
    /// Each heartbeat is independent and doesn't accumulate context.
    /// Mirrors Go's `ProcessHeartbeat()`.
    pub async fn process_heartbeat(
        &self,
        content: &str,
        channel: &str,
        chat_id: &str,
    ) -> Result<String, String> {
        let trace_id = format!(
            "heartbeat-{}-{}",
            chat_id,
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        );
        let start_time = std::time::Instant::now();

        // Heartbeat uses a fresh temporary instance, no history.
        let config = AgentConfig {
            model: self.active_model.read().clone(),
            system_prompt: self.config.system_prompt.clone(),
            system_prompt_split: None,
            max_turns: self.config.max_turns,
            tools: self.config.tools.clone(),
            tool_fence_profession: self.config.tool_fence_profession.clone(),
            models: self.config.models.clone(),
        };
        let instance = AgentInstance::new(config);
        let context = RequestContext::new(channel, chat_id, "heartbeat", "heartbeat");

        // A3 完整模板（v3 批次 2，2026-11-28，自决表知情项）：心跳轮次开始
        // 落聊天记录——user 行先于本轮执行落盘（键 "heartbeat" 走
        // append_chat_log 内联定形，自动进 `agents/heartbeat/{id}/home/`）。
        // 无界增长由族级 TTL（C18，30d）整树回收兜底；边界记录豁免维持
        // （run_loop 按 context.user=="heartbeat" 跳过 boundary，不受本改动
        // 影响）。
        crate::chat_log::append_chat_log("heartbeat", "user", content);

        // Emit conversation_start observer event（v3 批次 3 B6：置于 A3
        // append **之后**——观察者路由按事件 session_key 读侧解析 home，
        // 首轮心跳此刻尚未定形，emit 在前会把首拍报文错落 `_no_session`
        // 安全网；定形先行后首拍即路由进 `agents/heartbeat/{id}/home/llm/`）。
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationStart {
            trace_id: trace_id.clone(),
            session_key: "heartbeat".to_string(),
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
            sender_id: "heartbeat".to_string(),
            content: content.to_string(),
        })
        .await;

        let token = tokio_util::sync::CancellationToken::new();
        let events = self
            .run_with_trace(
                &instance,
                content,
                &context,
                &trace_id,
                false,
                &token,
                None,
                &[],
            )
            .await;
        // BUG-20261207-031 work 桶收口：同 process_direct——直调
        // run_with_trace 的路径各自按会话键收口，不取走桶残留到进程结束。
        let _ = self.work_recorder.finish(&context.session_key);

        // Extract final response for the conversation end event.
        let final_response = events
            .iter()
            .rev()
            .find_map(|e| {
                if let AgentEvent::Done(msg) = e {
                    Some(msg.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        // Emit conversation_end observer event.
        let duration_ms = start_time.elapsed().as_millis() as u64;
        let rounds = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ToolCall(_)))
            .count() as u32
            + 1;
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationEnd {
            trace_id: trace_id.clone(),
            session_key: "heartbeat".to_string(),
            total_rounds: rounds,
            duration_ms,
            content: final_response,
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
        })
        .await;

        for event in events.iter().rev() {
            if let AgentEvent::Done(msg) = event {
                // A3：Done 轮补 assistant 行（记录 = 心跳本轮的真实回复）。
                // Error 终态不落行——对齐主路（finalize_turn_shared 仅成功
                // 面调用，错误走 Error 事件出站），不造假成功记录。
                crate::chat_log::append_chat_log("heartbeat", "assistant", msg);
                return Ok(msg.clone());
            }
        }
        // LLM 失败必须走 Err 通道（BUG-20261118-153）：run_with_trace 的失败
        // 终态是 AgentEvent::Error（run_loop TurnFlow::Stop / recovery），本函数
        // 曾只扫 Done、把 Error 事件吞成 Ok(兜底文案) 假成功——gateway handler
        // 的 is_error 分支成死代码，心跳故障只在 debug 级留痕（每拍打满 LLM
        // 尝试零观测）。对齐同文件 cron 兄弟路径的 Done→Ok / Error→Err 约定。
        for event in events.iter().rev() {
            if let AgentEvent::Error(msg) = event {
                return Err(msg.clone());
            }
        }
        Ok("I've completed processing but have no response to give.".to_string())
    }

    // -----------------------------------------------------------------------
    // Inbound message processing (bus mode)
    // -----------------------------------------------------------------------

    /// Process an inbound message from the bus.
    ///
    /// Returns (agent_id, response_content, optional_error, occupies).
    /// 第四槽 = 帧占行真相（OutboundMeta.occupies 同源）：调用方发布
    /// 回复时透传给 finish_message。None = 旧规则（user/assistant 占行）。
    /// Mirrors Go's `processMessage()`.
    pub(crate) async fn process_inbound_message(
        &self,
        msg: &nemesis_types::channel::InboundMessage,
    ) -> (String, String, Option<String>, Option<bool>) {
        // 自定义 slash 命令改写（改写型，见 rewrite_custom_command）：在闸门
        // 之前原地展开为提示词，让消息以最终形态走正常会话/LLM 流程。内置
        // 命令不受影响（rewrite 跳过内置名，gate 内的短路检查照常先行）。
        // async 化（`` !`cmd` `` 注入 + 技能回落），模板注入命令在闸门
        // 前执行完毕——进闸的消息永远是最终形态。
        let mut msg = msg.clone();
        self.rewrite_custom_command(&mut msg).await;
        // gate first (sync classification + session
        // acquire), then the matching tail. D：bus 泵已统一为
        // gate+spawn（`run_bus_impl`），本入口不再服务泵——仅存量的直调方
        // （tests、process_admitted 无 reinject 时的 inline 排队回退）继续
        // 经此进入，行为与 gate 语义一致（含 D-2 忙回绝留痕）。
        match self.gate_inbound(&msg) {
            GateOutcome::Continuation(task_id) => {
                ("__continuation__".to_string(), task_id, None, None)
            }
            GateOutcome::Immediate {
                agent_id,
                response,
                occupies,
                note_kind: _,
            } => (agent_id, response, None, occupies),
            GateOutcome::Coalesced { cron_job_id } => {
                // （cron 合闸）：串行回退路径同语义——静默丢弃，
                // 空串让调用方 finish_message 早退（零出站零落盘）。
                debug!(
                    cron_job_id = %cron_job_id,
                    "[AgentLoop] coalesced cron tick dropped at serial tail"
                );
                (String::new(), String::new(), None, None)
            }
            GateOutcome::NoticeStashed { session_key } => {
                // （通告 stash）：串行回退路径同语义——零出站零落盘（内容
                // 已进 inbox stash，等轮边界合并注入/收口通告轮）。
                debug!(
                    session_key = %session_key,
                    "[AgentLoop] system notice stashed (serial tail)"
                );
                (String::new(), String::new(), None, None)
            }
            GateOutcome::SnoozeQueued { session_key } => {
                // （暂停期通告静默排队）：串行回退路径同语义——零出站零
                // 落盘（内容已进 pending sidecar，唤醒重放投递）。
                debug!(
                    session_key = %session_key,
                    "[AgentLoop] snoozed-session notice queued for wake delivery (serial tail)"
                );
                (String::new(), String::new(), None, None)
            }
            GateOutcome::InstructionQueued { session_key } => {
                // （指令注入静默排队，§9 政策表）：串行回退路径同语义——
                // 零出站零落盘（内容已进 next_turn 队，claim 后真轮呈现）。
                debug!(
                    session_key = %session_key,
                    "[AgentLoop] internal instruction queued silently (serial tail)"
                );
                (String::new(), String::new(), None, None)
            }
            GateOutcome::Maintenance {
                kind,
                session_key,
                receipt,
            } => {
                // 串行路径内联执行：⏳ 回执先发（会话已获取），干活，✓ 回执
                // 随后；返回空串让调用方的 finish_message 早退（不重复发布）。
                // ⏳ 前置回执打 receipt=true（系统回执非终局），真回复 false。
                // 两帧都是瞬态回执（落盘只有 user 行），occupies=Some(false)
                // 不占行号锚（行号锚漂移根修）。
                self.finish_message(&msg, receipt, None, false, true, Some(false), None)
                    .await;
                let response = self
                    .handle_maintenance(kind, &session_key, &msg.channel, &msg.chat_id)
                    .await;
                self.release_session(&session_key);
                self.finish_message(&msg, response, None, false, false, Some(false), None)
                    .await;
                (String::new(), String::new(), None, None)
            }
            GateOutcome::UserDispatch {
                task_text,
                node_id,
                session_key,
            } => {
                // 用户直发远程编码任务派发——串行路径内联执行（ACK 等
                // 待可阻塞泵，与 Maintenance 的 LLM 摘要同理由）。收据/快照/
                // 错误回复都在 process_user_dispatch 内部完成；返回空串让
                // 调用方的 finish_message 早退。
                self.process_user_dispatch(&msg, &task_text, &node_id, &session_key)
                    .await;
                (String::new(), String::new(), None, None)
            }
            GateOutcome::Ungated => {
                let (id, r, e) = self.process_ungated(&msg).await;
                (id, r, e, None)
            }
            GateOutcome::Admitted(admission) => {
                let (id, r, e) = self.process_admitted(&msg, admission).await;
                (id, r, e, None)
            }
        }
    }

    /// Gate-head receipt log shared by every gated path (extracted
    /// verbatim from the head of the pre-split `process_inbound_message`).
    ///
    /// 本函数只剩「观测日志」一个职责——检查点 begin
    /// 已拆出（[`Self::begin_turn_checkpoint`]，只在 Admitted 构造点调用）。
    /// 旧实现在这里无条件 `begin_for_session`，导致 slash 回执/维护命令/
    /// busy 弹回/steer 插话这些「非回合消息」也换掉当前会话的 cur 指针
    /// （begin 无条件 finalize 上一 cur → done + 插新），运行中回合的
    /// 工具变更快照被错挂到命令消息的桶上、回退锚丢失。
    fn log_gate_receipt(&self, msg: &nemesis_types::channel::InboundMessage) {
        info!(
            "[AgentLoop] Processing message from {}:{}: {}",
            msg.channel,
            msg.sender_id,
            truncate(&msg.content, 80)
        );
    }

    /// Open a checkpoint turn for a **real admitted turn** (edit safety net,
    /// so writer-tool changes during this message can be rewound). No-op when
    /// no store is attached. Returns the minted checkpoint turn number.
    ///
    /// 调用点唯一——`gate_inbound` 的 `Admitted` 构造处
    /// （session_key 已裁决、busy/slash/maintenance/system/continuation/
    /// steer 全部短路之后）。排队消息在 drain 时重新过闸，会以队首身份
    /// 走到本函数，归属不受影响。
    ///
    /// checkpoint 条目带会话归属（`begin_for_session`）——会话级回退
    /// 据此把截断/冲突预检收窄到本会话。
    fn begin_turn_checkpoint(
        &self,
        msg: &nemesis_types::channel::InboundMessage,
        session_key: &str,
    ) -> Option<usize> {
        let cp_turn = self
            .turn_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let cp = self.security.checkpoint_store.read().as_ref().cloned()?;
        cp.begin_for_session(cp_turn, &msg.content, Some(session_key));
        Some(cp_turn)
    }

    /// Resolve (agent_id, session_key) for a message (extracted verbatim
    /// from the routing block of the pre-split `process_inbound_message`).
    pub(crate) fn route_message(
        &self,
        msg: &nemesis_types::channel::InboundMessage,
    ) -> (String, String) {
        // Resolve agent and session via route resolver.
        // Mirrors Go's processMessage: al.registry.ResolveRoute(RouteInput{...})
        let (agent_id, session_key) = if let Some(ref resolver) = self.route_resolver {
            // Build the routing input from message metadata, matching Go's extractPeer/extractParentPeer.
            let peer_kind = msg.metadata.get("peer_kind").cloned();
            let peer_id = msg.metadata.get("peer_id").cloned().or_else(|| {
                // Fallback: if peer_kind is "direct" use sender_id, else use chat_id
                if let Some(kind) = &peer_kind {
                    if kind == "direct" {
                        Some(msg.sender_id.clone())
                    } else {
                        Some(msg.chat_id.clone())
                    }
                } else {
                    None
                }
            });
            let parent_peer_kind = msg.metadata.get("parent_peer_kind").cloned();
            let parent_peer_id = msg.metadata.get("parent_peer_id").cloned();

            let route_input = RoutingRouteInput {
                channel: msg.channel.clone(),
                account_id: msg.metadata.get("account_id").cloned().unwrap_or_default(),
                peer_kind,
                peer_id,
                parent_peer_kind,
                parent_peer_id,
                guild_id: msg.metadata.get("guild_id").cloned(),
                team_id: msg.metadata.get("team_id").cloned(),
                // 接线：identity_links 来自 set_identity_links
                // （config session.identity_links），不再恒传空表。
                identity_links: self.identity_links.clone(),
            };
            let route = resolver.resolve(&route_input);

            // Use routed session key, but honor pre-set agent-scoped keys
            // (mirrors Go's logic for ProcessDirect/cron).
            let session_key = if is_preset_session_key(&msg.session_key) {
                msg.session_key.clone()
            } else {
                route.session_key.clone()
            };

            info!(
                "[AgentLoop] Routed message: agent_id={}, session_key={}, matched_by={}",
                route.agent_id, session_key, route.matched_by
            );

            (route.agent_id, session_key)
        } else {
            // Fallback when no route resolver is configured (standalone mode).
            let agent_id = self
                .registry
                .as_ref()
                .and_then(|r| r.default_agent_id())
                .unwrap_or_else(|| "main".to_string());

            let peer = extract_peer(msg);
            let session_key = if is_preset_session_key(&msg.session_key) {
                msg.session_key.clone()
            } else {
                format!("{}:{}", msg.channel, peer)
            };

            info!(
                "[AgentLoop] Routed message (no resolver): agent_id={}, session_key={}",
                agent_id, session_key
            );

            (agent_id, session_key)
        };
        (agent_id, session_key)
    }

    /// Synchronous inbound gate (/ 真机揭的接线 bug，):
    /// 生产 pump（`run_bus_*`）原是纯串行消费者——`process_inbound_message`
    /// 把整个回合 await 到底才 recv 下一条消息，busy 闸门对用户消息永远
    /// 不可达（inbox 因此在真机上从未生效，只有单测手动占住 session
    /// 验证过）。Queue/Steer 模式下 pump 现在同步跑这个闸门（同 session
    /// 保序：忙时的第二条消息必见 busy → 入队/回执），回合在独立 task
    /// 里并发跑；Reject 模式维持原串行路径（行为零变化）。
    ///
    /// D-2（多会话并行清账）：忙时回绝的诚实留痕。被弹回
    /// （Reject）或因 inbox 满被拒（Queue/Steer）的消息此前零落盘——前端
    /// 切会话即「消失」，违反诚实失败契约。user 行 + 回绝回实行**成对**
    /// 落盘（无悬空 user 行，jsonl 轮次完整；重建上下文时模型能看到「这
    /// 条消息当时收到了、被回绝」）。同 process_admitted 早落盘块的物化
    /// 语义：首行落盘 = 会话物化 → emit_session_created。gate 是同步
    /// 分类点，落盘是同步文件写，不引入 async 面。
    fn persist_busy_refusal(
        &self,
        msg: &nemesis_types::channel::InboundMessage,
        session_key: &str,
        bounce: &str,
    ) {
        // 会话 jsonl 重写窗口（rewind/redo 机体以进闸
        // 时刻的快照整文件重写）内跳过落盘——此刻追加的留痕行会被截断
        // 静默吞掉（不在 undo 条目里，redo 无法恢复）。刻意取舍：瞬态
        // 回执照发（调用方不变），留痕的持久化让位于重写一致性；warn 保
        // 审计可见。窗口外 D-2 行为完全不变。
        if crate::chat_log::history_rewrite_active(session_key) {
            warn!(
                "[AgentLoop] 会话 jsonl 重写窗口进行中，忙时回绝留痕跳过（避免被截断吞行）: session_key={session_key}"
            );
            return;
        }
        let log_existed = Self::session_log_exists_before_append(session_key);
        let cron_job_id = msg.metadata.get("cron_job_id").map(|s| s.as_str());
        let cron_job_name = msg.metadata.get("cron_job_name").map(|s| s.as_str());
        crate::chat_log::append_chat_log_meta(
            session_key,
            "user",
            &msg.content,
            &crate::chat_log::ChatLogMeta {
                model: None,
                cron_job_id,
                cron_job_name,
                images: &[],
                file_changes: &[],
                deliverables: &[],
                checkpoint_turn: None, // 回绝消息不开始 turn，无 checkpoint 标记
                steer: false,
                work: None,

                source_node: None,
                system_notice: system_notice_of(msg),
                // 批 C ⑥：真人来源通道（busy 回绝的 user 行同款标记）。
                channel: Some(&msg.channel),
            },
        );
        crate::chat_log::append_chat_log_meta(
            session_key,
            "assistant",
            bounce,
            &crate::chat_log::ChatLogMeta {
                model: Some(&self.current_display_model()),
                cron_job_id,
                cron_job_name,
                images: &[],
                file_changes: &[],
                deliverables: &[],
                checkpoint_turn: None,
                steer: false,
                work: None,

                source_node: None,
                system_notice: None, // assistant 回实行正常气泡展示，无标记
                channel: None,
            },
        );
        if !log_existed {
            self.emit_session_created(session_key);
        }
        if let Some(ref store) = self.session_store {
            store.add_message(session_key, "user", &msg.content);
            store.add_message(session_key, "assistant", bounce);
        }
    }

    /// （snooze 排队）：排队回执落盘（system 行，单行**不**
    /// 成对——被排队的消息没有被拒绝，user 行由重放处理时的
    /// process_admitted 早落盘物化，此刻成对写会在恢复后复制 user 行）。
    /// 重写窗口内跳过（同 persist_busy_refusal 纪律——写了会被截断吞掉，
    /// warn 保审计可见；排队本体照常，pending sidecar 不受重写窗口影响）。
    fn persist_snooze_queue_receipt(&self, session_key: &str, receipt: &str) {
        if crate::chat_log::history_rewrite_active(session_key) {
            warn!(
                "[AgentLoop] 会话 jsonl 重写窗口进行中，snooze 排队回执跳过落盘: session_key={session_key}"
            );
            return;
        }
        crate::chat_log::append_chat_log(session_key, "system", receipt);
    }

    /// 闸门只做同步分类 + session 获取；async 处理（system/history/回合
    /// 本体）留给 tail。slash 命令在这里同步执行并短路（原路径在 busy
    /// 检查前同步返回；且命令可能有副作用，tail 不得重跑）。
    pub(crate) fn gate_inbound(&self, msg: &nemesis_types::channel::InboundMessage) -> GateOutcome {
        // 观测日志对全部消息保留（检查点 begin 已拆到
        // Admitted 构造点——非回合消息不再换 cur 指针）。
        self.log_gate_receipt(msg);

        // C1 绊线（msg_class 单轨 §10-9，2026-11-21 拍板）：Notice /
        // Instruction 到闸的两条健全性不变量，违规 = 生产者装配残缺/孤儿
        // 注入——不改路由（warn 观测面），semantic-assert panic 态（测试
        // harness 设 NEMESIS_BUS_SEMANTIC_ASSERT=panic|1|true，与 bus 检测
        // 网同键同语义）当场炸出。Continuation 不在射程（channel="system"
        // 自有路由臂，session_key 语义不同，且永不物化 user 行）。idle 准
        // 入路径上违反第 2 条会让 process_admitted 物化 user 行、凭空造出
        // 幻影会话（复活已删会话同族病灶），本绊线是它的观测哨；
        // busy/snooze 臂只 stash/排队不物化，违规同样响。
        if matches!(
            msg.msg_class,
            nemesis_types::channel::MsgClass::Notice(_)
                | nemesis_types::channel::MsgClass::Instruction(_)
        ) {
            let (_, gate_session_key) = self.route_message(msg);
            let panic_mode = matches!(
                std::env::var(nemesis_types::constants::SEMANTIC_ASSERT_ENV).as_deref(),
                Ok("panic") | Ok("1") | Ok("true")
            );
            if gate_session_key.is_empty() {
                let detail = format!(
                    "non-User class message with empty session_key (class={:?}, channel={}, sender={})",
                    msg.msg_class, msg.channel, msg.sender_id
                );
                if panic_mode {
                    panic!("[Gate] 语义断言失败：{detail} —— 内部消息生产者必须携带目标会话键");
                }
                warn!("[Gate] C1 绊线（warn 态）：{detail}");
            } else if !crate::chat_log::chat_log_exists(&gate_session_key) {
                let detail = format!(
                    "non-User class message targeting non-existent session (class={:?}, session_key={gate_session_key})",
                    msg.msg_class
                );
                if panic_mode {
                    panic!("[Gate] 语义断言失败：{detail} —— 孤儿注入会让 idle 准入物化幻影会话");
                }
                warn!("[Gate] C1 绊线（warn 态）：{detail}");
            }
        }

        // Route system messages.
        if msg.channel == "system" {
            // Cluster continuation — the pump handles via dispatch_continuation.
            if msg
                .sender_id
                .starts_with(nemesis_types::constants::CLUSTER_CONTINUATION_PREFIX)
            {
                let task_id =
                    &msg.sender_id[nemesis_types::constants::CLUSTER_CONTINUATION_PREFIX.len()..];
                debug!(
                    "[AgentLoop] Cluster continuation message intercepted, task_id={}",
                    task_id
                );
                return GateOutcome::Continuation(task_id.to_string());
            }
            // (devtool-upgrade)：后台 subagent 完成回灌 —— 与集群
            // 续行同构：同走 dispatch_continuation → run_continuation_turn
            // （快照加载 + 回主路续行 + 持久化 + 自清，全复用零新路径）。
            if msg
                .sender_id
                .starts_with(nemesis_types::constants::SUBAGENT_CONTINUATION_PREFIX)
            {
                let task_id =
                    &msg.sender_id[nemesis_types::constants::SUBAGENT_CONTINUATION_PREFIX.len()..];
                debug!(
                    "[AgentLoop] Background subagent continuation intercepted, task_id={}",
                    task_id
                );
                return GateOutcome::Continuation(task_id.to_string());
            }
            return GateOutcome::Ungated;
        }

        // History request.
        if let Some(request_type) = msg.metadata.get("request_type")
            && request_type == "history"
        {
            return GateOutcome::Ungated;
        }

        // /compact /clear — 会话维护命令。gate 同步短路点
        // 拿不到 instance（摘要 LLM 是 async），所以 mint 一个 Maintenance
        // outcome 交给 tail；会话在此获取（维护期间并发用户消息走 busy
        // 闸），尾巴负责释放。先于普通 slash 检查（维护命令有副作用，不是
        // 静态回复）。
        if let Some((kind, receipt)) = parse_maintenance_command(&msg.content) {
            let (_, session_key) = self.route_message(msg);
            if !self.try_acquire_session(&session_key) {
                return GateOutcome::Immediate {
                    agent_id: String::new(),
                    response: "⏳ 会话正在处理消息，本次 /compact /clear 已忽略，请稍后再试"
                        .to_string(),
                    // 瞬态回执：不落盘，前端不占行号锚。
                    occupies: Some(false),
                    // busy 期间发射 → 徽标帧（role=system 投影），终局回复
                    // 到场扫除；不以 assistant 身份误触发完成清算。
                    note_kind: Some("busy_receipt"),
                };
            }
            return GateOutcome::Maintenance {
                kind,
                session_key,
                receipt,
            };
        }

        // (devtool-upgrade): 用户直发远程编码任务派发——
        // `/build <task> repo:<node>`。先于精确匹配（带参形态与裸
        // `/build` 天然互斥）；会话在此获取（Maintenance 同款，防并发回
        // 合踩会话）。session_key 用 route_message 现取。
        if let Some((task_text, node_id)) = parse_user_dispatch(&msg.content) {
            let (_, session_key) = self.route_message(msg);
            if !self.try_acquire_session(&session_key) {
                return GateOutcome::Immediate {
                    agent_id: String::new(),
                    response: "⏳ 会话正在处理消息，本次远程派发已忽略，请稍后再试".to_string(),
                    // 瞬态回执：不落盘，前端不占行号锚。
                    occupies: Some(false),
                    // busy 期间发射 → 徽标帧（同 ⏳ 排队臂）。
                    note_kind: Some("busy_receipt"),
                };
            }
            return GateOutcome::UserDispatch {
                task_text,
                node_id,
                session_key,
            };
        }

        // (b) (devtool-upgrade): IM 审批卡回执短路——
        // `/approve <id>` / `/deny <id>`。真实裁决由 gateway 的审批回执
        // watcher（bus 订阅方）完成；loop 侧只做静态确认，**吞掉**这条
        // 消息不让 agent 对「同意 xxx」式回执起一轮无意义对话（裁决结果
        // 由 watcher 以显式消息回执到同一对话）。loop 无 pending 注册表，
        // 无效/过期 id 的诚实提示由 watcher 负责（「未找到待审批请求」）。
        if let Some(response) = parse_approval_reply(&msg.content) {
            return GateOutcome::Immediate {
                agent_id: String::new(),
                response,
                // 瞬态回执：不落盘，前端不占行号锚。
                occupies: Some(false),
                // slash 族静态确认：idle 时发射，无完成语义可误触，不改族。
                note_kind: None,
            };
        }

        // (devtool-upgrade): /plan /build — 模式切换命令。与普通
        // slash 同为 gate 同步短路（改的是 loop 级 RwLock，无 async），但要
        // 先于 handle_command_with_context（那是静态回复表，不带 chat_id，
        // 而模式切换要发布带路由信息的 ModeChanged 事件）。session_key 用
        // route_message 现取（/compact 臂同款）；无订阅者时空转是常态。
        if msg.content.trim() == "/plan" || msg.content.trim() == "/build" {
            let want = if msg.content.trim() == "/plan" {
                crate::types::AgentMode::Plan
            } else {
                crate::types::AgentMode::Build
            };
            let (agent_id, session_key) = self.route_message(msg);
            self.set_mode_with_event(want, &session_key, &msg.chat_id);
            // （项目 home 收编）：回执写明实际放行目录绝对路径
            // （绑定会话 = home/plans，项目会话 = 项目 agent home/plans，
            // 主会话 = workspace/plans）——切 plan 即知计划产物落哪，
            // 不用等一次拒绝回灌。
            let response = match want {
                crate::types::AgentMode::Plan => {
                    let plans = self
                        .plan_products_dir_for(&session_key)
                        .map(|d| d.display().to_string())
                        .unwrap_or_else(|| "<未配置>".to_string());
                    format!(
                        "✓ 已切换到 Plan 模式：文件修改类工具已停用（计划产物仅可写：{plans}）。\
                         请以文本形式呈现计划；完成规划后用 /build 切回。"
                    )
                }
                crate::types::AgentMode::Build => {
                    "✓ 已切换回 Build 模式：全量工具恢复。".to_string()
                }
            };
            return GateOutcome::Immediate {
                agent_id,
                response,
                // 瞬态回执：不落盘，前端不占行号锚。
                occupies: Some(false),
                // slash 族静态确认：idle 时发射，无完成语义可误触，不改族。
                note_kind: None,
            };
        }

        // 件4：`/discipline on|off [理由]` —
        // 纪律参与切换。与 /plan /build 同为 gate 同步短路（改 loop 级共享
        // 态，无 async）；会话键 route_message 现取（交互会话 = 会话键
        // 态）。off 带理由 → waive 入审计（`.discipline/waive-audit.jsonl`）。
        // 子系统未启用（总开关 false）→ 诚实提示，不改状态。
        let trimmed = msg.content.trim();
        if trimmed == "/discipline" || trimmed.starts_with("/discipline ") {
            let args = trimmed["/discipline".len()..].trim();
            let (sub, rest) = match args.split_once(char::is_whitespace) {
                Some((s, r)) => (s, r.trim()),
                None => (args, ""),
            };
            let (_, session_key) = self.route_message(msg);
            let Some(state) = self.discipline_state() else {
                return GateOutcome::Immediate {
                    agent_id: String::new(),
                    response: "ℹ️ 纪律模式未启用（config: agents.discipline.enabled=false）。\
                               打开后可用 `/discipline on` 进入、`/discipline off [理由]` 退出。"
                        .to_string(),
                    // 瞬态回执：不落盘，前端不占行号锚。
                    occupies: Some(false),
                    // slash 族静态确认：idle 时发射，无完成语义可误触，不改族。
                    note_kind: None,
                };
            };
            let response = match sub {
                "" | "on" => {
                    let already = state.set_interactive(&session_key);
                    if already {
                        "ℹ️ 本会话已处于纪律模式。".to_string()
                    } else {
                        format!(
                            "✓ 纪律模式已开启（本会话）：文件修改前需先写 {}/{}（六字段声明）；\
                             收尾时自动跑证伪命令（预算 2 次）。",
                            crate::discipline::DISCIPLINE_DIR,
                            crate::discipline::DECLARATION_FILE
                        )
                    }
                }
                "off" => {
                    let reason = if rest.is_empty() { None } else { Some(rest) };
                    state.clear_interactive(&session_key, reason);
                    match reason {
                        Some(why) => format!("✓ 纪律模式已退出（本会话）。理由已留痕：{why}"),
                        None => "✓ 纪律模式已退出（本会话）。".to_string(),
                    }
                }
                other => format!("Usage: /discipline [on|off [理由]]（未知子命令：{other}）"),
            };
            return GateOutcome::Immediate {
                agent_id: String::new(),
                response,
                // 瞬态回执：不落盘，前端不占行号锚。
                occupies: Some(false),
                // slash 族静态确认：idle 时发射，无完成语义可误触，不改族。
                note_kind: None,
            };
        }

        // Slash commands.
        if let Some(response) = self.handle_command_with_context(&msg.content, &msg.channel) {
            return GateOutcome::Immediate {
                agent_id: String::new(),
                response,
                // 瞬态回执：不落盘，前端不占行号锚。
                occupies: Some(false),
                // slash 族静态确认：idle 时发射，无完成语义可误触，不改族。
                note_kind: None,
            };
        }

        let (agent_id, session_key) = self.route_message(msg);

        // （snooze 排队，「暂停期入站消息=排队（恢复后
        // 投递）」）：暂停中的会话，turn 候选消息落 `.pending` sidecar，到
        // 期唤醒/手动恢复后由 replay hook 经 reinject 通道重放投递。管理
        // 动词（slash/maintenance/approval 回执/system/continuation）都已
        // 在上方短路，本闸只拦真正要开回合的消息——暂停是「不接新活」，
        // 不是「失联」。
        // - cron tick：静默排队（cron 无人类接收方，零回执零出站——
        //   Coalesced 同姿态）；超限/落盘失败同样静默（info 留痕）。
        // - 带章系统通告：静默排队（SnoozeQueued 同姿态——假 💤 回执 =
        //   bot「确认」一条没人发的消息，幻影通告同病灶；唤醒重放时
        //   metadata 随全量消息保真，再过闸按通告语义准入/stash）。
        // - 用户消息：排队 + 诚实回执（jsonl system 行 + Immediate 响应帧）。
        // - 超上限/落盘失败：诚实拒收（persist_busy_refusal 成对留痕，D-2
        //   同款——收不下的消息不能无痕消失）。
        if let Some((until, _note)) = crate::chat_log::session_snoozed_until(&session_key) {
            match crate::chat_log::append_session_pending(&session_key, msg) {
                Ok(n) => {
                    // msg_class 单轨分派（§8/§9 政策表）：识别键从旧 metadata
                    // 章（cron_job_id / system_notice）切换为 class（构造器
                    // 烤死，单一真相源；旧持久化条目在反序列化点经
                    // legacy_class_coerce 改判后再入闸）。
                    // - Instruction(CronTick)：同 job 合闸语义保留（job_id
                    //   仍读 metadata——ctx.rs 生产者保留 cron 簇章供
                    //   合闸/展示消费）。
                    // - 其余非 User class（Notice / 其他 Instruction /
                    //   Continuation 兜底臂）：静默 pending（假 💤 回执 =
                    //   bot「确认」一条没人发的消息，幻影通告同病灶——
                    //   通告与内部指令零回执不变量在暂停期同样成立）。
                    //   内容已在 pending sidecar，唤醒重放投递（全量消息
                    //   serde 往返保真，重放过闸按各自 class 准入）。
                    if let nemesis_types::channel::MsgClass::Instruction(
                        nemesis_types::channel::InstructionKind::CronTick,
                    ) = &msg.msg_class
                        && let Some(job_id) = msg.metadata.get("cron_job_id")
                    {
                        info!(
                            cron_job_id = %job_id,
                            "[AgentLoop] session snoozed — cron tick queued for wake delivery (session_key={session_key}, pending={n})"
                        );
                        return GateOutcome::Coalesced {
                            cron_job_id: job_id.clone(),
                        };
                    }
                    if !matches!(msg.msg_class, nemesis_types::channel::MsgClass::User) {
                        info!(
                            class = ?msg.msg_class,
                            "[AgentLoop] session snoozed — internal message queued silently for wake delivery (session_key={session_key}, pending={n})"
                        );
                        return GateOutcome::SnoozeQueued { session_key };
                    }
                    let receipt = format!(
                        "💤 会话暂停中（至 {until}）：消息已排队（第 {n} 条），恢复后自动投递。"
                    );
                    self.persist_snooze_queue_receipt(&session_key, &receipt);
                    info!(
                        "[AgentLoop] session snoozed — message queued (session_key={session_key}, pending={n})"
                    );
                    return GateOutcome::Immediate {
                        agent_id,
                        response: receipt,
                        // 落盘留痕：同正文已写 jsonl system 行（persist 前置）——
                        // 前端占行号锚（帧 role=assistant 但对应落盘行）。
                        occupies: Some(true),
                        // 落盘留痕族：非 busy 闸发射（暂停期入口），不改族。
                        note_kind: None,
                    };
                }
                Err(why) => {
                    warn!(
                        "[AgentLoop] session snoozed — pending queue refused message (session_key={session_key}): {why}"
                    );
                    // Err 臂 class 分派：cron tick 静默合闸（无接收方，
                    // Coalesced 同姿态）；其余非 User class 静默丢弃（弹回
                    // 一条「后台任务完成/系统指令」正是幻影通告根治的病灶），
                    // 响亮 warn 留丢失事实；User 诚实拒收（留痕不变）。
                    if let nemesis_types::channel::MsgClass::Instruction(
                        nemesis_types::channel::InstructionKind::CronTick,
                    ) = &msg.msg_class
                    {
                        let job_id = msg.metadata.get("cron_job_id").cloned().unwrap_or_default();
                        return GateOutcome::Coalesced {
                            cron_job_id: job_id,
                        };
                    }
                    if !matches!(msg.msg_class, nemesis_types::channel::MsgClass::User) {
                        warn!(
                            class = ?msg.msg_class,
                            "[AgentLoop] session snoozed — internal message dropped, pending refused (session_key={session_key}): {why}"
                        );
                        return GateOutcome::SnoozeQueued { session_key };
                    }
                    let bounce = format!("💤 会话暂停中且排队不可用，消息未接收：{why}");
                    self.persist_busy_refusal(msg, &session_key, &bounce);
                    return GateOutcome::Immediate {
                        agent_id,
                        response: bounce,
                        // 落盘留痕：bounce 行已成对落盘（user + assistant）——
                        // 前端占行号锚（本地回显对应用户行，本帧对应 bounce 行）。
                        occupies: Some(true),
                        // 落盘留痕族：非 busy 闸发射（暂停期入口），不改族。
                        note_kind: None,
                    };
                }
            }
        }

        // Session busy check — mode-aware:
        //   Reject: session-level busy disposition — immediate BUSY_MESSAGE
        //   bounce, WITH honest trace (user row + busy bounce row appended
        //   to chat_log; D-2 — bounced messages used to vanish
        //   without any trace). The pump no longer serializes on this mode.
        //   Queue/Steer: park the message in the session inbox instead of
        //   bouncing. The running turn claims it (steer: next LLM call; queue:
        //   turn end starts a new one with the head). Capacity-bounded with a
        //   clear receipt so the rule is discoverable.
        if !self.try_acquire_session(&session_key) {
            // msg_class 单轨分派（2026-11-21 msg_class 架构 §8，幻影通告
            // 根治的后续形态化）：busy 时非 User class 按政策表各走各臂，
            // 都不进入用户消息语义（排队 + ⏳ 回执 + 轮尾逐条物化 user 行
            // + 每条烧一轮 LLM——目标机 2026-11-21 事故：14 条后台构建通告
            // 连环排队、队列紧张软拒、claim 后幻影轮 usage 97→109）。
            // - Notice（events 唤醒 / durable loop / 审批续行 / turn 收口
            //   合并通告）：stash + 轮边界合并注入（claim_steer_messages
            //   通告 drain）；turn 收口残留由 drain_next_turn_queue 合成
            //   通告轮。空闲时照常 Admitted（通知条形态真轮，模型可跟进
            //   ——信息不丢）。
            // - Instruction（cron tick / WAL 续轮 / goals 轮注入 / 看板
            //   本地派发）：静默排队（零回执——⏳/Reject 弹回是用户消息
            //   语义，不作用内部指令）；Steer 不认领（指令必须开完整真轮，
            //   不塞插话槽）；cron 合闸照常。它们必须开真轮，Reject 模式
            //   也排队不弹回。
            // - Continuation：永不到达此处（channel="system" 在闸顶
            //   short-circuit；构造器烤死通道）。
            // 识别键 = msg_class（单一真相源；旧 metadata `system_notice`
            // 章退役，持久化旧行经 legacy_class_coerce 改判）。未来任何新
            // 内部注入点必须经构造器家族（notice/instruction/continuation，
            // nemesisbot post_agent::system_notice_inbound 是 notice 的
            // gateway 侧收编包装）发布——字面量 User 构造 + 内部形状标记
            // 会撞检测网（nemesis-bus 语义断言）。这是刻意的不变量。
            match &msg.msg_class {
                nemesis_types::channel::MsgClass::Notice(kind) => {
                    let len = msg.content.chars().count();
                    self.inbox.stash_notice(
                        &session_key,
                        crate::inbox::NoticeEntry {
                            kind: kind.clone(),
                            channel: msg.channel.clone(),
                            chat_id: msg.chat_id.clone(),
                            content: msg.content.clone(),
                        },
                    );
                    info!(
                        class = ?msg.msg_class,
                        session_key = %session_key,
                        "[AgentLoop] system notice stashed for turn-boundary merge (len={len})"
                    );
                    // 竞态孤儿封口：闸 busy 判定与回合尾巴（release + drain）
                    // 并行——若 stash 时回合恰已收尾且 drain 已过，stash 无人
                    // 排空。复查 busy：已空闲就地合成通告轮重注入（细节见
                    // kick_orphaned_notices_if_idle）。
                    self.kick_orphaned_notices_if_idle(&session_key);
                    return GateOutcome::NoticeStashed { session_key };
                }
                nemesis_types::channel::MsgClass::Instruction(_) => {
                    // 指令注入政策臂（§9 政策表）：cron 合闸（同 job 已有
                    // 排队中的 tick → 丢弃本 tick——触发间隔 < 轮时长时
                    // FIFO 无限积压防护；job_id 读 metadata，ctx.rs 生产者
                    // 保留 cron 簇章）；其余静默入 next_turn 队（Steer 不
                    // 认领：steer=false 恒定）。
                    if let nemesis_types::channel::MsgClass::Instruction(
                        nemesis_types::channel::InstructionKind::CronTick,
                    ) = &msg.msg_class
                        && let Some(job_id) = msg.metadata.get("cron_job_id")
                        && self.inbox.has_pending_cron_job(&session_key, job_id)
                    {
                        info!(
                            cron_job_id = %job_id,
                            "[AgentLoop] cron tick coalesced: same job already queued, dropping duplicate tick (session_key={})",
                            session_key
                        );
                        return GateOutcome::Coalesced {
                            cron_job_id: job_id.clone(),
                        };
                    }
                    // 逐字段拷贝重包装（不能走 user_ingress——会丢 class）：
                    // msg_class 原样透传，排队语义不改变消息类别。
                    let queued = crate::inbox::QueuedMessage {
                        msg: msg.clone(),
                        timestamp: chrono::Local::now().to_rfc3339(),
                        // （引入）：优先级随消息
                        // metadata 解析（单点 [`crate::inbox::priority_of`]）。
                        priority: crate::inbox::priority_of(msg),
                    };
                    // 指令只入 next_turn 队（steer=false——Steer 不认领），
                    // 零回执：排队事实由 claim 后真轮呈现，⏳ 帧 = 幻影
                    // 通告同病灶。
                    match self.inbox.enqueue_for_mode(&session_key, queued, false) {
                        crate::inbox::EnqueueOutcome::QueuedForNextTurn
                        | crate::inbox::EnqueueOutcome::QueuedForNextStep => {
                            // 入队后复查 busy——回合可能恰在本闸 busy 判定
                            // 与入队之间完成（竞态孤儿），就地 kick 排空，
                            // 防无限期滞留。
                            self.kick_orphaned_queue_if_idle(&session_key);
                            info!(
                                class = ?msg.msg_class,
                                "[AgentLoop] internal instruction queued silently for next turn: session_key={}",
                                session_key
                            );
                            return GateOutcome::InstructionQueued { session_key };
                        }
                        crate::inbox::EnqueueOutcome::Rejected
                        | crate::inbox::EnqueueOutcome::RejectedSoft => {
                            // 队满丢弃：零回执零弹回（同政策），响亮 warn
                            // 留丢失事实（生产者侧日志可查）。
                            warn!(
                                class = ?msg.msg_class,
                                session_key = %session_key,
                                "[AgentLoop] internal instruction DROPPED — queues full at busy gate (silent per policy)"
                            );
                            return GateOutcome::InstructionQueued { session_key };
                        }
                    }
                }
                nemesis_types::channel::MsgClass::Continuation => {
                    // 不可达（channel="system" 闸顶短路）；防御臂：按通告
                    // stash 同姿态处理（信息不丢，直通臂语义等价）。
                    debug!(
                        session_key = %session_key,
                        "[AgentLoop] continuation-class message reached busy gate (unexpected) — stashing as notice"
                    );
                    self.inbox.stash_notice(
                        &session_key,
                        crate::inbox::NoticeEntry {
                            // 防御臂无真实 kind：continuation 误达按 loop
                            // 类通告 stash（原语义就是 loop 续行族）。
                            kind: nemesis_types::channel::NoticeKind::Loop,
                            channel: msg.channel.clone(),
                            chat_id: msg.chat_id.clone(),
                            content: msg.content.clone(),
                        },
                    );
                    self.kick_orphaned_notices_if_idle(&session_key);
                    return GateOutcome::NoticeStashed { session_key };
                }
                nemesis_types::channel::MsgClass::User => {}
            }
            match self.concurrent_mode {
                ConcurrentMode::Reject => {
                    warn!(
                        "[AgentLoop] Session busy, returning busy message: session_key={}, mode={:?}",
                        session_key, self.concurrent_mode
                    );
                    // D-2（多会话并行清账）：诚实留痕（见
                    // persist_busy_refusal）——被弹回的消息此前零落盘。
                    self.persist_busy_refusal(msg, &session_key, BUSY_MESSAGE);
                    return GateOutcome::Immediate {
                        agent_id,
                        response: BUSY_MESSAGE.to_string(),
                        // 落盘留痕：bounce 行已成对落盘（user + assistant）——
                        // 前端占行号锚（本地回显对应用户行，本帧对应 bounce 行）。
                        occupies: Some(true),
                        // 落盘留痕族：live 帧与落盘 bounce 行须同渲染（assistant
                        // 气泡），改徽标会 live/历史分叉——有意不改（2026-11-20）。
                        note_kind: None,
                    };
                }
                ConcurrentMode::Queue | ConcurrentMode::Steer => {
                    // （cron 合闸已上移至 Instruction 政策臂，msg_class 单轨
                    // 2026-11-21：本臂现在只服务 User class——Notice/连续化/
                    // Instruction 都在上臂返回。旧 metadata cron_job_id 推断
                    // 退役：cron tick 经构造器烤死 CronTick class，合闸在
                    // 政策臂统一裁决（含 Reject 模式——旧形态 Reject 不合闸
                    // 直接弹回是政策漏洞）。
                    // 整体 clone 重包装（class 随行——不能走 user_ingress，
                    // 会丢 class；逐字段拷贝是 msg_class 之前的旧形态，
                    // 漏新字段就是漏 class，单点 clone 消灭该风险面）。
                    let queued = crate::inbox::QueuedMessage {
                        msg: msg.clone(),
                        timestamp: chrono::Local::now().to_rfc3339(),
                        // （引入）：优先级随消息
                        // metadata 解析（单点 [`crate::inbox::priority_of`]）。
                        priority: crate::inbox::priority_of(msg),
                    };
                    // Second-pass review fix: the `!`-prefix steer channel
                    // exists ONLY in Steer mode. Queue mode is pure
                    // queueing — enqueue_for_mode routes everything to
                    // next_turn when steer is disabled.
                    match self.inbox.enqueue_for_mode(
                        &session_key,
                        queued,
                        self.concurrent_mode == ConcurrentMode::Steer,
                    ) {
                        crate::inbox::EnqueueOutcome::QueuedForNextTurn => {
                            // 入队后复查 busy——
                            // 回合可能恰在本闸 busy 判定与入队之间完成
                            // （竞态孤儿），就地 kick 排空，防无限期滞留。
                            self.kick_orphaned_queue_if_idle(&session_key);
                            info!(
                                "[AgentLoop] Session busy — message queued for next turn: session_key={}",
                                session_key
                            );
                            return GateOutcome::Immediate {
                                agent_id,
                                response: "⏳ 当前正在处理上一条消息。你的消息已排队，将在本轮结束后继续处理。".to_string(),
                                // 瞬态回执：不落盘（排队消息的 user 行由重放
                                // 时物化，届时也无回声帧——前端本地回显已对账）。
                                occupies: Some(false),
                                // busy 期间发射 → 徽标帧（role=system 投影，
                                // 插话打断感根修）：完成清算（清 busy / 冻结
                                // 时间线 / 扫停止按钮）不触发；终局回复到场
                                // 由前端扫除。
                                note_kind: Some("busy_receipt"),
                            };
                        }
                        crate::inbox::EnqueueOutcome::QueuedForNextStep => {
                            self.kick_orphaned_queue_if_idle(&session_key);
                            info!(
                                "[AgentLoop] Session busy — steer message queued for in-turn injection: session_key={}",
                                session_key
                            );
                            return GateOutcome::Immediate {
                                agent_id,
                                response: "⚡ 已接收为紧急插话（消息以 ⚡ 开头），将在 AI 的下一步思考前注入。非紧急消息请去掉 ⚡ 标记排队等待。".to_string(),
                                // 瞬态回执：不落盘（插话 jsonl 行在注入时落，无回声帧
                                // ——前端本地回显已对账）。
                                occupies: Some(false),
                                // busy 期间发射 → 徽标帧（role=system 投影，
                                // 插话打断感根修，同 ⏳ 排队臂）：完成清算不
                                // 触发——回执不再打断中间流程 / 扫停止按钮，
                                // 注入时刻另有落盘 steer_inject 注记。
                                note_kind: Some("busy_receipt"),
                            };
                        }
                        crate::inbox::EnqueueOutcome::Rejected => {
                            warn!(
                                "[AgentLoop] Session busy and inbox full — message refused: session_key={}",
                                session_key
                            );
                            // D-2 同款诚实留痕：被拒绝的消息也要在历史里可
                            // 追溯（此前只有瞬态回执帧，切会话即「消失」）。
                            self.persist_busy_refusal(
                                msg,
                                &session_key,
                                "⏳ 排队已满，消息未能接收。请等当前任务完成后再发。",
                            );
                            return GateOutcome::Immediate {
                                agent_id,
                                response: "⏳ 排队已满，消息未能接收。请等当前任务完成后再发。"
                                    .to_string(),
                                // 落盘留痕：bounce 行已成对落盘（user + assistant）——
                                // 前端占行号锚（本地回显对应用户行，本帧对应 bounce 行）。
                                occupies: Some(true),
                                // 落盘留痕族：live 帧与落盘 bounce 行须同渲染
                                // （assistant 气泡），改徽标会 live/历史分叉——
                                // 有意不改（2026-11-20）。
                                note_kind: None,
                            };
                        }
                        crate::inbox::EnqueueOutcome::RejectedSoft => {
                            // （引入）：软水位拒
                            // 绝——未到硬上限，普通优先级暂缓；文案与「已满」
                            // 区分（用户可感知的信号不同：稍后重试大概率能进，
                            // 高优先级可用 metadata priority=high 走插队）。
                            warn!(
                                "[AgentLoop] Session busy and inbox soft-full — normal-priority message deferred: session_key={}",
                                session_key
                            );
                            const SOFT_FULL_MESSAGE: &str = "⏳ 队列紧张（即将满），你的消息暂未接收。请等当前任务完成后再发；高优先级消息可在发送时指定 priority=high 插队。";
                            self.persist_busy_refusal(msg, &session_key, SOFT_FULL_MESSAGE);
                            return GateOutcome::Immediate {
                                agent_id,
                                response: SOFT_FULL_MESSAGE.to_string(),
                                // 落盘留痕：bounce 行已成对落盘（同上）。
                                occupies: Some(true),
                                // 落盘留痕族：live 帧与落盘 bounce 行须同渲染
                                // （assistant 气泡），改徽标会 live/历史分叉——
                                // 有意不改（2026-11-20）。
                                note_kind: None,
                            };
                        }
                    }
                }
            }
        }

        // Create a cancellation token for this session (minted in the
        // gate so the spawned turn tail starts with everything the
        // pre-split monolith had at this point).
        let cancel_token = self.create_cancel_token(&session_key);
        // 检查点 begin 只在此处（真回合准入）发生——
        // session_key 已裁决，slash 回执/maintenance/busy 弹回/steer 插话/
        // system/continuation 都已在前面短路，不会换掉当前会话的 cur
        // 指针（运行中回合的变更快照归属稳定）。
        let cp_turn = self.begin_turn_checkpoint(msg, &session_key);
        GateOutcome::Admitted(TurnAdmission {
            agent_id,
            session_key,
            cancel_token,
            cp_turn,
        })
    }

    /// busy 判定与入队之间的竞态孤儿封口。闸的
    /// busy 分支里 try_acquire 失败与 enqueue_for_mode 之间是纯同步区间，
    /// 但多线程 runtime 上运行中回合的尾巴（release + drain）在另一个
    /// worker 并行——若它完整落在该区间内，消息入队时已无在途回合：drain
    /// 只挂在回合/维护/历史闸尾巴，队列无人排空，消息滞留到该会话下一条
    /// 消息到来（相对新消息顺序倒挂），无下一条则无限期滞留。入队成功后
    /// 复查 busy：已空闲 = 输掉竞态——就地走 drain 同款排空（transfer +
    /// claim head + reinject 重注入，泵随后按正常闸门重新准入；生产三处
    /// 接线 adapters/loop_manager/projects manager reinject_tx 恒 Some）。
    /// 未接线（standalone/测试）诚实留痕跳过——消息仍由下一回合尾巴排空，
    /// 与修复前行为一致，不回退。
    /// pub(crate)：bus.rs（兄弟模块）的续行交接排空臂复用（续行回主路 2026-11-12）。
    pub(crate) fn kick_orphaned_queue_if_idle(&self, session_key: &str) {
        if self.is_session_busy(session_key) {
            return; // 正常路径：在途回合的尾巴负责排空
        }
        let tx = self.reinject_tx.read().clone();
        let Some(tx) = tx else {
            warn!(
                "[AgentLoop] busy-race orphaned queue but reinject_tx unset (standalone/test) — left for next turn tail, session_key={}",
                session_key
            );
            return;
        };
        warn!(
            "[AgentLoop] busy-race: turn finished between busy check and enqueue — kicking orphaned queue, session_key={}",
            session_key
        );
        self.inbox.transfer_next_step_to_next_turn(session_key);
        // BUG-20261231-014：认领与 drain 同族统一（claim_head_by_mode 类
        // 谓词）。Reject 下指令类队首照常认领（补偿路径与正路同权），
        // User 头拒认领（破防守卫）；Queue/Steer 行为零变化。
        if let Some(head) = self.claim_head_by_mode(session_key) {
            let mut inbound = head.msg.clone();
            inbound.session_key = session_key.to_string();
            if let Err(e) = tx.try_send(inbound) {
                // 与 drain 的重注入失败语义一致：响亮留痕后丢弃（1024
                // 容量 vs inbox 8/会话下通道满不可达）。
                warn!(
                    "[AgentLoop] orphan kick re-inject failed (session_key={}, err={}) — message dropped",
                    session_key, e
                );
            }
        }
    }

    /// Ungated tail: system (non-continuation) + history-request handling
    /// (extracted verbatim from the pre-split monolith's early returns).
    pub(crate) async fn process_ungated(
        &self,
        msg: &nemesis_types::channel::InboundMessage,
    ) -> (String, String, Option<String>) {
        if msg.channel == "system" {
            let (resp, err) = self.process_system_message(msg).await;
            return (String::new(), resp, err);
        }

        // History request.
        if let Some(request_type) = msg.metadata.get("request_type")
            && request_type == "history"
        {
            self.handle_history_request(msg).await;
            return (String::new(), String::new(), None);
        }

        // The gate classified everything else; unreachable in practice.
        (String::new(), String::new(), None)
    }

    /// Admitted turn tail: preprocess → run turn → cleanup/release →
    /// inbox drain. The session is ALREADY acquired and the cancel token
    /// minted by `gate_inbound`; this fn owns release + reinject (the drain
    /// block runs unconditionally after the turn so an admitted session can
    /// never leak busy).
    pub(crate) async fn process_admitted(
        &self,
        msg: &nemesis_types::channel::InboundMessage,
        admission: TurnAdmission,
    ) -> (String, String, Option<String>) {
        let TurnAdmission {
            agent_id,
            session_key,
            cancel_token,
            cp_turn,
        } = admission;

        // busy 释放 RAII 化。回合体任何一点
        // panic（provider 响应解析/预处理/落盘/封印——工具执行已被
        // tool_dispatch 的 catch_unwind 单独包住，其余部分没有）展开时
        // 跳过尾巴 release，会话从此永久 busy：Reject 全拒、Queue/Steer
        // 排队到满，直到 agent 重启。守卫 drop 即释放；正常路径在原释放
        // 点显式 drop（= 旧 release_session），panic 路径由展开 Drop 兜底。
        let _busy_guard = SessionBusyGuard::new(self, &session_key);

        // 空闲态 steer 信号剥除——`⚡`/`!`/`！` 前缀是路由信
        // 号不是内容，busy 态的两条消费路径（回合内 claim / 迟到 transfer）
        // 都已剥标记，唯独空闲直进 turn 的第三条时序把标记字面量随内容送
        // 进模型：同一条消息因到达时机不同模型看到两个形态。这里 mode-aware
        // 补齐（仅 Steer 模式——Queue/Reject 下标记从来不是信号，busy 时
        // 同样不剥，两边一致保持字面量）；剥除走单一真相源
        // strip_steer_marker（剥一位：`!!x` → `!x`、`⚡⚡x` → `⚡x` 即字面
        // 标记转义，与 shell 惯例同构）。剥除在早落盘之前：jsonl user 行与
        // 模型所见同为无标记形态，不产生「历史带标记、上下文没有」的漂移。
        let raw = msg;
        let msg: std::borrow::Cow<'_, nemesis_types::channel::InboundMessage>;
        if self.concurrent_mode == ConcurrentMode::Steer
            && crate::inbox::is_steer_message(&raw.content)
        {
            let mut stripped = raw.clone();
            stripped.content = crate::inbox::strip_steer_marker(&stripped.content).to_string();
            msg = std::borrow::Cow::Owned(stripped);
        } else {
            msg = std::borrow::Cow::Borrowed(raw);
        }

        let voice_playback = msg.voice_playback.unwrap_or(false);

        // （聊天切会话竞态）：user 行落盘从 run_agent_loop_internal
        // 开头提前到本点——预处理（expand_at_files / fetch_url_media /
        // attach_turn_images）之前，「消息被系统接纳」即落盘。turn 进行中
        // （分钟级）用户切走路由再切回，前端 loadHistory 立即能拉到本轮
        // user 行；此前落盘点在预处理链之后（带图/@引用消息可达秒级），
        // 早切回读到空历史、无悬空占位（现象 B）。
        // 诚实取舍：此处 content 是原始文本（@ 未展开、图片未注记），
        // images 置空——带图消息的 chat_log user 行缺 images 字段，历史
        // 视图无图片 chip（instance / session_log 不受影响）。
        // HD「一轮 = jsonl 恰好 +2 行」不变量保持：行数与顺序不变，仅
        // user 行时点提前。cron 元数据在 gate 前已随 metadata 到位，照读。
        let cron_job_id = msg.metadata.get("cron_job_id").map(|s| s.as_str());
        let cron_job_name = msg.metadata.get("cron_job_name").map(|s| s.as_str());
        // ×self-heal 交互修复（agent-bench context_integrity 实证）：
        // 先物化 store 条目、再落 chat_log user 行。新会话若 store 内存+盘双缺失，
        // get_or_create_instance 会走 rebuild_from_chat_log 自愈重建——而 chat_log
        // 此刻已含本轮 user 行（下面的早落盘），重建把它回放进模型上下文，
        // run_with_trace 随后再 add 一次 → 首轮请求里用户消息出现两次，且随
        // turn 末 store 全量保存固化为整会话 off-by-one。get_or_create 内存命中
        // 即短路：先行物化 = 重建分支不可达；空条目只进内存不落盘（无垃圾文件）。
        if let Some(ref store) = self.session_store {
            let _ = store.get_or_create(&session_key);
        }
        {
            let log_existed = Self::session_log_exists_before_append(&session_key);
            crate::chat_log::append_chat_log_meta(
                &session_key,
                "user",
                &msg.content,
                &crate::chat_log::ChatLogMeta {
                    model: None,
                    cron_job_id,
                    cron_job_name,
                    images: &[],
                    file_changes: &[],
                    deliverables: &[],
                    checkpoint_turn: cp_turn,
                    steer: false,
                    work: None,

                    source_node: None,
                    system_notice: system_notice_of(&msg),
                    // 批 C ⑥：真人来源通道标记（IM vs Dashboard 分流统计
                    // 与风格读法的数据源；None = 未知通道不写键）。
                    channel: Some(&msg.channel),
                },
            );
            if !log_existed {
                // （预留）：会话首建即绑 principal（`{channel}/
                // {sender_id}`，映射统一定义）。只写不读——多租户闸不做，
                // 消费方出现前不得据它分叉行为；无主体来源（cron/heartbeat/
                // system）映射为空串，不落盘。
                let principal =
                    nemesis_types::channel::principal_for_channel(&msg.channel, &msg.sender_id);
                crate::chat_log::write_session_meta_principal(&session_key, &principal);
                self.emit_session_created(&session_key);
            }
        }

        // 系统注入行实时可见（2026-11-19）：注入消息（hook 提示词 / cron
        // tick / 后台唤醒）不走 WS chat.send 入站臂回声——loop 内部队列
        // 回灌绕过 web 入站咽喉，实时面此前只在重开面板（历史重载）才
        // 可见。落盘后补发事件，web pump 转 receive 帧（seq 入环，
        // chat.sync 断线重放同覆盖）。真人消息不发（入站臂已有回声，
        // 双发重复）；agent_event_tx 未装配（CLI / B 端 worker）= no-op。
        if let Some(kind) = system_notice_of(&msg)
            && let Some(tx) = self.agent_event_tx.read().as_ref()
        {
            let _ = tx.send(nemesis_types::agent::AgentEvent::SystemNotice {
                session_key: session_key.clone(),
                chat_id: msg.chat_id.clone(),
                content: msg.content.clone(),
                kind: kind.to_string(),
                cron_job_id: cron_job_id.map(|s| s.to_string()),
            });
        }

        // （@文件引用）：内联被引用文件内容。相对路径以 workspace 根为基准
        // 解析（与 read_file 同源，不再是 cwd 漂移基准）；安全闸与图片附加
        // 同一套管线（挂真实 SecurityPlugin 时 Layer 7 block_in_place，
        // multi_thread runtime 为生产前提——同注释）。
        let at_base = self
            .workspace_root
            .read()
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let processed_content = crate::message_preprocess::expand_at_files(
            &msg.content,
            &at_base,
            &msg.channel,
            #[cfg(feature = "security")]
            self.security.security_plugin.as_deref(),
            #[cfg(not(feature = "security"))]
            None,
        );
        // （多模态，goal）：统一图片附加——文本点名路径（检测）
        // + media 引用（落盘产物）统一过安全闸（8 层管线全跑）产出
        // **路径引用**；失败/拒绝诚实注明合并进轮次文本。注意：挂了真实
        // SecurityPlugin 时管线 Layer 7 会 block_in_place，须 multi_thread
        // runtime（gateway 生产 runtime 即是）。
        // URL media 先经 fetch_url_media 预取（SSRF 闸 + http-pool 下载 →
        // uploads 落盘改写为本地路径引用），再统一走同步附加链；失败注记随
        // 附加注记一并合并进轮次文本。
        // 会话资产区根（2026-11-16 污染修复）：session_homes_root 统一裁决
        // （项目 loop = 主 workspace，不再落项目目录）。会话资产区（2026-11-12）：
        // 不经 sessions.create 到达的会话在此惰性补分配。v3 批次 2（A1
        // 统一收口）：升级为全族定形入口（幂等——typed 锚齐全快路径零写入；
        // 主路径本点前首个 append 的内联定形已定型，此为兜底一致面）。None =
        // 存量平面（lenient）/ 不分配档 / 定形失败（内部 warn 留痕）：
        // 绑定会话的 URL 预取产物落自家 home/uploads，未绑定（存量 lenient /
        // 分配失败）落全局 workspace/uploads——行为零变化。
        let uploads_base = self.session_homes_root();
        let _ = crate::session_home::get_or_create_session_home(&session_key);
        let uploads_dir = crate::session_home::resolve_session_home(&uploads_base, &session_key)
            .map(|h| nemesis_path::resolve_uploads_dir_in_home(&h))
            .unwrap_or_else(|| nemesis_path::resolve_uploads_dir_in_workspace(&uploads_base));
        let (media_for_attach, url_notes) = crate::image_attach::fetch_url_media(
            &msg.media,
            &uploads_dir,
            #[cfg(feature = "security")]
            self.security
                .security_plugin
                .as_deref()
                .and_then(|p| p.ssrf_guard()),
            #[cfg(not(feature = "security"))]
            None,
        )
        .await;
        // 超限图片降采样开关（默认开）——产物落同一 uploads 目录（TTL 复用）。
        let downscale_dir = self.current_image_downscale().then(|| uploads_dir.clone());
        let attach = crate::image_attach::attach_turn_images(
            &processed_content,
            &media_for_attach,
            self.workspace_root.read().as_deref(),
            downscale_dir.as_deref(),
            &msg.channel,
            #[cfg(feature = "security")]
            self.security.security_plugin.as_deref(),
            #[cfg(not(feature = "security"))]
            None,
        );
        let processed_content = attach.merge_into_text(processed_content);
        let processed_content = crate::image_attach::AttachOutcome {
            attached: Vec::new(),
            notes: url_notes,
        }
        .merge_into_text(processed_content);
        let image_refs = attach.ref_strings();
        // PLAN 234 C4 配套：早落盘 user 行彼时引用未产出（见上方早落盘
        // 注释），现原位回补 `images`——fork 复制 / self-heal 重建据行内
        // images 还原 image_refs（F-E 语义）；缺 = 分叉会话带图上下文
        // 凭空丢失（实锤：源 store 有图、fork store 无图、续问 NO_IMAGE）。
        crate::chat_log::patch_last_user_row_images(&session_key, &image_refs);
        // per-fire tool-round budget set by the gateway cron fire
        // handler from the job's max_rounds payload. Absent/unparsable → None
        // → the turn runs under the global max_turns.
        let cron_max_rounds = msg
            .metadata
            .get("cron_max_rounds")
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|v| *v > 0);
        // 本轮客户端上报的打开文件进 per-turn 状态（渲染在 build_messages
        // 的 merged digest；出轮即清——与下方 run 后的 remove 词法配对，cron/
        // heartbeat/continuation 等非 process_admitted 路径天然读不到）。
        // 按 session_key 分桶（BUG-20261125-068，BUG-20261120-013 同族）：
        // V5 泵跨会话并发 turn 各写各键，loop 级单槽会被并发会话覆写/误清。
        let open_files = nemesis_types::channel::open_files_from_metadata(&msg.metadata);
        let wf_edit = nemesis_types::channel::workflow_edit_from_metadata(&msg.metadata);
        self.pending_open_files
            .lock()
            .insert(session_key.clone(), open_files);
        // 对话生成：workflow_edit 注入目标同款 per-turn + 分桶生命周期。
        // 本轮不带 → remove 本会话上一轮残留（per-turn 语义）。
        match wf_edit {
            Some(target) => {
                self.pending_workflow_edit
                    .lock()
                    .insert(session_key.clone(), target);
            }
            None => {
                self.pending_workflow_edit.lock().remove(&session_key);
            }
        }
        let result = self
            .run_agent_loop_internal(
                &session_key,
                &processed_content,
                &msg.channel,
                &msg.chat_id,
                voice_playback,
                &cancel_token,
                cron_job_id,
                cron_job_name,
                cron_max_rounds,
                &image_refs,
            )
            .await;

        // Clean up cancellation token and release session.
        self.remove_cancel_token(&session_key);
        // release 经守卫 Drop（与旧显式 release_session 等价；panic 展开
        // 路径由守卫兜底，见上方注）。必须在 drain 之前
        // ——重注入的队首要能通过 gate 的 busy 判定拿到会话。
        drop(_busy_guard);
        // turn 收尾封印——本 turn 声明过的每个
        // 变更路径读现盘内容哈希，作为「变更后指纹」记进该 turn 的
        // checkpoint（rewind 冲突预检的比对基线）。无 store / 无 turn
        // （cp_turn None）= no-op；幂等。放 release 之后：封印只读盘 + 写
        // 自己的 JSON 索引，不参与会话 busy 语义。bus 泵与 inline 两条路径
        // 都经 process_admitted，一处封印全覆盖。
        if let Some(turn) = cp_turn
            && let Some(cp) = self.security.checkpoint_store.read().as_ref()
        {
            cp.seal_turn(turn);
        }
        // 轮结束清本会话打开文件状态（与上方 set 词法配对，防跨轮陈旧泄
        // 漏；按 session_key 分桶——只清本会话键，不动并发中其他会话）。
        self.pending_open_files.lock().remove(&session_key);
        // 对话生成：轮结束清本会话 workflow_edit 目标（同款配对）。
        self.pending_workflow_edit.lock().remove(&session_key);

        // post-turn inbox handling：单一真相源在
        // `drain_next_turn_queue`（steer 转回 + 队首重注入 + 空队列清理）。
        // 真模型验证发现：此块此前只存在于本尾部，/compact
        // /clear 与 /build 派发尾巴只释放会话不排空——维护期间排队的消息
        // 永久滞留 next_turn。提取为共享方法供三处尾巴对称调用。
        self.drain_next_turn_queue(&session_key).await;

        match result {
            Ok(response) => (agent_id, response, None),
            Err(e) => (agent_id, String::new(), Some(e)),
        }
    }

    /// 轮尾收件箱排空：`process_admitted` / Maintenance（/compact
    /// /clear）/ UserDispatch（/build）三类尾巴共用的统一定义。
    ///   - 未消费的 next-step（steer）消息一律转回 next-turn 队列——取消的
    ///     轮与「逃逸舱没赶上」的正常轮同语义（second-pass review fix），
    ///     转出即成为下一轮输入，不丢失、不陈旧。
    ///   - 已完成轮若有排队 next-turn 消息：取队首经正常入站路径重注入
    ///     （fresh busy acquire），会话此时已释放，天然串行于本轮之后。
    ///
    /// 真模型验证发现：此前此块只存在于 process_admitted 尾部，
    /// 分钟级维护（LLM 摘要）与远程派发（RPC ACK 等待）期间排队的消息在
    /// 维护/派发尾巴 release_session 后永久滞留 next_turn——直到下一条
    /// 新消息到来才被捎带排空（相对新消息顺序失真），无新消息则永不处理
    /// （真实模型 /compact 观察中滞留 >20 分钟）。提取为共享方法三处接线。
    /// BUG-20261231-014：模式×类认领谓词（drain 与 kick 单一真相源）。
    /// Queue/Steer 恒真（认领行为零变化）；Reject 放行非 User 类——指令类
    /// 政策臂「Reject 模式也排队不弹回」承诺排队必可消费；User 头拒认领
    /// （弹回契约不变式；正常不可达态，破防守卫）。
    fn mode_claimable(&self, class: &nemesis_types::channel::MsgClass) -> bool {
        match self.concurrent_mode {
            ConcurrentMode::Queue | ConcurrentMode::Steer => true,
            ConcurrentMode::Reject => !matches!(class, nemesis_types::channel::MsgClass::User),
        }
    }

    /// 队首按模式谓词认领（[`Self::mode_claimable`] × inbox 条件认领）。
    fn claim_head_by_mode(&self, session_key: &str) -> Option<crate::inbox::QueuedMessage> {
        self.inbox
            .claim_next_turn_head_if(session_key, |m| self.mode_claimable(&m.msg.msg_class))
    }

    pub(crate) async fn drain_next_turn_queue(&self, session_key: &str) {
        self.inbox.transfer_next_step_to_next_turn(session_key);
        // 通告收口 drain（2026-11-21 幻影通告根治）：busy 期间 stash 的
        // 通告若在最后一个轮边界之后到达（纯文本收尾段无 claim 点可注），
        // turn 尾在此合成一条合并通告消息走重注入链（与队首 claim 同机理
        // ——release 已先行，泵按正常闸门重新准入：空闲 = 通知条形态通告
        // 轮；竞态再入 busy = 通告闸 re-stash + orphan kick 兜底，无滞留
        // 无丢失）。模式无关：通告轮不是排队用户消息，照常合成（队列头
        // 部认领的类谓词见 claim_head_by_mode，BUG-20261231-014）。
        if let Some(merged) = self.inbox.drain_notices_merged(session_key) {
            info!(
                session_key = %session_key,
                len = merged.content.chars().count(),
                "[AgentLoop] turn-end notice drain: synthesizing merged notice turn"
            );
            self.synthesize_notice_turn(session_key, merged).await;
        }
        // BUG-20261231-014：队首认领从「Queue|Steer 模式闸」改为类谓词认领
        // （claim_head_by_mode）。旧闸是 2026-09-23 monolith 遗留（彼时
        // Reject 弹回一切、队列只服务 Queue/Steer）；2026-11-21 msg_class
        // 政策臂却在 Reject 模式把指令类刻意排队（「Reject 模式也排队不
        // 弹回」）——闸与政策矛盾：busy 期间入队的指令（cron tick/goals/
        // WAL/看板本地派发）轮尾永不认领成死信，且 has_pending_cron_job
        // 见滞留 tick 会合闸掉后续同 job tick（双重丢失）。Reject 队列
        // 不变式只会有指令类（User 闸臂弹回、hook prompt 走 run_loop 诚实
        // 跳过臂），User 头 = 破防拒认领；Queue/Steer 谓词恒真 = 行为零
        // 变化。kick_orphaned_queue_if_idle 同族统一走谓词。
        if let Some(head) = self.claim_head_by_mode(session_key) {
            info!(
                "[AgentLoop] processing queued next-turn message: session_key={}, len={}",
                session_key,
                head.msg.content.len()
            );
            // REVIEW FIX: re-inject the queued head into the
            // agent's own inbound mpsc (the same one `run_bus_*`
            // consumes) instead of recursing inline. The normal consumer
            // then applies the SAME post-processing as any other message:
            // [rpc:{cid}] correlation prefix, sent_in_round check+clear,
            // error → "Error processing message" + capture flush, and
            // meta.model. The previous inline recursion published the
            // reply raw — an rpc-channel queued reply lost its prefix
            // (RPCChannel::send drops unprefixed replies) and a FAILED
            // queued turn produced no user-visible output at all.
            // (full review): the queued message wraps the ORIGINAL
            // InboundMessage whole (round-5), so replaying is a clone
            // with only the session_key normalized to this queue's key.
            //
            // NOT bus.publish_inbound (broadcast): that would re-match
            // workflow message-triggers for an already-matched message
            // (double firing). The agent's private mpsc has no other
            // subscriber.
            //
            // try_send (never a blocking await on a full channel from
            // inside the sole consumer task): capacity 1024 vs inbox cap
            // 8/session makes a full channel unreachable in practice; on
            // the theoretical overflow the message is logged and dropped
            // rather than deadlocking the loop.
            let mut inbound = head.msg.clone();
            inbound.session_key = session_key.to_string();
            let reinject = self.reinject_tx.read().clone();
            match reinject {
                Some(tx) => {
                    if let Err(e) = tx.try_send(inbound) {
                        // No consumer (standalone/tests without run_bus)
                        // or channel full — surface loudly either way.
                        warn!(
                            "[AgentLoop] failed to re-inject queued message (session_key={}, err={}) — message dropped",
                            session_key, e
                        );
                    }
                }
                None => {
                    // Standalone mode / tests without the mpsc wired:
                    // process inline as before so the message is not
                    // silently lost, with the error path at least
                    // converted to a user-visible reply.
                    warn!(
                        "[AgentLoop] reinject_tx not set — processing queued message inline (post-processing skipped), session_key={}",
                        session_key
                    );
                    let fut = Box::pin(self.process_inbound_message(&inbound));
                    let (_id2, resp2, err2, occ2) = fut.await;
                    let content = match err2 {
                        Some(e) => format!("Error processing message: {}", e),
                        None => resp2,
                    };
                    if !content.is_empty()
                        && let Some(ref tx) = self.outbound_tx
                    {
                        let outbound = nemesis_types::channel::OutboundMessage {
                            channel: head.msg.channel.clone(),
                            chat_id: head.msg.chat_id.clone(),
                            content,
                            message_type: String::new(),
                            meta: nemesis_types::channel::OutboundMeta {
                                model: None,
                                session_key: Some(session_key.to_string()),
                                source_node: None,
                                task_id: None,
                                note_kind: None,
                                sync_via: None,
                                // 队列重处理 = 终局形态（排队消息都是普通
                                // 任务文本，重处理时 busy 忽略类 slash 已
                                // 被 Immediate 短路不排队）→ false。legacy
                                // 直调方生产不实例化（tests / 排队 inline
                                // 回退），泵路径经 finish_message 打标。
                                receipt: false,
                                // 闸门重分类的帧占行真相随行（行号锚漂移
                                // 根修）：落盘回执 Some(true)、瞬态回执
                                // Some(false)、终局回复 None（旧规则）。
                                occupies: occ2,
                            },
                        };
                        let _ = tx.send(outbound).await;
                    }
                }
            }
        }
        // Drop empty queues (housekeeping; keeps the map bounded).
        // 通告感知（2026-11-21）：stash 非空不 clear——清了=刚 stash 的
        // 通告静默丢失（本 fn 与 gate stash 并行，清空窗口内新 stash
        // 真实可能）。BUG-20261231-014 起无条件跑（Reject 认领臂同享）。
        if self.inbox.pending(session_key) == (0, 0) && !self.inbox.has_notices(session_key) {
            self.inbox.clear(session_key);
        }
    }

    /// 合并通告 → 合成 InboundMessage → 重注入。通告轮的准入形态：元数据
    /// 带回 `system_notice` 标记（空闲准入 = user 行带 system_notice 键，
    /// 前端通知条渲染 + 模型照常拿到内容；竞态再入 busy = 通告闸
    /// re-stash 原样合并，无丢失）。reinject_tx 缺失（standalone/测试）=
    /// inline 走 process_inbound_message（与 drain 队首 claim 的 inline
    /// 回退同语义）。
    pub(crate) async fn synthesize_notice_turn(
        &self,
        session_key: &str,
        merged: crate::inbox::NoticeMerge,
    ) {
        let inbound = Self::build_merged_notice_message(session_key, &merged);
        let reinject = self.reinject_tx.read().clone();
        match reinject {
            Some(tx) => {
                if let Err(e) = tx.try_send(inbound) {
                    // 与 drain 的重注入失败语义一致：响亮留痕（1024 容量
                    // 下通道满不可达，失败=无消费者）。
                    warn!(
                        "[AgentLoop] notice turn re-inject failed (session_key={}, err={}) — merged notices dropped",
                        session_key, e
                    );
                }
            }
            None => {
                warn!(
                    "[AgentLoop] reinject_tx not set — processing merged notice inline (post-processing skipped), session_key={}",
                    session_key
                );
                Box::pin(self.process_inbound_message(&inbound)).await;
            }
        }
    }

    /// 通告闸竞态孤儿封口（kick_orphaned_queue_if_idle 同款机理）：
    /// 闸的 busy 判定与运行中回合的尾巴（release + drain）在不同 worker
    /// 并行——若通告 stash 落在尾巴 drain **之后**（drain 已过、release
    /// 未至/刚至），stash 无人排空，滞留到该会话下一条消息（顺序倒挂）
    /// 或无限期。stash 后复查 busy：已空闲 = 输掉竞态，就地 drain +
    /// 合成通告轮重注入。sync fn（gate 内调用）——无 inline 回退，
    /// reinject_tx 缺失诚实留痕留 stash（下一回合尾巴兜底，与队列
    /// orphan 未接线同语义）。
    pub(crate) fn kick_orphaned_notices_if_idle(&self, session_key: &str) {
        if self.is_session_busy(session_key) {
            return; // 正常路径：在途回合的边界/尾巴负责 drain
        }
        let tx = self.reinject_tx.read().clone();
        let Some(tx) = tx else {
            warn!(
                "[AgentLoop] busy-race orphaned notices but reinject_tx unset (standalone/test) — left for next turn tail, session_key={}",
                session_key
            );
            return;
        };
        if let Some(merged) = self.inbox.drain_notices_merged(session_key) {
            warn!(
                "[AgentLoop] busy-race: turn finished between busy check and notice stash — kicking notice turn, session_key={}",
                session_key
            );
            let inbound = Self::build_merged_notice_message(session_key, &merged);
            if let Err(e) = tx.try_send(inbound) {
                warn!(
                    "[AgentLoop] notice orphan kick re-inject failed (session_key={}, err={}) — merged notices dropped",
                    session_key, e
                );
            }
        }
    }

    /// 合成通告轮消息（单一构造点：synthesize/kick 两臂共用）。路由 =
    /// 最后一条通告的来源（回复回到通告来自的通道）；文本加合并框注；
    /// class = Notice(Merged)（空闲准入的通知条渲染 + 竞态再入 busy 的
    /// re-stash 识别都读 class，同键闭环；旧 `system_notice=merged` 章
    /// 退役——构造器烤死 class，落盘旧行的章由显示面兜底读）。
    fn build_merged_notice_message(
        session_key: &str,
        merged: &crate::inbox::NoticeMerge,
    ) -> nemesis_types::channel::InboundMessage {
        nemesis_types::channel::InboundMessage::notice(
            nemesis_types::channel::NoticeKind::Merged,
            &merged.channel,
            &merged.chat_id,
            session_key,
            crate::inbox::frame_merged_notices(&merged.content),
        )
    }

    // -----------------------------------------------------------------------
    // System message routing
    // -----------------------------------------------------------------------

    /// Get or create the busy state for a session.
    /// Mirrors Go's `getSessionBusyState()`.
    pub fn get_session_busy_state(&self, session_key: &str) -> (bool, usize) {
        let map = self.session_busy.lock();
        match map.get(session_key) {
            Some(state) => (state.busy, state.queue_length),
            None => (false, 0),
        }
    }

    /// Try to acquire a session for processing.
    /// Returns true if acquired, false if busy (and queue is full in queue mode).
    /// Mirrors Go's `tryAcquireSession()`.
    pub fn try_acquire_session(&self, session_key: &str) -> bool {
        // 锁内只做状态转移，事件发布在锁外（send 回调不持锁）。
        let acquired = {
            let mut map = self.session_busy.lock();
            let state = map.entry(session_key.to_string()).or_default();

            if !state.busy {
                state.busy = true;
                true
            } else {
                // Session is busy — reject HERE. Queueing is NOT done at this layer:
                // the old Queue path incremented queue_length WITHOUT storing the
                // message, and release_session kept busy while queue_length>0 → the
                // session could deadlock (no turn ever acquires to drain the
                // counter). Busy-queueing lives in `crate::inbox` (FIFO per session),
                // driven by `gate_inbound`'s busy branch — reachable since 's
                // gate-in-pump restructure (the gate runs before the turn task is
                // spawned, so a busy session is detected while its turn is still
                // running). (queue_length stays 0, so release_session naturally sets
                // busy=false.)
                let _ = self.concurrent_mode;
                false
            }
        };
        // busy=true 只在真实翻转时发（已被占用拒入不重复发）。
        if acquired {
            self.emit_session_busy_changed(session_key, true);
        }
        acquired
    }

    /// Release a session after processing.
    /// Returns true if there are queued requests remaining.
    /// Mirrors Go's `releaseSession()`.
    ///
    /// 完全释放（无排队）时**摘除条目**（BUG-20261113-170）：此前只置
    /// `busy=false` 留条目在场，每个 admit 过的会话都留下一条死条目直到
    /// 进程重启——24/7 网关下按会话数无界累积。所有读路径
    /// （`get_session_busy_state`/`is_session_busy`/`session_queue_length`）
    /// 对缺席键都回落默认值 (false, 0) / 0，摘除后观测等价；排队路径
    /// （queue_length > 0）条目保留不动。
    pub fn release_session(&self, session_key: &str) -> bool {
        // 锁内只做状态转移，事件发布在锁外。
        let has_queued = {
            let mut map = self.session_busy.lock();
            let has_queued = match map.get_mut(session_key) {
                Some(state) if state.queue_length > 0 => {
                    state.queue_length -= 1;
                    // Keep busy since there are queued requests.
                    true
                }
                Some(_) | None => false,
            };
            if !has_queued {
                map.remove(session_key);
            }
            has_queued
        };
        if !has_queued {
            // 无排队 = 条目已摘除 = 会话回空闲，发 busy=false。条目本就
            // 不在（estop 已 clear / 防御性重复释放）时也发——幂等，前端
            // 按值合并无害，还兜住强停竞态下的徽标退场。
            self.emit_session_busy_changed(session_key, false);
        }
        has_queued
    }

    /// Check whether a session is currently busy.
    pub fn is_session_busy(&self, session_key: &str) -> bool {
        let map = self.session_busy.lock();
        map.get(session_key).is_some_and(|s| s.busy)
    }

    /// Get the queue length for a session.
    pub fn session_queue_length(&self, session_key: &str) -> usize {
        let map = self.session_busy.lock();
        map.get(session_key).map_or(0, |s| s.queue_length)
    }

    /// 会话历史闸：WSAPI 破坏性会话操作
    /// （消息级回退/撤销/重做、chat.compact/clear、sessions.clear/delete）
    /// 的真互斥入口。旧的「`is_session_busy` peek 后直接动手」存在
    /// check-then-act 窗口——检查与落盘之间新消息可被正常 admit（gate 只
    /// 认 session_busy 旗标，peek 不置位），在飞回合把行写进 jsonl，随后
    /// 的截断按**陈旧行快照**落盘，新行被静默截丢（不在 undo 条目里，
    /// redo 无法恢复；唯一残迹是 event ledger 差集）。
    ///
    /// 本方法把 peek 升级为真 acquire：持有期间该会话的新消息走
    /// gate_inbound 的 busy 分支（queue/steer 排队、reject 诚实拒绝），
    /// 与 turn 生命周期互斥；操作完成（含错误路径，guard RAII 兜 panic）
    /// 后释放并 [`Self::drain_next_turn_queue`] 排空持闸期间排队的消息。
    /// 与 slash 维护路径（Maintenance outcome 先 acquire 再进尾巴）语义
    /// 对齐——两入口不再有闸差异。
    pub async fn under_history_gate<T, F, Fut>(
        &self,
        session_key: &str,
        verb: &str,
        op: F,
    ) -> Result<T, String>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T, String>>,
    {
        // 集群续行在途检查。续行回调走 dispatch_continuation
        // （inline/spawned）不经 session_busy——session_busy 只覆盖轮次生命
        // 周期；而续行最终落库会 append chat_log + 保存会话，与截断/回退
        // 竞争（redo 行数守卫被续行新行击穿；append 撞 truncate rename =
        // 行写进幽灵文件静默丢）。两个在途窗口（快照在册 / 执行中）任一
        // 命中即诚实拒绝。
        if let Some(cm) = &self.continuation_manager
            && cm.has_inflight_work(session_key).await
        {
            return Err(format!(
                "该会话有集群任务在途（快照等待回调或续行执行中），请等任务完成后再{verb}"
            ));
        }
        if !self.try_acquire_session(session_key) {
            return Err(format!("会话正在处理消息，请等当前回合完成后再{verb}"));
        }
        let _guard = SessionBusyGuard {
            loop_ref: self,
            session_key: session_key.to_string(),
        };
        let out = op().await;
        drop(_guard);
        self.drain_next_turn_queue(session_key).await;
        out
    }

    /// dashboard visibility: one-call snapshot of a session's inbox
    /// state for the `agent.inbox_status` WSAPI command. Read-only — claims
    /// and transfers stay exclusively in the turn lifecycle paths.
    pub fn inbox_status(&self, session_key: &str) -> crate::inbox::InboxStatus {
        let (next_turn, next_step) = self.inbox.pending(session_key);
        crate::inbox::InboxStatus {
            next_turn,
            next_step,
            capacity: self.inbox.capacity(),
            busy: self.is_session_busy(session_key),
            mode: match self.concurrent_mode {
                ConcurrentMode::Reject => "reject",
                ConcurrentMode::Queue => "queue",
                ConcurrentMode::Steer => "steer",
            },
        }
    }

    /// 等待队列只读快照访问器（2026-11-24 资源看板「等待队列」气泡）：
    /// 委托 `Inbox::peek`，字段私有（resource_providers 跨模块消费所需）。
    /// 只读——消费链 claim/transfer/clear 语义零变化。
    pub(crate) fn inbox_peek(&self, session_key: &str) -> crate::inbox::QueuePeek {
        self.inbox.peek(session_key)
    }

    /// 等待队列单条摘除（2026-11-27 资源看板「逐条删除」）：委托
    /// [`Inbox::remove_entry`]——身份复核 + A3 镜像写穿（删后重启不复活）。
    /// pub 面（`session.queue_remove` WSAPI 直调，`inbox_peek` 的写侧兄弟）。
    pub fn inbox_remove(
        &self,
        session_key: &str,
        queue: crate::inbox::QueueKind,
        index: usize,
        expect_sender: &str,
        expect_timestamp: &str,
    ) -> Result<(usize, usize), crate::inbox::QueueRemoveError> {
        self.inbox
            .remove_entry(session_key, queue, index, expect_sender, expect_timestamp)
    }

    /// 测试支撑：共享 inbox 句柄——跨 crate（nemesis-web）
    /// 测试播种队列条目用（crate 内测试直引私有字段即可，无需此访问器）。
    /// doc-hidden：非公开 API 承诺，仅供测试生态使用，运行时路径不得依赖。
    #[doc(hidden)]
    pub fn inbox_handle(&self) -> crate::inbox::SharedInbox {
        self.inbox.clone()
    }

    // -----------------------------------------------------------------------
    // Session cancellation
    // -----------------------------------------------------------------------

    /// Cancel an in-progress session by session_key.
    ///
    /// If the session is currently being processed by the LLM loop, this
    /// triggers the cancellation token, causing the loop to break at the
    /// next check point (after the current LLM call or tool execution).
    ///
    /// Returns true if a cancellation token was found and cancelled.
    pub fn cancel_session(&self, session_key: &str) -> bool {
        if let Some(token) = self.cancel_tokens.get(session_key) {
            token.cancel();
            // 审批等待联动（B 批待办 2-③）：turn 取消 → 该会话在途审批卡
            // 立即以拒绝收场（drain 送拒绝裁决唤醒阻塞中的裁决等待）→
            // 工具不执行；迟到批准只落台账幂等记账（先到先得落空），
            // 不再产生执行效果。槽空（无审批面形态：CLI/测试 stub）=
            // no-op。estop 全量清理（gateway watcher）与会话 clear 定向
            // 清理（chat.rs）是另两个独立挂点，走同一 responder 槽。
            if let Some(responder) = self.approval_responder() {
                let closed = responder.resolve_orphans_for_session(session_key, "turn cancelled");
                if closed > 0 {
                    info!(
                        "[AgentLoop] session cancel closed {} pending approval card(s): {}",
                        closed, session_key
                    );
                }
            }
            // 提问等待联动（Phase 5 A3）：同审批 drain 语义——该会话
            // pending 提问以 Cancelled 强制了结（question 工具醒来按
            // 「停止」语义处理）。槽空 = trait 默认 no-op（返回 0）。
            if let Some(responder) = self.question_responder() {
                let closed = responder.cancel_session_questions(session_key, "turn cancelled");
                if closed > 0 {
                    info!(
                        "[AgentLoop] session cancel closed {} pending question card(s): {}",
                        closed, session_key
                    );
                }
            }
            info!(
                "[AgentLoop] Session cancellation requested: {}",
                session_key
            );
            true
        } else {
            debug!("[AgentLoop] No active session to cancel: {}", session_key);
            false
        }
    }

    /// Cancel all in-progress sessions.
    ///
    /// Returns the number of sessions that were cancelled.
    pub fn cancel_all_sessions(&self) -> usize {
        // 先收键再逐个取消：DashMap 迭代持分片锁，审批 drain 不能在迭代
        // 锁内做（responder 实现体可能回调 loop 状态）。逐会话 drain 与
        // cancel_session 同语义（同 reason），覆盖全局停止按钮（不带
        // session_id 的 agent.cancel）路径。
        let keys: Vec<String> = self.cancel_tokens.iter().map(|e| e.key().clone()).collect();
        let mut count = 0;
        for session_key in &keys {
            if let Some(token) = self.cancel_tokens.get(session_key) {
                token.cancel();
                count += 1;
            }
            if let Some(responder) = self.approval_responder() {
                let closed = responder.resolve_orphans_for_session(session_key, "turn cancelled");
                if closed > 0 {
                    info!(
                        "[AgentLoop] session cancel closed {} pending approval card(s): {}",
                        closed, session_key
                    );
                }
            }
            // 提问等待联动（Phase 5 A3）：与 cancel_session 同款 drain，
            // 覆盖全局停止按钮（不带 session_id 的 agent.cancel）路径。
            if let Some(responder) = self.question_responder() {
                let closed = responder.cancel_session_questions(session_key, "turn cancelled");
                if closed > 0 {
                    info!(
                        "[AgentLoop] session cancel closed {} pending question card(s): {}",
                        closed, session_key
                    );
                }
            }
        }
        if count > 0 {
            info!("[AgentLoop] Cancelled {} active session(s)", count);
        }
        count
    }

    /// Create and store a cancellation token for a session.
    /// Returns the token for the caller to pass into the processing pipeline.
    /// pub(crate)：bus.rs 续行交接复用（续行回主路 2026-11-12）。
    pub(crate) fn create_cancel_token(
        &self,
        session_key: &str,
    ) -> tokio_util::sync::CancellationToken {
        let token = tokio_util::sync::CancellationToken::new();
        self.cancel_tokens
            .insert(session_key.to_string(), token.clone());
        token
    }

    /// Remove the cancellation token for a session after processing completes.
    /// pub(crate)：bus.rs 续行交接复用（续行回主路 2026-11-12）。
    pub(crate) fn remove_cancel_token(&self, session_key: &str) {
        self.cancel_tokens.remove(session_key);
    }

    // -----------------------------------------------------------------------
    // Summarization
    // -----------------------------------------------------------------------
}

// ---------------------------------------------------------------------------
// 自由函数归位（c 自 loop.rs 根搬迁；仅增 pub(crate) 可见性标注）
// ---------------------------------------------------------------------------

/// Pre-set（预置）会话键判定——非空且带已知会话键族前缀时 route_message /
/// pump 原样采纳，跳过重路由。单一真相源（此前散布的
/// `starts_with("agent:")` 检查漏接 agent 实体键族 `agents:{id}:session:
/// {sid}`——`agents:` 不匹配 `agent:`（第 6 字节 `s` vs `:`），agents.send
/// 的会话身份被静默替换成路由键（缺省 `agent:main:main`），回复错落主 DM
/// 会话、agent 会话视图只有 user 行没有回复）。
///
/// 键族清单：
/// - `agent:` —— 路由族（`agent:{agent}:{rest}`；web 主会话/项目键
///   `agent:main:session:{sid}`、cron/ProcessDirect 预置）
/// - `agents:` —— agent 实体族（`agents:{agent_id}:session:{sid}`，web
///   `agent_session_key` 构造、`agent_owner_of` 解析）
/// - `board_dispatch:` —— 本地派发族（`board_dispatch:{task_id}`，本地
///   执行器 submit 发布；按任务隔离会话。BUG：缺此族时
///   resolver 把键覆盖成路由缺省 `agent:main:main`，派发轮污染主会话）
pub(crate) fn is_preset_session_key(session_key: &str) -> bool {
    !session_key.is_empty()
        && (session_key.starts_with("agent:")
            || session_key.starts_with("agents:")
            || session_key.starts_with("board_dispatch:"))
}

/// Extract a peer identifier from an inbound message.
///
/// Looks at metadata fields to determine the originating peer.
/// Mirrors Go's `extractPeer`:
/// - If `peer_kind` is set, uses `peer_id` (falls back to sender_id for "direct", chat_id otherwise)
/// - If no metadata, returns sender_id
pub fn extract_peer(msg: &nemesis_types::channel::InboundMessage) -> String {
    if let Some(peer_kind) = msg.metadata.get("peer_kind")
        && !peer_kind.is_empty()
    {
        let peer_id = msg.metadata.get("peer_id").cloned().unwrap_or_else(|| {
            if peer_kind == "direct" {
                msg.sender_id.clone()
            } else {
                msg.chat_id.clone()
            }
        });
        return format!("{}:{}", peer_kind, peer_id);
    }
    msg.sender_id.clone()
}

/// Extract the parent peer identifier from an inbound message.
///
/// Used for routing in nested or forwarded messages.
/// Mirrors Go's `extractParentPeer`.
#[cfg(test)]
pub fn extract_parent_peer(msg: &nemesis_types::channel::InboundMessage) -> Option<String> {
    let parent_kind = msg.metadata.get("parent_peer_kind")?;
    let parent_id = msg.metadata.get("parent_peer_id")?;
    if parent_kind.is_empty() || parent_id.is_empty() {
        return None;
    }
    Some(format!("{}:{}", parent_kind, parent_id))
}

/// Route input for agent resolution.
///
/// This is a legacy compatibility type. For new code, use
/// [`nemesis_routing::RouteInput`] directly with [`RouteResolver`].
#[cfg(test)]
#[derive(Debug, Clone)]
pub struct RouteInput {
    pub channel: String,
    pub account_id: Option<String>,
    pub peer: String,
    pub parent_peer: Option<String>,
    pub guild_id: Option<String>,
    pub team_id: Option<String>,
}

/// Resolved route for a message.
///
/// This is a legacy compatibility type. For new code, use
/// [`nemesis_routing::ResolvedRoute`] directly.
#[cfg(test)]
#[derive(Debug, Clone)]
pub struct RouteOutput {
    pub agent_id: String,
    pub session_key: String,
    pub matched_by: String,
}

/// Resolve the route for a message to determine which agent and session to use.
///
/// Uses the full `RouteResolver` with a default single-agent configuration.
/// The peer field is parsed from the format "kind:id" to extract peer_kind and peer_id.
/// Mirrors Go's `al.registry.ResolveRoute(routing.RouteInput{...})`.
#[cfg(test)]
pub fn resolve_route(input: &RouteInput) -> RouteOutput {
    // Parse peer from "kind:id" format (as produced by extract_peer).
    let (peer_kind, peer_id) = if let Some(colon_pos) = input.peer.find(':') {
        let kind = input.peer[..colon_pos].to_string();
        let id = input.peer[colon_pos + 1..].to_string();
        (Some(kind), Some(id))
    } else {
        // Treat as just an ID with no kind
        (None, Some(input.peer.clone()))
    };

    // Parse parent_peer from "kind:id" format.
    let (parent_peer_kind, parent_peer_id) = input
        .parent_peer
        .as_ref()
        .and_then(|pp| {
            pp.find(':').map(|colon_pos| {
                (
                    Some(pp[..colon_pos].to_string()),
                    Some(pp[colon_pos + 1..].to_string()),
                )
            })
        })
        .unwrap_or((None, None));

    let route_input = RoutingRouteInput {
        channel: input.channel.clone(),
        account_id: input.account_id.clone().unwrap_or_default(),
        peer_kind,
        peer_id,
        parent_peer_kind,
        parent_peer_id,
        guild_id: input.guild_id.clone(),
        team_id: input.team_id.clone(),
        identity_links: std::collections::HashMap::new(),
    };

    // Build a default resolver with a single "main" agent and no bindings.
    let config = RouteConfig {
        bindings: Vec::new(),
        agents: vec![AgentDef {
            id: "main".to_string(),
            is_default: true,
        }],
        dm_scope: "main".to_string(),
    };
    let resolver = RouteResolver::new(config);
    let route = resolver.resolve(&route_input);

    RouteOutput {
        agent_id: route.agent_id,
        session_key: route.session_key,
        matched_by: route.matched_by,
    }
}

/// 系统注入标记推导（msg_class 显示投影，2026-11-21 类型化）：
/// **class 优先**（构造器烤死，单一真相源）：Notice → 通告子类 slug
/// （events/loop/approval_continuation/merged），Instruction → 指令子类
/// slug（goal_round/cron_tick/wal_resume/board_dispatch）——前端按 slug
/// 值做 kind-aware 渲染（通知条 vs 指令徽标行，永不用户气泡）。
/// **兜底链（永久兼容读）**：非 User class 缺席的旧 jsonl 行读旧
/// `system_notice` 章；再兜底 `sender_id=="system"` 推导（hook prompt
/// 直塞门 = 拍板永久 User 形态、历史行等——真人消息经各通道携带真实
/// 用户 id，不命中）。
/// role 仍是 `"user"`（注入轮是真实轮次：上下文重建投影与轮边界判定
/// 依赖 role=user），标记只影响 Dashboard 展示形态。
fn system_notice_of(msg: &nemesis_types::channel::InboundMessage) -> Option<&str> {
    match &msg.msg_class {
        nemesis_types::channel::MsgClass::Notice(kind) => Some(kind.slug()),
        nemesis_types::channel::MsgClass::Instruction(kind) => Some(kind.slug()),
        _ => msg
            .metadata
            .get("system_notice")
            .map(|s| s.as_str())
            .or_else(|| (msg.sender_id == "system").then_some("system")),
    }
}

// 覆盖率补充批次：审批卡回执语法 / 会话闸队列账目 / inbox_status 模式。
#[cfg(test)]
mod cov_tests;
