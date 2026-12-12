//! 单轮驱动：CHANGES_SUMMARY_CAP/render_turn_changes_summary、ProcessOptions、DetachedOpts、spawn_session_title_job、get_or_create_instance、run(_with_trace/_detached/_detached_events)、resume_execution(_with_token)、drain_turn_file_changes、drain_turn_deliverables。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// (c): B 端 peer_chat 任务完成回报的变化摘要段。
///
/// B 端执行节点处理 `cluster_rpc:` 会话的最后一轮时，把本轮声明式文件
/// 工具变更以紧凑列表追加到最终回复（chat_log 落盘与出站发布共用同一
/// 字符串，日志与通道看到的完全一致）。上限 [`CHANGES_SUMMARY_CAP`] 条，
/// 溢出诚实注记（不静默截断）；顺序 = drain 顺序（确定性，重放字节稳定）。
/// 诚实边界：只覆盖**最终轮**——B 端多轮续行的历史轮变更不聚合（会话
/// 级聚合是远期项）。
const CHANGES_SUMMARY_CAP: usize = 20;

pub(crate) fn render_turn_changes_summary(changes: &[FileChange]) -> Option<String> {
    if changes.is_empty() {
        return None;
    }
    let kind_str = |k: FileChangeKind| match k {
        FileChangeKind::Create => "create",
        FileChangeKind::Modify => "modify",
        FileChangeKind::Delete => "delete",
    };
    let mut s = format!("\n\n---\n📁 变更文件（本轮，共 {} 个）：", changes.len());
    for c in changes.iter().take(CHANGES_SUMMARY_CAP) {
        s.push_str(&format!("\n- {} ({})", c.path, kind_str(c.kind)));
    }
    if changes.len() > CHANGES_SUMMARY_CAP {
        s.push_str(&format!(
            "\n- …另有 {} 个文件未列出",
            changes.len() - CHANGES_SUMMARY_CAP
        ));
    }
    Some(s)
}
/// Configuration for how a message is processed through the agent loop.
#[derive(Debug, Clone)]
pub struct ProcessOptions {
    /// Session identifier for history/context.
    pub session_key: String,
    /// Target channel for tool execution.
    pub channel: String,
    /// Target chat ID for tool execution.
    pub chat_id: String,
    /// User message content.
    pub user_message: String,
    /// Response when LLM returns empty.
    pub default_response: String,
    /// Whether to trigger summarization.
    pub enable_summary: bool,
    /// Whether to send response via bus.
    pub send_response: bool,
    /// If true, don't load session history (for heartbeat).
    pub no_history: bool,
    /// Trace ID for observer events.
    pub trace_id: String,
}

impl Default for ProcessOptions {
    fn default() -> Self {
        Self {
            session_key: String::new(),
            channel: String::new(),
            chat_id: String::new(),
            user_message: String::new(),
            default_response: "I've completed processing but have no response to give.".to_string(),
            enable_summary: true,
            send_response: false,
            no_history: false,
            trace_id: String::new(),
        }
    }
}
/// (devtool-upgrade)：`run_detached` 选项。
///
/// 构造用 `Default`（全空 = 全继承主 loop）。语义详见
/// [`AgentLoop::run_detached`]。
#[derive(Default)]
pub struct DetachedOpts<'a> {
    /// 子代理可用工具白名单（工具名集合）。`None` / 空 = 继承主 loop
    /// 全量供给（仍经 tier 过滤）。由 `effective_tool_defs` 消费。
    pub allowed_tools: Option<&'a [&'a str]>,
    /// 嵌套深度（0 = 顶层 spawn）。消费两处：`run_detached` 把它写到
    /// instance（`detached_depth`），SpawnTool 层执行
    /// `agents.subagent.max_depth` 深度限制（`parent+1 > max_depth` 拒绝）；
    /// 后台化续行时同值透传。
    pub depth: usize,
    /// 模型覆盖：ready-made (provider, 模型名) 对。Some = 本回合 LLM 调用
    /// 走该 provider/模型（BUG `board.plan.model` dead-key 修复：
    /// 之前字段是 `Option<String>` 占位从未消费，planner 永远用主模型）。
    /// provider 解析在调用侧完成（Adapter 桥在消费 crate，agent crate 不建
    /// provider）；None = 主模型字节不变。
    pub model_swap: Option<&'a (std::sync::Arc<dyn LlmProvider>, String)>,
    /// 工具轮预算（>0 时作为 `turn_budget` 传入，REPLACE
    /// `config.max_turns`；0 = 用主配置默认）。
    pub max_turns: u32,
    /// Swarm （裸提示词模式）：替换主 loop 人格 system_prompt（本回合
    /// 专用）。None = 继承主 loop 人格。供 board planner / 验收 / 主持人等
    /// 结构化子系统使用——它们需要无人格污染的纯净调用，不是"另一个
    /// 人格的 agent"。
    pub system_prompt: Option<&'a str>,
    /// Swarm：零工具供给。true = 本回合不向模型暴露任何工具定义
    /// （`effective_tool_defs` 直返空）；false = 正常供给链
    /// （tier → 白名单 → hidden）。与 max_turns=1 组合即纯文本单轮调用。
    pub no_tools: bool,
    /// Swarm：会话标签，注入 session_key（`subagent:{label}:{uuid}`）与
    /// trace_id，供日志检索与可观测。None = 维持 `subagent:{uuid}`。
    pub label: Option<&'a str>,
    /// prompt-pack pro：子代理角色模板。None = 继承主人格（默认，
    /// 兼容现状）；Some(role) = 主人格 + 角色段叠加（角色定位 / 硬边界 /
    /// 输出契约 / 内容边界，见 [`crate::prompt::SubagentRole`]）。与
    /// `system_prompt` 的关系：显式 `system_prompt` 优先（裸提示词模式照旧
    /// 替换人格），`role` 只在没有显式覆盖时叠加。
    pub role: Option<crate::prompt::SubagentRole>,
    /// 子代理可见性：会话键覆盖。Some = 本回合直接用作 session_key
    /// / chat_id / trace 关联（后台子代理续行要求快照与回灌同键，见
    /// `agent_factory` 后台路径）；None = 默认 `subagent:{label}:{uuid}` 派生。
    pub session_key_override: Option<String>,
    /// 子代理可见性：外部取消令牌。Some = 本回合改用该令牌
    /// （注册表「终止」直达执行链）；None = 自造一次性令牌（行为不变）。
    pub cancel_token: Option<Arc<tokio_util::sync::CancellationToken>>,
    /// 子代理可见性：注册表条目 id。Some = 回合结束时把终态回写
    /// 注册表（Cancelled > Done > Failed 裁决 + 轮数/摘要摘录）；None =
    /// 零动作（headless 等无注册表路径行为不变）。
    pub registry_id: Option<String>,
    /// v3 批次 3（2026-11-28）：**报文归因键**——合成
    /// ConversationStart 事件的 `session_key` 字段改用本值（观察者按它
    /// 把本回合 LLM 报文路由进归属会话的 `llm/` 目录）。None = 维持
    /// 派生键（`subagent:…`，不分配档 → 报文落 `_no_session` 安全网，
    /// 行为不变）。只影响报文归因；会话语义（chat_log / SessionStore
    /// 均不落盘）与 `session_key_override` 无关——普通子代理传父会话
    /// 键（报文随父会话，`_subagent` 尾缀标记），board-review 传被验收
    /// 执行会话键（P5=A 归因），传不出的链路（远端派发等）留 None。
    pub log_session_key: Option<String>,
    /// 所有权血统（2026-11-28 所有权批堵洞①；详见交付报告
    /// 2026-11-28_host-browser会话级四动作交付报告 §2）：父
    /// 会话的根会话键。Some = 子代理 RequestContext.root_session_key 直接
    /// 盖父 root（套娃继承——子代理开的浏览器，父会话同权关闭）；None =
    /// 回落子会话键（board planner/评审、headless 等无主人格路径语义
    /// 不变：root = 自己）。spawn 闭包经 SpawnFn 第 13 参透传
    /// `context.root_key()`。
    pub root_session_key: Option<&'a str>,
}

impl AgentLoop {
    /// (devtool-upgrade)：会话标题自动生成——assistant 回复落盘
    /// 后触发；后台任务取首条 user 消息（≤500 字）→ 小模型生成 ≤24 字标题
    /// → 写 sidecar meta（只填「无标题/仅占位符」的会话，手动改名永不覆盖，
    /// 见 `chat_log::write_session_meta_auto_title`）。未配置
    /// `agents.small_model` / 无资格 / 首条消息缺失 → 不 spawn（返回 None）。
    /// 返回 JoinHandle 供测试 await；生产调用点丢弃句柄。
    ///
    /// 循环策略槽（WASM 样板工程，单点回调形态对照）：标题回调在槽
    /// 则整段接管生成（small_model 前置不再必需——回调自带生成来源）；
    /// 无回调走内置小模型路径。两者皆缺 = 不 spawn（原行为）。
    pub(crate) fn spawn_session_title_job(
        &self,
        session_key: &str,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !crate::chat_log::auto_title_eligible(session_key) {
            return None;
        }
        let first = crate::chat_log::first_user_message(session_key, E7_TITLE_INPUT_MAX_CHARS)?;
        let callback = self.title_callback.read().clone();
        let builtin = self.small_model_slot();
        if callback.is_none() && builtin.is_none() {
            return None;
        }
        let key = session_key.to_string();
        // S8：账本归因随任务带出（data_store clone + session_key 如实传递）。
        let data_store = self.data_store.clone();
        Some(tokio::spawn(async move {
            let title = if let Some(cb) = callback {
                cb.generate_title(&crate::r#loop::policy::TitleInput {
                    session_key: key.clone(),
                    first_user_message: first,
                })
                .await
            } else if let Some((provider, model)) = builtin {
                generate_title_from_first_message(
                    provider.as_ref(),
                    &model,
                    &first,
                    data_store.as_ref(),
                    Some(&key),
                )
                .await
            } else {
                None
            };
            if let Some(title) = title {
                crate::chat_log::write_session_meta_auto_title(&key, &title);
            }
        }))
    }

    /// drain 本 session 的 turn 文件变更缓冲（取走即清 + 按 path 去重，
    /// kind 取最后声明——投影规则见 `chat_log::dedup_file_changes`）。
    /// assistant 最终回复落盘前调用。去重键走 checkpoint comparable
    /// 归一（store 在手时）——同文件双形态声明（BUG-20261110-047）在
    /// 消息级投影中合并为一条，与 checkpoint 侧声明收集同源归一。
    pub(crate) fn drain_turn_file_changes(&self, session_key: &str) -> Vec<FileChange> {
        let drained = self
            .turn_file_changes
            .lock()
            .remove(session_key)
            .unwrap_or_default();
        match self.attached_checkpoint() {
            Some(cp) => crate::chat_log::dedup_file_changes_with_key(drained, |p| {
                cp.comparable_path_form(p)
            }),
            None => crate::chat_log::dedup_file_changes(drained),
        }
    }

    /// drain 本 session 的交付物流水（取走即清 + 按 path 去重，title/note
    /// 取最后登记——投影规则见 `chat_log::dedup_presented_files`）。
    /// assistant 最终回复落盘前调用（与 `drain_turn_file_changes` 同点）。
    pub(crate) fn drain_turn_deliverables(
        &self,
        session_key: &str,
    ) -> Vec<crate::chat_log::PresentedFile> {
        let drained = self
            .turn_deliverables
            .lock()
            .remove(session_key)
            .unwrap_or_default();
        crate::chat_log::dedup_presented_files(drained)
    }

    /// 交付物流水桶共享访问器——agent_factory 把同一 Arc 注入
    /// SharedToolConfig（present_files 工具登记、loop drain 双侧共用）。
    pub fn turn_deliverables_bucket(
        &self,
    ) -> Arc<parking_lot::Mutex<HashMap<String, Vec<crate::chat_log::PresentedFile>>>> {
        Arc::clone(&self.turn_deliverables)
    }

    /// Get or create an AgentInstance for the given session key.
    pub(crate) fn get_or_create_instance(&self, session_key: &str) -> AgentInstance {
        let config = AgentConfig {
            model: self.active_model.read().clone(),
            system_prompt: self.config.system_prompt.clone(),
            system_prompt_split: self.config.system_prompt_split.clone(),
            max_turns: self.config.max_turns,
            tools: self.config.tools.clone(),
            tool_fence_profession: self.config.tool_fence_profession.clone(),
            models: self.config.models.clone(),
        };
        let instance = AgentInstance::new(config);

        // Restore history + summary cache from session store if available.
        // Mirrors Go's `agent.Sessions.Get(sessionKey)` in `getOrCreateInstance`.
        if let Some(ref store) = self.session_store {
            let stored = store.get_or_create(session_key);
            let existing_summary = store.get_summary(session_key);
            let covers = store.get_summary_covers_up_to(session_key);
            if !stored.messages.is_empty() {
                let history: Vec<crate::types::ConversationTurn> =
                    stored.messages.into_iter().map(|m| m.into()).collect();
                instance.set_history(history);
            }
            // Restore the summary cache. covers_up_to indexes the full history
            // (system prompt at index 0). For new-format files it is stored
            // explicitly; for legacy files (pre-refactor, field absent → None)
            // we map it so build_messages sends ALL loaded messages verbatim
            // while injecting the summary as floating context for older content
            // that was truncated out under the old regime.
            if !existing_summary.is_empty() {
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
                    instance.set_summary_cache(Some(crate::instance::SummaryCache {
                        covers_up_to: c,
                        text: existing_summary,
                    }));
                }
            }
        }

        instance
    }

    /// Run the agent loop for a specific session.
    /// Mirrors Go's `runAgentLoop()`.
    ///
    /// （多模态）：`image_refs` 是本 turn 已通过安全闸的图片路径引用
    /// （process_admitted 统一附加产出），随 user turn 进
    /// `ConversationTurn.image_refs`；无图调用方传 `&[]`。
    pub(crate) async fn run_agent_loop_internal(
        &self,
        session_key: &str,
        user_message: &str,
        channel: &str,
        chat_id: &str,
        voice_playback: bool,
        cancel_token: &tokio_util::sync::CancellationToken,
        cron_job_id: Option<&str>,
        cron_job_name: Option<&str>,
        turn_budget: Option<u32>,
        image_refs: &[String],
    ) -> Result<String, String> {
        // Round-5 fix: cron-originated turns are exempt from boundary events,
        // same as heartbeat. A recurring cron job targeting a persistent
        // session would grow its boundary sidecar (3+ rows per fire) without
        // bound — the exact unbounded-growth failure the heartbeat exemption
        // exists to prevent. The gateway cron handler (gateway.rs) delivers
        // via the bus with metadata cron_job_id, which flows here through
        // the caller; the CronTool path passes user="cron" (detected below).
        let is_cron_turn = cron_job_id.is_some();
        // Generate trace ID and emit conversation_start event.
        let trace_id = format!(
            "{}-{}",
            session_key,
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        );
        let start_time = std::time::Instant::now();

        // 本 turn 文件变更缓冲从空开始（正常路径上轮 drain 已清；这里
        // 兜底上轮异常短路未走到 assistant 落盘的残留）。交付物流水同点
        // 同规则兜底。
        self.turn_file_changes.lock().remove(session_key);
        self.turn_deliverables.lock().remove(session_key);

        // wip 侧车 turn 起点两步（批二 A，2026-11-22）：① 先消费上一轮
        // 遗留现场（读盘→渲染→挂 pending 注入表，**不删文件**——删除收口
        // 在 register 截断与 fold，连续硬杀现场不回退）；② 再注册本轮
        // 写入器（截断旧文件——遗留现场字节已进 pending，本轮从空文件写
        // 自己的事件）。空 session_key（detached/旧续行快照形态）两步内部
        // 自 no-op。注册表未命中 = 本 turn 的 hook 追加零写（detached 子
        // 代理不进本函数）。
        let wip_root = self.session_homes_root();
        // 删除重试不占 worker 线程（BUG-20261124-046）：fsutil 同步版韧性
        // 包装内含 thread::sleep 退避（最坏 ~4.4s），在 async 流程直接调用
        // 会阻塞 tokio executor worker——spawn_blocking 移入阻塞线程池
        // （仓内先例 task_result_store/pair/continuation_store 同款），await
        // 保时序：register 截断完成后本 turn 的 hook append 才开写，两步
        // 不与写入竞争。
        let wip_journal = self.wip_journal.clone();
        let wip_sk = session_key.to_string();
        if let Err(e) = tokio::task::spawn_blocking(move || {
            wip_journal.consume_previous(&wip_root, &wip_sk);
            wip_journal.register(&wip_root, &wip_sk);
        })
        .await
        {
            tracing::warn!("[WipJournal] turn 起点 spawn_blocking 失败（现场消费/注册跳过）: {e}");
        }

        // （聊天切会话竞态）：user 行落盘职责已上移到调用方——
        // process_admitted 在预处理链之前落原始文本（「接纳即落盘」，消除
        // 早切回空视图），process_system_message 落 [System:...] 行（内容
        // 与时点保持原样）。本函数不再写 user 行；assistant 行仍在函数末尾
        // 落盘，HD「一轮 = jsonl 恰好 +2 行」不变量由两处合计维持。
        // 取舍（修订）：store 条目由 process_admitted 在本函数之前
        // 物化（get_or_create 先于 user 行落盘）——物化先行是硬契约：否则新
        // 会话双缺失时 get_or_create_instance 走 rebuild_from_chat_log，把
        // 已落盘的本轮 user 行回放进模型上下文，下方 add_user_message
        // 再加一次 → 首轮请求用户消息重复（agent-bench context_integrity
        // 实证）。turn 末 store 仍以 instance 全量 set_history 为统一定义。

        // Emit conversation_start observer event.
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationStart {
            trace_id: trace_id.clone(),
            session_key: session_key.to_string(),
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
            sender_id: "agent".to_string(),
            content: user_message.to_string(),
        })
        .await;

        // Record last channel (skip internal channels).
        if !channel.is_empty() && !chat_id.is_empty() && !is_internal_channel(channel) {
            let channel_key = format!("{}:{}", channel, chat_id);
            self.record_last_channel(&channel_key);
        }

        let instance = self.get_or_create_instance(session_key);
        // 根修配套：装载时摘要快照。get_or_create_instance 无实
        // 例池、总是新建并从 store 水合——装载快照即 store 当时的摘要态。
        // turn 末持久化以「cache 相对装载是否变化」判定是否写摘要（见下方
        // 持久化块注释）。
        let summary_at_load = instance.get_summary_cache();
        let mut context = RequestContext::new(channel, chat_id, "agent", session_key);
        if is_cron_turn {
            // Round-5 fix: propagate cron origin so run_llm_loop's boundary
            // gating can exempt it (see log_boundaries).
            context.user = "cron".to_string();
        }

        let events = self
            .run_with_trace(
                &instance,
                user_message,
                &context,
                &trace_id,
                voice_playback,
                cancel_token,
                turn_budget,
                image_refs,
            )
            .await;

        // turn 末收尾 = 共享函数 [`Self::finalize_turn_shared`]（续行回主路
        // 抽取：run_agent_loop_internal 与集群/后台续行交接
        // （bus.rs `run_continuation_turn`）共用同一实现——单一真相源，
        // 纯搬移，正常路径字节级不变（golden 护住）。
        self.finalize_turn_shared(
            &instance,
            session_key,
            channel,
            chat_id,
            &trace_id,
            start_time,
            cron_job_id,
            cron_job_name,
            summary_at_load,
            // node_badge：主路无节点归属（None 字节不变）。
            None,
            &events,
        )
        .await
    }

    /// turn 末共享收尾（续行回主路 B1，2026-11-12）：摘要回写判定 →
    /// store 全量持久化 → chat_log assistant 行 → 交付物/标题 →
    /// ConversationEnd observer → 最终回复提取。
    ///
    /// 从 `run_agent_loop_internal` 尾部**纯搬移**（逐行原样），两个调用方：
    /// - 主路 turn（run_agent_loop_internal）——`node_badge: None`，行为
    ///   字节级不变；
    /// - 续行交接（bus.rs `run_continuation_turn`）——`node_badge` 透传
    ///   worker 节点名（对齐旧 `persist_final_reply` 的
    ///   `append_chat_log_with_model_and_node` 分支），store 由浅 append
    ///   升级为全量 set_history（保真提升，计划 §4.2）。
    ///
    /// `session_key` 为空（旧磁盘形态续行快照）时跳过 store/chat_log/
    /// 交付物/标题四块（旧行为：出站照发、不落库）；observer 恒走。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn finalize_turn_shared(
        &self,
        instance: &AgentInstance,
        session_key: &str,
        channel: &str,
        chat_id: &str,
        trace_id: &str,
        start_time: std::time::Instant,
        cron_job_id: Option<&str>,
        cron_job_name: Option<&str>,
        summary_at_load: Option<crate::instance::SummaryCache>,
        node_badge: Option<&str>,
        events: &[AgentEvent],
    ) -> Result<String, String> {
        // 〔轮末压缩点 · 停用 2026-11-27〕代码保留备还原（用户要求不删）。
        // 停用原因：轮顶压力闸（run_loop 轮循环顶部）上线后，本点在安全上
        // 多余——防溢出由「下 turn 第 1 轮轮顶、任何 LLM 调用之前必压」
        // 结构性承担，压缩结果落盘由下方 cache 写回（cache_changed 检测）
        // 承担；而本点会阻塞最终回复的出站（压缩跑完才 publish，用户看到
        // 回复被无谓延迟几秒到几十秒）。B17 边界轴同步挪到轮顶首回合
        // （turns_used == 0 + boundary 开 → soft 位）。
        // 还原方法：取消下方注释即可。双点并存无损坏——轮顶刚压完尾部已
        // 落阈值下，本点大概率 no-op（summarizing 互斥 + covers 单调闸兜
        // 底）；并存 = 恢复旧行为（轮末可能多压一次）。
        // if !session_key.is_empty() {
        //     self.maybe_update_summary(instance, session_key, channel, chat_id, true)
        //         .await;
        // }

        // Persist to session store. Post-refactor (inline-summarization): the
        // store holds the FULL instance history (system + user + assistant +
        // tool calls/results), not just a user/assistant log, so the summary
        // cache's covers_up_to index stays coherent across turns (the instance
        // is rebuilt from the store each turn). The user-facing conversation
        // log is written separately to chat_log below.
        //
        // (Pre-refactor this appended only user + final assistant, mirroring
        // Go's runAgentLoop. That left tool context out of the session file
        // and made a persistent summary cache incoherent — the root cause of
        // the "summary not injected / silent amnesia" bug this refactor fixes.)

        // Extract final response once (shared by session store, chat log, and observer).
        // (c)：`mut`——`cluster_rpc:` 会话（B 端执行节点）本轮有文件变更
        // 时，完成回报会在下方追加变更摘要段（落盘与出站共用同一字符串）。
        let mut final_response = events
            .iter()
            .rev()
            .find_map(|e| {
                if let AgentEvent::Done(msg) = e {
                    Some(msg.clone())
                } else if let AgentEvent::Error(msg) = e {
                    Some(msg.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        // session_key 为空 = 旧磁盘形态续行快照：跳过落库（旧行为——出站
        // 照发、store/chat_log 不写），observer 恒走。
        if let Some(ref store) = self.session_store
            && !session_key.is_empty()
        {
            // Ensure session exists in store.
            store.get_or_create(session_key);

            // Persist the summary cache (text + covers_up_to) BEFORE the
            // history: set_history's trim_to_limit reads covers_up_to to decide
            // which oldest messages are safe to drop (only from the covered
            // prefix) and adjusts it downward by the number dropped. Setting
            // covers first means the trim operates on this turn's correct value
            // and leaves a coherent store (messages + covers aligned). Setting
            // it AFTER would clobber the trim's adjustment and, for long
            // conversations (>MAX_STORED_MESSAGES), leave covers_up_to too large
            // so build_messages drops the verbatim tail.
            // 根修（压缩成果被抹）：摘要持久化从「无条件按本实例
            // cache 写」改为「仅 cache 相对装载时变化才写」。cache 只有一条
            // 变化路径：本 turn 内压缩成功（maybe_update_summary）——这正是
            // 必须写回的场景。cache 与装载快照一致时，store 本来就是这个值
            // （无实例池，装载即水合），写回是冗余；而 turn 进行中并发压缩
            // （另一 turn 收尾触发或手动 /compact）可能已把**更新**的摘要写
            // 入 store——无条件写回会用 stale 快照覆盖它：None 臂直接清空
            // （15:01 自动压缩完成后 16ms 被「在么」turn 抹掉、17:05 手动压
            // 缩被同机制抹掉，store 终态「全量历史+无摘要」=用户观测「压了
            // 等于没压」），Some 臂则把 covers 回退到旧值。合法清空唯一路径
            // 是 clear_session（它自己清 store，不经本块）；set_summary_cache
            // (None) 生产零调用，cache 由 Some 变 None 不可达。
            let cache_now = instance.get_summary_cache();
            let cache_changed = match (&cache_now, &summary_at_load) {
                (None, None) => false,
                (Some(a), Some(b)) => a.covers_up_to != b.covers_up_to || a.text != b.text,
                _ => true,
            };
            if let Some(cache) = cache_now.filter(|_| cache_changed) {
                store.set_summary(session_key, &cache.text);
                store.set_summary_covers_up_to(session_key, Some(cache.covers_up_to));
            }

            // Persist the full instance history (the store is the single source
            // of truth the next turn's get_or_create_instance reloads). trim runs
            // inside, bounding to MAX_STORED_MESSAGES and adjusting covers_up_to.
            let stored: Vec<crate::session::StoredMessage> = instance
                .get_history()
                .iter()
                .map(crate::session::StoredMessage::from)
                .collect();
            store.set_history(session_key, stored);

            if let Err(e) = store.save(session_key) {
                warn!(
                    "[AgentLoop] Failed to persist session history for {}: {}",
                    session_key, e
                );
            }
        }

        // Append to chat log (independent of session store).
        // user 行已在函数开头（LLM 循环前）落盘（切页恢复，见上方注释）——
        // 这里只补 assistant 行，HD「一轮 = jsonl 恰好 +2 行」不变量由
        // 两处合计维持。
        // 本 turn 声明式文件工具变更随 assistant 行落盘（消息↔文件
        // 变更映射；会话级 diff 查看器的数据源）。drain 即清（下 turn
        // 从空开始）；去重规则见 `chat_log::dedup_file_changes`。
        let turn_changes = self.drain_turn_file_changes(session_key);
        // 本 turn 交付物随 assistant 行落盘（前端交付物卡片的数据源；
        // 与 file_changes 并列不重叠——「该看什么」产物指引 vs「改了什么」
        // 变更映射）。drain 即清，与 file_changes 同点同节奏。
        let turn_deliverables = self.drain_turn_deliverables(session_key);
        // (c) (devtool-upgrade): B 端 peer_chat 任务完成回报带
        // 变更摘要——`cluster_rpc:` 会话（B 端执行节点）本轮有声明式文件
        // 变更时，把紧凑列表追加进最终回复。落盘与出站共用同一字符串：
        // chat_log、channel 回执（含 rpc correlation 前缀包裹）看到的完全
        // 一致，A 端用户在原通道直接看到执行节点改了哪些文件。渲染规则
        // （上限/溢出注记/确定性顺序）见 `render_turn_changes_summary`。
        if session_key.starts_with("cluster_rpc:")
            && let Some(summary) = render_turn_changes_summary(&turn_changes)
        {
            final_response.push_str(&summary);
        }
        // 异常收尾（Error）不冲刷中间正文为独立 jsonl 行（原「对话链路
        // 三缺陷 BUG-2」块，d083e51ed 2026-10-23 引入，2026-11-28 移除，
        // BUG-20261128-012）：下方 work 时间线上线（2026-10-30）后同一
        // 正文已随终局 assistant 行的 `work` 键落盘，冲刷与其构成双持久化
        // → 切窗重载双重渲染（独立 NB 气泡 + 时间线思考卡各一份）。中间
        // 正文唯一持久化面 = work 键；所有收尾形态（正常/错误/急停）恒
        // 维持「一轮 = jsonl 恰好 +2 行」（rewind/fork 的结构假设）。
        // Work 时间线（ChatPanel 长任务时间线改造）：turn 终局
        // 取走累加器（直答无中间轮 = None → 行不带 work 键）。错误收尾的
        // turn 也走到这里（最终行 = 错误通知）——部分时间线随行落盘，重载
        // 后错误前的执行过程可辨（比"中断即全丢"多恢复一步）。
        // BUG-20261106-039：finish 按会话键取走自己的桶——spawn/评审等
        // detached 任务与父 turn 并发共用 recorder 时，无键 take 会把别人
        // 的桶错误归属进本行。
        let work_timeline = self.work_recorder.finish(session_key);
        crate::chat_log::append_chat_log_meta(
            session_key,
            "assistant",
            &final_response,
            &crate::chat_log::ChatLogMeta {
                model: Some(&self.current_display_model()),
                cron_job_id,
                cron_job_name,
                images: &[],
                file_changes: &turn_changes,
                deliverables: &turn_deliverables,
                checkpoint_turn: None, // 标记只在 user 行（turn 开始锚）
                steer: false,
                work: work_timeline.as_ref(),
                // 集群续行节点徽章（2026-09-23 语义迁移）：续行交接
                // （bus.rs run_continuation_turn）透传 worker 节点名，
                // 主路恒 None（与旧行为逐字节一致）。
                source_node: node_badge,
                // assistant 终局回复行正常气泡展示（系统通知标记只在
                // user 行——见 admission.rs system_notice_of）。
                system_notice: None,
                // 批 C ⑥：assistant 行不写通道标记（通道是真人 user 行的
                // 属性；None 不写键，读侧宽容）。
                channel: None,
            },
        );

        // wip 侧车折叠（批二 A，2026-11-22）：assistant 行落盘成功 = 现场
        // 已持久化进会话记录 → 删 wip 文件 + pending 兜底清理。本函数是
        // turn 收尾单一收口：正常/错误/急停收尾都到达（错误轮的中间正文
        // 随上方 work 键落盘，现场不丢）；turn-end hook 续轮走 Continue
        // 提前返回、
        // 永远到不了这里（结构保证续轮不折叠）。折叠删除同样走
        // spawn_blocking（BUG-20261124-046，register 同款——韧性包装的
        // thread::sleep 退避不占 worker 线程）。
        let wip_journal = self.wip_journal.clone();
        let wip_sk = session_key.to_string();
        if let Err(e) = tokio::task::spawn_blocking(move || wip_journal.fold(&wip_sk)).await {
            tracing::warn!("[WipJournal] turn 收尾折叠 spawn_blocking 失败: {e}");
        }

        // 交付物实时面——落盘**之后**发布（与 emit_session_created 同一
        // 纪律：persisted 先于 pushed）。web pump → SSE `deliverables` + WS
        // push，前端缓冲挂到即将落地的 assistant 回复卡；历史映射（chat_log
        // 权威源）覆盖重载/重同步窗口。空清单 emit 内部短路。
        self.emit_deliverables_registered(session_key, chat_id, &turn_deliverables);

        // 会话标题自动生成（assistant 回复落盘后；无资格/未配置小模型
        // 内部诚实跳过。通常首轮触发——meta 已有标题后不再重复）。
        let _ = self.spawn_session_title_job(session_key);

        // Emit conversation_end observer event.
        let duration_ms = start_time.elapsed().as_millis() as u64;
        let rounds = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ToolCall(_)))
            .count() as u32
            + 1;
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationEnd {
            trace_id: trace_id.to_string(),
            session_key: session_key.to_string(),
            total_rounds: rounds,
            duration_ms,
            content: final_response,
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
        })
        .await;

        // Extract final response.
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

        Ok("I've completed processing but have no response to give.".to_string())
    }

    // -----------------------------------------------------------------------
    // Standalone run loop
    // -----------------------------------------------------------------------

    /// Run the agent loop to process a user message (standalone mode).
    ///
    /// Returns a vector of events produced during execution.
    pub async fn run(
        &self,
        instance: &AgentInstance,
        user_message: &str,
        context: &RequestContext,
    ) -> Vec<AgentEvent> {
        let trace_id = format!(
            "run-{}",
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        );
        let token = tokio_util::sync::CancellationToken::new();
        self.run_with_trace(
            instance,
            user_message,
            context,
            &trace_id,
            false,
            &token,
            None,
            &[],
        )
        .await
    }

    /// Run the agent loop with a specific trace ID for observer event correlation.
    ///
    /// This is the actual implementation that emits observer events for:
    /// - LLM request (before calling the provider)
    /// - LLM response (after receiving the response)
    /// - Tool call (after each tool execution)
    pub async fn run_with_trace(
        &self,
        instance: &AgentInstance,
        user_message: &str,
        context: &RequestContext,
        trace_id: &str,
        voice_playback: bool,
        cancel_token: &tokio_util::sync::CancellationToken,
        turn_budget: Option<u32>,
        image_refs: &[String],
    ) -> Vec<AgentEvent> {
        // prompt-level lifecycle hooks (dialect SessionStart +
        // UserPromptSubmit dialect events). Runs BEFORE `add_user_message`
        // so a blocked prompt NEVER enters history — the model doesn't see
        // it, matching the dialect's block semantics. `resume_execution` does not
        // pass through here (no new user prompt → no event), by design.
        {
            let lifecycle = self.hooks.lifecycle_hooks.read().snapshot();
            if !lifecycle.is_empty() {
                let prompt = crate::hooks::HookPrompt {
                    session_key: context.session_key.clone(),
                    channel: context.channel.clone(),
                    chat_id: context.chat_id.clone(),
                    prompt: user_message.to_string(),
                };
                if let Some(reason) = crate::hooks::run_user_prompt_hooks(&lifecycle, &prompt).await
                {
                    warn!(
                        "[AgentLoop] prompt hook blocked the message for session '{}': {}",
                        context.session_key, reason
                    );
                    return vec![AgentEvent::Done(format!(
                        "⛔ HOOK BLOCKED [layer:hook|policy:prompt_hook] {} — A registered hook denied this prompt. Adjust the hook policy and resend.",
                        reason
                    ))];
                }
            }
        }

        // （2026-11-19 安全图谱批） 入站聊天文本扫描
        // （security.chat_scan.inbound，缺省 log-only）——8 层管线只看
        // 工具面，用户消息此前零检查。只观测不改写：用户输入是主体意志，
        // 改写破坏对话保真；命中 WARN 记账（泄露路径可见），处置交给出
        // 站红线。安全模块未装配 = 零操作。
        //
        // （2026-12-05） 同一扫描核产出请求敏感级信号；
        // `security.data_routing.enabled` 开启且活跃模型 data_class 低于
        // 该级 → 本轮拒绝（blocked 不进历史，hook block 同语义）。缺省关
        // = 只有 #26 的 log-only 记账，行为与既往字节一致。单点调用
        // data_routing_gate（扫描先行无论开关——关闸不关观测）。
        // compliance 双闸（批 0 编译裁剪）：#28/#27 入站闸族属合规增强包射程。
        #[cfg(all(feature = "security", feature = "compliance"))]
        {
            let plugin = self.security.security_plugin.as_deref();
            let active_model = self.active_model.read().clone();
            if let Some(blocked) = chat_guard_scan::data_routing_gate(
                plugin.and_then(|p| p.credential_scanner()),
                plugin.and_then(|p| p.dlp_engine()),
                self.current_data_routing(),
                self.config_generation().as_deref(),
                &active_model,
                user_message,
            ) {
                return vec![AgentEvent::Done(blocked)];
            }
            // （2026-12-05） 数据跨境闸——#28 同一敏感级信号 ×
            // 活跃模型 region 申报 × 允许区域集。缺省关 = 零行为变化。
            // 违规事件（block 拦下 / warn 放行）都落审计链 + #53 告警
            //（申报证据面）；两闸同开时各自独立扫描（正则本地廉价）。
            let policy = self.current_data_residency();
            if let Some(blocked) = chat_guard_scan::data_residency_gate(
                plugin,
                plugin.and_then(|p| p.credential_scanner()),
                plugin.and_then(|p| p.dlp_engine()),
                &policy,
                self.config_generation().as_deref(),
                &active_model,
                &context.session_key,
                user_message,
            ) {
                return vec![AgentEvent::Done(blocked)];
            }
        }
        // Add user message to instance history.
        // （多模态）：带图片路径引用的变体（引用进 ConversationTurn.image_refs，
        // build_messages 每轮水合；无图时与 add_user_message 等价）。
        instance.add_user_message_with_images(user_message, image_refs);
        instance.set_state(crate::types::AgentState::Thinking);

        self.run_llm_loop(
            instance,
            context,
            trace_id,
            voice_playback,
            cancel_token,
            turn_budget,
        )
        .await
    }

    /// (devtool-upgrade)：派生一个**分离执行**的子代理回合。
    ///
    /// 与主路径的本质关系：不走 bus、不写 session store / chat_log（会话
    /// 只存在于本次派生的临时 instance，跑完即弃），但**复用
    /// `run_with_trace` 全链路**——工具调度、安全 8 层、guardian、hook、
    /// tier 过滤、args 校验、spill、turn_guard、 诊断回灌全部同源生效
    /// （这是与 legacy `nemesis-tools` 异步版的本质差异：子代理拥有与主
    /// loop 相同的全套治理）。最终 assistant 文本从 `Done` 事件提取。
    ///
    /// 由 `SpawnTool` 的 spawn_slot 闭包（agent_factory 组装后注入，持
    /// `Weak<AgentLoop>` 防 Arc 环）调用。
    pub async fn run_detached(&self, task: &str, opts: DetachedOpts<'_>) -> Result<String, String> {
        let events = self.run_detached_events(task, opts).await;
        // Done 优先；Error 次之；两者皆无 = 诚实报错（不编造输出）。
        let mut done: Option<String> = None;
        let mut error: Option<String> = None;
        for e in events {
            match e {
                AgentEvent::Done(m) => done = Some(m),
                AgentEvent::Error(e) => error = Some(e),
                _ => {}
            }
        }
        match (done, error) {
            (Some(m), _) => Ok(m),
            (None, Some(e)) => Err(e),
            (None, None) => Err("sub-agent produced no output".to_string()),
        }
    }

    /// Swarm：detached 会话键构造。`label` 注入段（`subagent:{label}:{uuid}`）
    /// 供日志检索与可观测；None 维持 `subagent:{uuid}` 现状。pub：
    /// spawn 闭包（agent_factory，crate 外）登记注册表时用同一派生规则。
    pub fn detached_session_key(label: Option<&str>) -> String {
        match label {
            Some(l) => format!("subagent:{}:{}", l, uuid::Uuid::new_v4()),
            None => format!("subagent:{}", uuid::Uuid::new_v4()),
        }
    }

    /// （devtool-upgrade）：[`AgentLoop::run_detached`] 的**事件
    /// 全集**变体。同一条 `run_with_trace` 链路（工具调度、安全 8 层、
    /// guardian、tier、spill、turn_guard 全部同源），但把事件 `Vec` 原样
    /// 交还调用方——headless `run` 文本模式折 Done/Error，NDJSON 模式
    /// 逐事件序列化。会话语义同 run_detached：临时 instance 跑完即弃。
    pub async fn run_detached_events(&self, task: &str, opts: DetachedOpts<'_>) -> Vec<AgentEvent> {
        // Swarm （裸提示词模式）：system_prompt 覆盖须在 AgentInstance::new
        // 之前——构造函数把它注入为 history 首轮 system turn。
        // prompt-pack pro：显式 `system_prompt` 优先（裸提示词替换）；
        // 否则 `role` 存在时把角色模板叠加到主人格之后（None = 纯继承）。
        let mut cfg = self.config.clone();
        if let Some(sp) = opts.system_prompt {
            cfg.system_prompt = Some(sp.to_string());
        } else if let Some(role) = opts.role {
            cfg.system_prompt = Some(role.render_system_prompt(cfg.system_prompt.as_deref()));
        }
        // 子代理可见性：会话键覆盖（后台续行要求快照/回灌同键）；
        // None = 默认派生（行为不变）。
        let session_key = match &opts.session_key_override {
            Some(k) => k.clone(),
            None => Self::detached_session_key(opts.label),
        };
        // 子代理可见性：外部取消令牌（注册表「终止」直达执行链）；
        // None = 自造一次性令牌（行为不变）。
        let cancel_token = opts
            .cancel_token
            .clone()
            .unwrap_or_else(|| Arc::new(tokio_util::sync::CancellationToken::new()));
        let instance = AgentInstance::new(cfg);
        if let Some(allowed) = opts.allowed_tools
            && !allowed.is_empty()
        {
            instance
                .set_detached_allowed_tools(Some(allowed.iter().map(|s| s.to_string()).collect()));
        }
        if opts.no_tools {
            instance.set_detached_no_tools(true);
        }
        // record the sub-agent nesting depth on the instance — the serial
        // dispatch reads it back (instance.detached_depth()) and injects it
        // into depth-aware tools so `agents.subagent.max_depth` is enforced.
        instance.set_detached_depth(opts.depth);
        // 模型覆盖（BUG `board.plan.model` dead-key 修复）：
        // ready-made (provider, 模型名) 对直接注入 instance——本回合
        // effective_model / call_llm_with_recovery / chat_opts per-model 键
        // 都经它消费；None 时零动作（主模型路径字节不变）。
        if let Some((provider, model)) = opts.model_swap {
            instance.set_detached_model(Some((std::sync::Arc::clone(provider), model.clone())));
        }
        // 注：workspace 继承由 agent_factory 的 SpawnConfig 提供（与主
        // instance 同目录）；standalone loop（无 workspace 概念）留空。
        let context = RequestContext {
            channel: "subagent".to_string(),
            chat_id: session_key.clone(),
            user: "subagent".to_string(),
            // 血统继承（所有权批堵洞①）：父 root 经 opts 透传（spawn 闭包
            // 传 `context.root_key()`）；None = root=自己（board/headless
            // 等无主人格路径，语义不变）。
            root_session_key: opts
                .root_session_key
                .unwrap_or(session_key.as_str())
                .to_string(),
            session_key: session_key.clone(),
            correlation_id: None,
            async_callback: None,
            tool_path_base: None,
            approval_ref: None,
            secrets: std::sync::Arc::new(Vec::new()),
            tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            // 报文归因键透传（看板项目会话化 2026-12-01 批次 2）：与下方
            // 合成 ConversationStart 的归因键同源（观察者路由与 spill 解析
            // 一致，报文与溢出同落归属会话）。None = 沿用 session_key。
            log_session_key: opts.log_session_key.clone(),
        };
        let trace_id = format!("subagent-{}", uuid::Uuid::new_v4().simple());
        // Swarm：detached 路径补合成 ConversationStart/End。run_llm_loop
        // 只发 LlmRequest/LlmResponse，而请求日志观察者（RequestLoggerObserver
        // / ClusterRequestLoggerObserver）的 active 表以 start 事件注册
        // trace_id——缺 start 则全部事件被静默丢弃，评审/子代理/无头任务的
        // LLM 调用不可回放。与 cluster_agent worker 任务同一处置。
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationStart {
            trace_id: trace_id.clone(),
            // （v3 批次 3） 报文归因键——观察者按此把 LLM 报文路由进
            // 归属会话 `llm/`（普通子代理=父会话；None=派生键落安全网）。
            // 全仓无人消费合成事件的 session_key 字段，替换安全。
            session_key: opts
                .log_session_key
                .clone()
                .unwrap_or_else(|| session_key.clone()),
            channel: "subagent".to_string(),
            chat_id: session_key.clone(),
            sender_id: "subagent".to_string(),
            content: task.to_string(),
        })
        .await;
        let start_time = std::time::Instant::now();
        let events = self
            .run_with_trace(
                &instance,
                task,
                &context,
                &trace_id,
                false,
                &cancel_token,
                (opts.max_turns > 0).then_some(opts.max_turns),
                &[],
            )
            .await;
        let duration_ms = start_time.elapsed().as_millis() as u64;
        // BUG-20261106-039：detached 回合无 chat_log 落盘点（最终行不落
        // 盘），时间线桶在此显式收口（丢弃——子代理过程可见面是事件环 P1
        // 详情视图，与单槽时代一致）。不清桶会残留到进程结束：同 loop 的
        // 父 turn finish 带键后不再误取，但 uuid 会话键永无同键 begin 可
        // 覆盖。
        let _ = self.work_recorder.finish(&session_key);
        let rounds = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::ToolCall(_)))
            .count() as u32
            + 1;
        // Done 优先、Error 次之、皆无为空串——与 run_detached 的提取一致。
        let final_response = events
            .iter()
            .rev()
            .find_map(|e| match e {
                AgentEvent::Done(m) => Some(m.clone()),
                _ => None,
            })
            .or_else(|| {
                events.iter().rev().find_map(|e| match e {
                    AgentEvent::Error(e) => Some(e.clone()),
                    _ => None,
                })
            })
            .unwrap_or_default();
        // 子代理可见性：终态回写注册表。裁决 Cancelled > Done > Failed：
        // 令牌已取消 = 用户「终止」命中（即使事件里已有 Done 也按用户意志记
        // Cancelled）；有 Done = 完成；其余（纯 Error / 空输出）= Failed。
        // registry_id 未挂载（headless 等）= 零动作。
        if let Some(id) = opts.registry_id.as_deref() {
            let status = if cancel_token.is_cancelled() {
                crate::subagent_registry::SubagentStatus::Cancelled
            } else if events.iter().any(|e| matches!(e, AgentEvent::Done(_))) {
                crate::subagent_registry::SubagentStatus::Done
            } else {
                crate::subagent_registry::SubagentStatus::Failed
            };
            let summary = events.iter().rev().find_map(|e| match e {
                AgentEvent::Done(m) => Some(m.clone()),
                _ => None,
            });
            let error = events.iter().rev().find_map(|e| match e {
                AgentEvent::Error(e) => Some(e.clone()),
                _ => None,
            });
            crate::subagent_registry::global().finish(
                id,
                status,
                Some(rounds as usize),
                summary,
                error,
            );
        }
        // 项3 子代理 steer 收口：子代理会话键是 ephemeral，运行终点把本
        // loop inbox 里未消费的 steer 一并丢弃（estop/取消/收尾窗口错过
        // 的注入诚实即逝——[父代理指令] 是瞬态指令，不重投递；后台续行
        // 由父会话驱动，子键不再进 run_llm_loop，留着只会泄漏）。
        self.inbox.clear(&session_key);
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationEnd {
            trace_id,
            session_key,
            total_rounds: rounds,
            duration_ms,
            content: final_response,
            channel: "subagent".to_string(),
            chat_id: context.chat_id,
        })
        .await;
        events
    }

    /// Resume execution from a previously saved conversation state.
    ///
    /// Unlike `run_with_trace()`, this does NOT inject a user message.
    /// The instance should already have history loaded (via `set_history()`)
    /// and a tool result injected (via `add_tool_result()`).
    pub async fn resume_execution(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        trace_id: &str,
    ) -> Vec<AgentEvent> {
        // 委托带 token 版本（自造一次性 token，行为与旧实现一致）。
        self.resume_execution_with_token(
            instance,
            context,
            trace_id,
            &tokio_util::sync::CancellationToken::new(),
            None,
        )
        .await
    }

    /// `resume_execution` 的带取消令牌变体（per-task cancel）：集群续行
    /// 任务执行前由 cluster_agent 注册 token，cancel_task 下行时可中断 LLM 循环。
    /// 语义与 [`Self::resume_execution`] 相同，仅 token 透传。
    ///
    /// 续行回主路（2026-11-12）加 `turn_budget`：None = 沿用全局预算
    /// （B 端 cluster_agent 行为不变）；A 端续行交接传 Some(20)——续行
    /// 20 轮预算语义保留（run_llm_loop 的 per-turn 覆盖闸）。
    ///
    /// BUG-20261106-039 work 桶收口职责移交调用方：本函数不再 finish——
    /// A 端续行交接的收尾在 `finalize_turn_shared`（work 键随续行回合落
    /// chat_log），B 端 cluster_agent 在本函数返回后自行 finish。此处若
    /// 保留 finish 会抢走桶，finalize 的 finish 拿到 None（work 键丢失）。
    pub async fn resume_execution_with_token(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        trace_id: &str,
        cancel_token: &tokio_util::sync::CancellationToken,
        turn_budget: Option<u32>,
    ) -> Vec<AgentEvent> {
        instance.set_state(crate::types::AgentState::Thinking);
        self.run_llm_loop(
            instance,
            context,
            trace_id,
            false,
            cancel_token,
            turn_budget,
        )
        .await
    }
}

// 异常收尾 chat_log 落盘回归（jsonl 恒恰好两行；中间正文唯一持久化面 =
// work 键，禁独立行；终局错误行禁任何旁路双份）。
#[cfg(test)]
#[path = "turn_flush_dedup_tests.rs"]
mod turn_flush_dedup_tests;
