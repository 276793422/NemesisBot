//! run_llm_loop 原样搬迁（解剖对象：轮循环/重试环/工具批/steer/estop）。
//!
//! P1 自 `loop.rs` 物理搬迁（docs/REPORT/2026-09-23_agentloop-god-object-decomposition.md §3.2）；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// 一轮（round）的结局（§4.1）：继续下一轮，或携带终局事件结束本 turn。
/// crate 内私有（白名单：不进 pub 面）——P2-5 起器官 7（run_loop.rs）
/// 与器官 8（tool_batch.rs）的统一返回面。
pub(crate) enum TurnFlow {
    Continue,
    Stop(AgentEvent),
}

/// 本 turn 的可变状态（§4.1：原 run_llm_loop 的 12 个跨轮局部变量收拢；
/// P2-4）。crate 内私有——器官 4（recovery.rs）签名按 §4.2 终态持
/// `&TurnState`，故字段需跨模块可见；不进 pub 面。
///
/// `force_stop` / `hit_async` **不进** TurnState（P2-5 退役）：它们是
/// "for 循环 break 出不去外层循环"的补偿机制；工具批次改为方法返回
/// `TurnFlow` 后即无存在必要。per-round 暂存（replay_injections /
/// replay_voice / request_had_images）由 [`AgentLoop::build_round_messages`]
/// 返回、当轮边界落盘即弃，不收拢——混进 TurnState 而忘记每轮清空 =
/// 台账跨轮累积（重构期典型自坑点，特此钉死）。
pub(crate) struct TurnState {
    /// 已消耗的 LLM 轮数（organ 5 观测轮号 / 预算判定 / 日志轮号）。
    pub(crate) turns_used: u32,
    /// 每请求连续参数校验失败计数（成功即清零；烧穿 tier 预算停轮，
    /// 防小模型同一次畸形参数烧穿 max_turns）。
    pub(crate) validation_failures: u32,
    /// max_tokens 截断续写预算（organ 6；[`MAX_LENGTH_CONTINUATIONS`] 封顶）。
    pub(crate) length_continuations: u32,
    /// M4-B（A13）：**空内容**撞 max_tokens cap 的独立计数——空产出撞 cap
    /// 不是「大文件被截断」，继续喂 continue 提示只会每轮烧一次全量 prefill
    /// 而产出为零。连续 ≥[`MAX_EMPTY_LENGTH_CONTINUATIONS`] 提前停轮（诚实
    /// 报错），不再烧剩余续写预算。内容非空即清零。
    pub(crate) empty_length_continuations: u32,
    /// ② grace-round 闩：工具轮预算耗尽后的一次终稿机会（organ 1 授予，
    /// organ 3 注入 [`GRACE_ROUND_NUDGE`]）；二次命中可恢复停轮。
    pub(crate) grace_round: bool,
    /// turn 域守卫（⑥ 交替循环 / ⑦ 退化输出 / ⑤ 写环 / ⑤′ 读环）。
    /// 每请求新建——无状态跨请求。
    pub(crate) turn_guard: crate::turn_guard::TurnGuard,
    /// ⑦ 待再注入的退化答案 nudge（瞬时——不进 history / session_log，
    /// organ 3 每次 build 后重挂，模型给出可见答案或预算耗尽为止）。
    pub(crate) degenerate_nudge_pending: Option<String>,
    /// ⑧ 待再注入的跨轮行文重复 nudge（同上瞬时模式）。
    pub(crate) repetition_nudge_pending: Option<String>,
    /// （2026-12-10 doom 卡接入技术总监前置裁决计划 批1）：doom 终级卡
    /// 前置总监裁决的 per-turn 状态（两轮预算 + 回合闸 + 待注入指令槽）。
    /// 每 turn 新建——预算自然刷新；board 侧 `doom:` 键是记录层，见计划 3.2。
    pub(crate) doom_escalation: crate::turn_guard::DoomEscalationState,
    /// 一次性 escape-hatch 闩（Accept 分支：终答在即但有未认领
    /// steer——多给一轮，防 `!` 刷屏无限续 turn）。
    pub(crate) steer_escape_used: bool,
    /// 插话专轮（steer phase，2026-11-21）：阶段进行中闩。置位 = claim
    /// 认领到非空批次且 turn 非首轮（`claim_steer_messages` 内）；清位 =
    /// 纯文本收口（judge_final_answer Accept 臂专分支）。阶段内：claim
    /// 短路（原子性——后续插话留队列，收口后排空）、纯文本响应 = 阶段
    /// 收口而非 turn 终答、预算计数豁免纯文本轮（插话自身不计入）。
    pub(crate) steer_phase_active: bool,
    /// 插话专轮豁免预算（BUG-20261122-002）：已豁免（不计 turns_used）的
    /// steer 纯文本轮数。豁免意图 = 插话回应不烧任务预算，合法消耗远低
    /// 于上限（收口 1 轮 + canvas 回灌 ≤3 + 空内容 nudge ≤3）；预算耗尽后
    /// 豁免失效、turns_used 照常增长 → max_turns 闸恢复兜底。无此闸时
    /// 策略槽（FinalJudgePolicy）恒返 RetryWithNudge 的纯文本轮既不进
    /// Accept 臂（闩不清）又豁免计数 → turns_used 冻结 → 无限 LLM 轮
    /// （builtin 裁决空内容有 empty_final_count 预算，不受此面影响）。
    pub(crate) steer_exempt_rounds: u32,
    /// message 工具中途回复旗标（2026-12-07 中途回复接线批）：本 turn 内
    /// 接线点已投递过中途回复（tool_batch 成功判定后置位，per-turn 新建
    /// 即清零）。消费点 = judge_final_answer 空终局臂——终局正文为空且本
    /// 旗标在场 → 跳过空终答 nudge，最后一条中途回复直接收作终局。
    pub(crate) mid_reply_sent: bool,
    /// 本 turn 已投递的中途回复内容（按序追加；空终局收作终局时取**最后
    /// 一条**）。与 [`Self::mid_reply_sent`] 同点维护——内容在接线点随手
    /// 暂存，判定点无需反查时间线桶。
    pub(crate) mid_reply_contents: Vec<String>,
    /// 系统续跑搁置的已验收正文段（2026-12-24 续跑吞结论修复）。Accept 臂
    /// 正文因 hook/插话/escape 续跑被搁置时入列（[`Self::hold_segment`]），
    /// 终局统一合成投递（模型回复型 [`Self::compose_final`] / 系统通知型
    /// [`Self::compose_notice`]，规则单一真相源 [`crate::held_text`]）。修复前
    /// 这些段落滞留模型历史（add_assistant_message 已记录，不销毁），对人
    /// 的四投递面全缺——Done 单值槽只装最后一次响应正文，前文登记作废
    /// （BUG 文档 2026-12-24_系统续跑搁置正文丢失终答只剩尾段：接力断链
    /// 三环节）。每 turn 新建，无跨 turn 语义。时间顺序。
    pub(crate) held_segments: Vec<String>,
    /// max_tokens 截断续写的无缝累积（同一段话的前半截）。截断轮正文入此
    /// （[`Self::push_truncated`]，不闭合段）。链的去向三种——① 下一次被
    /// 验收的纯文本是它的后半截：hold / 终局合成时**直接拼接不加段分隔**
    /// （修复前终答只剩续写段：da40 形态）；② 下一次续写换了起点（插话
    /// 阶段开启 / canvas 回灌重发 / 退化空响应后的 nudge 重答 / 空终局收作
    /// 中途回复）→ 独立成一段（[`Self::seal_seamless_prefix`]，不丢字）；
    /// ③ 模型转去调工具 → 链断（[`Self::discard_seamless`]：截断文本是
    /// 工具前中间行文，不进终局投递、改发 Work 时间线）。停轮终局（截断
    /// 预算耗尽 / 空输出撞 cap）同样消费——长答案不再只显「被截断」通知。
    pub(crate) seamless_prefix: String,
    /// break 点记录的终端原因（turn_end 边界标记不再靠文案嗅探）。
    pub(crate) terminal_reason: Option<&'static str>,
    /// turn-end 钩子（Stop 方言）续命计数；预算 = config
    /// `agents.turn_end_continues`（缺省 2=旧常量行为；**显式 0=不限
    /// opt-in**）；有限帽耗尽 → 仍停（fail-open，与 MAX_LLM_HOOK_RETRIES
    /// 同纪律）。
    pub(crate) turn_end_continues: u32,
    /// 扩展（提示词型钩子 / LLM 执行体）：turn-end 钩子返回
    /// [`crate::hooks::TurnEndDecision::Inject`] 时暂存的提示词。turn 照常
    /// 收尾（Done 照发、checkpoint 照落），`run_llm_loop` 在
    /// [`Self::finalize_turn`] 之后把它作为新的用户消息注入会话开启全新
    /// 一轮。**不受 `agents.turn_end_continues` 拦停预算约束**——永续是钩点正常执行
    /// 的自然副作用（每轮结束 Stop 钩点触发 → 注入 → 新轮 → 再触发）；
    /// estop/取消打断 turn 走非 Accept 路径，本字段保持 None，循环自然停。
    pub(crate) pending_prompt_inject: Option<String>,
    /// （WS14） canvas 语法预检回灌预算（本 turn 内计数；[`crate::canvas::MAX_SYNTAX_RETRIES`]
    /// 封顶，耗尽后诚实放行——canvas 块按普通代码块留在正文，不发 CanvasOpen）。
    pub(crate) canvas_retries: u32,
    /// turn 边界标记开关（heartbeat/cron/内部通道豁免）。
    pub(crate) log_boundaries: bool,
    /// 本 turn 的 LLM 调用选项（max_tokens/temperature/reasoning_effort）。
    pub(crate) chat_opts: crate::types::ChatOptions,
}

impl TurnState {
    /// 截断轮正文入无缝累积（器官 6）：同一段话的前半截，不闭合段。
    pub(crate) fn push_truncated(&mut self, content: &str) {
        self.seamless_prefix.push_str(content);
    }

    /// 截断链闭合为独立段：未闭合的截断累积入持有列、清零。用于下一次
    /// 续写**换了起点**、不再是同一段话后半截的情形——插话阶段开启（器官
    /// 2 claim 置位处：模型接下来回应的是插话，原任务的续写在其后另起）、
    /// canvas 预检回灌（模型整条重发，可能与前缀重叠）、退化空响应后的
    /// nudge 重答（接着写或从头重发无法判定）、空终局收作中途回复（独立的
    /// 一条完整回复）。这些去向下前缀与后续正文都加分隔——不丢字也不粘连。
    pub(crate) fn seal_seamless_prefix(&mut self) {
        if !self.seamless_prefix.is_empty() {
            self.held_segments
                .push(std::mem::take(&mut self.seamless_prefix));
        }
    }

    /// 截断链断裂：未闭合的截断累积从终局投递面摘除，返回被摘除的文本
    /// （调用方按工具前中间行文发布到 Work 时间线——与未截断工具轮行文
    /// 同待遇：未截断时这段行文本就经 emit_round_output 可见，不因截断
    /// 续写一轮反而对人的面全缺）。用于模型转去调工具：截断文本不是终答
    /// 的前半截（终答要等工具结果之后另写）。
    pub(crate) fn discard_seamless(&mut self) -> String {
        std::mem::take(&mut self.seamless_prefix)
    }

    /// hold：被系统续跑（turn-end hook / 插话收口 / steer escape）搁置的
    /// 已验收正文入列。未闭合的截断累积（seamless_prefix）与本次正文同属
    /// 一段——并入段首后清零（截断续写后再 hook 续跑：前缀 + 续写正文 =
    /// 被搁置的完整一段）。纯空白段不入列。
    pub(crate) fn hold_segment(&mut self, content: &str) {
        let mut seg = std::mem::take(&mut self.seamless_prefix);
        seg.push_str(content);
        if !seg.trim().is_empty() {
            self.held_segments.push(seg);
        }
    }

    /// 持有正文整体（持有段 + 未闭合截断累积）——系统通知型终局附在通知
    /// 之后的那部分。无持有 = 空串。
    pub(crate) fn held_body(&self) -> String {
        crate::held_text::compose_reply(&self.held_segments, &self.seamless_prefix, "")
    }

    /// 模型回复型终局合成（单一出口）：`held₁ SEP … SEP (截断前缀 + 本次
    /// 正文)`——持有段按时间顺序加分隔，截断前缀与续写正文语义同段**不
    /// 加分隔**。**无持有且无前缀时返回值与 content 逐字节一致**——无续跑
    /// 轮次零行为变化的锚点（既有 golden/回归全靠此不变量）。规则纯函数
    /// 见 [`crate::held_text::compose_reply`]。
    pub(crate) fn compose_final(&self, content: &str) -> String {
        crate::held_text::compose_reply(&self.held_segments, &self.seamless_prefix, content)
    }

    /// 系统通知型终局合成（取消 / 急停 / 暂停 / 停轮报错 / GiveUp / 钩子
    /// 否决 / 集群中间消息…）：`通知 + 换行 + 澄清行 + SEP + 持有正文`——
    /// 通知恒在最前（机器可读的类别行 / 恢复指引留在首段），澄清行向人
    /// 说明后文是什么。无持有返回通知文案**逐字节不变**。规则纯函数见
    /// [`crate::held_text::compose_notice`]。
    pub(crate) fn compose_notice(&self, notice: &str, clarifier: &str) -> String {
        crate::held_text::compose_notice(notice, clarifier, &self.held_body())
    }

    /// 系统通知型终局事件的统一出口（骨架消费：器官 1 轮顶终局——取消 /
    /// 急停 / 三类暂停，探针注记追加**之后**；器官 3 pre-hook 否决与器官 4
    /// LLM 调用面的 `Err(Done)`——取消 / 急停 / post-hook 否决；器官 8
    /// escalation 停轮）。`Done(通知)` = 有持有时合成（澄清行按文案选：
    /// [`interrupt_clarifier`]）；`Error` 是契约面（类别行被下游
    /// `strip_prefix` 解析、未知整串消费者）**原样透传不合成**；其余事件
    /// 原样。有持有时正文滞留模型历史而对人的面全缺，是续跑吞结论的
    /// 同一缺口在打断出口的形态（三方同款：goose 中断保存已流出输出并
    /// 补回应、codex 打断路径显式交付 last_agent_message、crush 取消轮落
    /// 盘防停机吞——flush 须在 loop 尚存活的窗口内完成，本方法在出口
    /// 同步调用即满足）。
    pub(crate) fn flush_terminal_event(&self, ev: AgentEvent) -> AgentEvent {
        match ev {
            AgentEvent::Done(msg) => {
                AgentEvent::Done(self.compose_notice(&msg, interrupt_clarifier(&msg)))
            }
            other => other,
        }
    }
}

/// 通知文案对应的澄清行：取消文案（单一真相源
/// [`super::recovery::CANCEL_DONE_MSG`]）→ 取消；急停文案（三种措辞共用
/// [`super::recovery::ESTOP_DONE_PREFIX`] 前缀）→ 急停；其余（暂停 /
/// 停轮报错 / 钩子否决 / escalation…）→ 通用。
fn interrupt_clarifier(msg: &str) -> &'static str {
    if msg == super::recovery::CANCEL_DONE_MSG {
        crate::held_text::CANCEL_HELD_CLARIFIER
    } else if msg.starts_with(super::recovery::ESTOP_DONE_PREFIX) {
        crate::held_text::ESTOP_HELD_CLARIFIER
    } else {
        crate::held_text::NOTICE_HELD_CLARIFIER
    }
}

/// max_tokens 截断续写预算上限（organ 6）——真超限的大文件要给出清晰
/// 报错，而不是无限续写。
const MAX_LENGTH_CONTINUATIONS: u32 = 5;

/// 插话专轮豁免轮预算（BUG-20261122-002）——合法序列上限远低于此值
/// （收口 1 轮 + canvas 回灌 ≤3 + 空内容 nudge ≤3），只拦病态恒拒循环
/// （策略槽对纯文本候选恒返 RetryWithNudge：闩不清 + 豁免冻结
/// turns_used → max_turns 闸失效）。预算耗尽 = 豁免失效，轮照常计入。
const MAX_STEER_EXEMPT_ROUNDS: u32 = 8;

/// M4-B（A13）：空内容撞 cap 的续写容忍上限——第 1 次按截断续写（偶发
/// 瞬态），连续第 2 次提前停轮（诚实报错），不再烧剩余 length-continuation
/// 预算。集群续行循环（loop_continuation）同值复用——截断续写语义一处
/// 定义，两处不漂移。
pub(crate) const MAX_EMPTY_LENGTH_CONTINUATIONS: u32 = 2;

/// 器官 6 的续写提示（单轮追加在截断正文后的 user 消息）。集群续行循环
/// （loop_continuation）同文复用——续写语义一处定义，两处提示不漂移。
pub(crate) const LENGTH_CONTINUE_PROMPT: &str = "Output limit reached. Continue exactly where you left off — \
     no recap, no apology. If you were writing a large file, \
     break it into smaller writes.";

/// （2026-11-02 改进项三期） 流中断拼接续写提示：语境是「流被中断」而非
/// 「输出撞上限」，措辞与 LENGTH_CONTINUE_PROMPT 同族但场景化。partial 作
/// assistant 前缀 + 本提示追加，模型从中断点续写。
pub(crate) const STREAM_CONTINUE_PROMPT: &str = "Your previous response was interrupted mid-stream. \
     Continue exactly where you left off — no recap, no apology. \
     If you were writing a large file, break it into smaller writes.";

/// 插话专轮语义包（瞬时 system 注入，不落盘；阶段每轮重建注入，阶段关
/// 即消失——grace/repetition nudge 同族形态）。语义 = 当前处于用户插话
/// 处理阶段：先完整处理插话内容（可调用全部工具，AgentLoop 零裁剪），
/// 完成后给出插话回应文本（回应实时出站，随后回到原任务）。
/// `[E2E_STEER_CONTRACT]` 前缀供 e2e mock LLM 判路由（对真实模型无害）。
pub(crate) const STEER_PHASE_CONTRACT: &str = "[E2E_STEER_CONTRACT] You are now handling a \
     mid-turn user interjection (steer). Fully handle the user's interjection first — you may \
     call any tool exactly as usual. When the interjection is handled, reply with a SHORT \
     standalone text answer addressing the interjection only (it is delivered to the user \
     immediately as a mid-turn response). The original task resumes automatically right after \
     your reply.";

/// 插话阶段收口后的外层续跑引导（持久 user 消息，LENGTH_CONTINUE_PROMPT
/// 家族同形态——不进气泡，尾随插话交换进入 LLM 上下文）。
/// `[E2E_STEER_RESUME]` 前缀供 e2e mock LLM 判路由。
pub(crate) const STEER_RESUME_PROMPT: &str = "[E2E_STEER_RESUME] The interjection has been \
     handled and its answer was delivered to the user. Resume the original task exactly where \
     you left off — no recap of the interjection exchange.";

impl AgentLoop {
    /// Core LLM loop shared by `run_with_trace()` and `resume_execution()`.
    ///
    /// `turn_budget`: per-turn tool-round override. When set (>0) it
    /// REPLACES `config.max_turns` for this turn — the per-fire budget of a
    /// cron continuation. Exhaustion reuses the grace-round semantics (one
    /// finalize round, then a resumable stop with reason `budget_exhausted`).
    pub(crate) async fn run_llm_loop(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        trace_id: &str,
        voice_playback: bool,
        cancel_token: &tokio_util::sync::CancellationToken,
        turn_budget: Option<u32>,
    ) -> Vec<AgentEvent> {
        let mut events = Vec::new();

        // durable turn boundary markers. Heartbeat sessions are
        // exempt — they run periodically and would grow heartbeat.jsonl
        // without bound (3+ boundary lines per beat, forever).
        // 4th-pass fix: the heartbeat exemption keys on the CONTEXT user
        // marker (set by process_heartbeat), not the session_key — a real
        // user session could legitimately be named "agent:heartbeat" and
        // would have been silently exempted from boundary logging.
        // Round-5 fix: cron-originated turns are exempt too (user=="cron",
        // set by run_agent_loop_internal when cron_job_id metadata is
        // present) — a recurring cron on a persistent session grows the
        // boundary sidecar unboundedly otherwise.
        // 续行回主路（2026-11-12）：user=="continuation"（bus.rs
        // run_continuation_turn 设置）同样豁免——续行回合落主会话，边界
        // sidecar 会随每次异步回灌无界增长（与 heartbeat/cron 同一失败形态）。
        let log_boundaries = context.user != "heartbeat"
            && context.user != "cron"
            && context.user != "continuation"
            && !is_internal_channel(&context.channel);
        if log_boundaries {
            crate::chat_log::append_boundary_event(&context.session_key, "turn_start", "");
        }

        // 本 turn 可变状态收拢（§4.1 TurnState：12 跨轮局部变量；P2-4）。
        // 字段语义见类型定义处注释。
        // Work 时间线（2026-10-30）：turn 开始重置本会话键的累加桶——同
        // 键上一 turn 的残余（中断/续行未消费）就此丢弃；其他键的桶不动
        // （spawn/评审等 detached 任务与父 turn 并发，BUG-20261106-039）。
        // 喂入点在 emit_round_output 与 ToolEventHook（同点同源），取走
        // 在 turn.rs 最终回复落盘。
        self.work_recorder.begin(&context.session_key);
        // turn 开始先对账发布 config 代（2026-11-10 live 冒烟抓出的时序缝）：
        // chat_opts（effort/max_tokens）在下面 TurnState 构造时一次性读取
        // config 代，而 round 开始的 check_config_reload 在循环内、晚于
        // 构造——探针自动修正（C）运行中写盘后，本 turn 仍会发旧档位
        // （多花一轮 400+剥键，B 还会在已修对的配置上误标 stale）。此处
        // 先发布，round 开始的检查点继续兜 mid-turn 变化。
        self.check_config_reload();
        // 通用授权决策器：turn 开始清零漂移信号。TurnState（含
        // turn_guard 失败计数）每 turn 重建，而 SecurityPlugin 的漂移表
        // 跨 turn 持久——不清零则下一 turn 首个 dispatch 会读到上一 turn
        // 的陈旧连击数（漂移是 turn 内语义）。0 = 表内清除。
        // compliance 双闸（批 0 编译裁剪）：漂移追踪属 #41 W5 增强包射程
        //（SecurityPlugin 侧方法挂 compliance cfg）。
        #[cfg(all(feature = "security", feature = "compliance"))]
        if let Some(plugin) = self.security.security_plugin.as_deref() {
            plugin.set_session_drift(&context.session_key, 0);
        }
        let mut st = TurnState {
            turns_used: 0,
            validation_failures: 0,
            length_continuations: 0,
            empty_length_continuations: 0,
            grace_round: false,
            turn_guard: crate::turn_guard::TurnGuard::new(),
            degenerate_nudge_pending: None,
            repetition_nudge_pending: None,
            doom_escalation: crate::turn_guard::DoomEscalationState::default(),
            steer_escape_used: false,
            steer_phase_active: false,
            steer_exempt_rounds: 0,
            mid_reply_sent: false,
            mid_reply_contents: Vec::new(),
            held_segments: Vec::new(),
            seamless_prefix: String::new(),
            terminal_reason: None,
            turn_end_continues: 0,
            pending_prompt_inject: None,
            canvas_retries: 0,
            log_boundaries,
            chat_opts: crate::types::ChatOptions {
                // max_tokens: per-model `max_output_tokens` from config if
                // declared (each model's real output ceiling, not a blanket
                // cap — large files write in one shot instead of
                // truncating); else agents.defaults.max_tokens; else 64K
                // (DEFAULT_MAX_TOKENS, 2026-10-23 P0 — 旧值 8192 是小模型
                // 时代遗产，思考型模型 + 大参数工具调用必然撞顶).
                // temperature 0.7.
                // detached 模型覆盖回合（BUG 2026-10-08 dead-key 修复）按
                // 覆盖模型名查 per-model 键。
                max_tokens: Some(
                    self.current_max_tokens_override(instance.detached_model_name().as_deref())
                        .unwrap_or(nemesis_types::capability::DEFAULT_MAX_TOKENS as u32),
                ),
                // temperature: agents.defaults.temperature（BUG-20261204-023
                // 死键接活——此前恒硬编码 0.7，dashboard/env/迁移写路径全部
                // 落空；世代快照读，改键下一轮生效。缺键回落 0.7 零漂移）。
                temperature: Some(self.current_temperature()),
                // H4 (half): per-model reasoning effort from config.json.
                // (2026-11-09)：会话级 override（chat.set_effort）优先；
                // 无 override（或已清除）回落 config 模型级解析，原路径
                // 字节不变。杂务通道（aux 强制 off）走独立路径不受影响。
                reasoning_effort: self.session_effort(&context.session_key).or_else(|| {
                    self.current_reasoning_effort_override(
                        instance.detached_model_name().as_deref(),
                    )
                }),
                ..Default::default()
            },
        };

        // K1b 沿革：此处曾有 `'turn:` 标签，供 LLM post-hook 重呼环
        // `break 'turn` 直停本 turn；P2 器官化后各出口改经器官返回值
        // （§4.3 Err/Stop 约定）由骨架统一 push + break，标签闲置遂除
        // （P2-5）。裸 `break` 仍只跳出最近层循环，语义不变。
        loop {
            // 器官 1（§4.2）：MCP/config 热重载 + cancel/estop 顶检 +
            // max_turns/grace/cron 预算判定。Some = (终局事件, 终端原因)。
            if let Some((mut ev, reason)) =
                self.prepare_round(turn_budget, cancel_token, &mut st, context.user == "cron")
            {
                if let Some(r) = reason {
                    st.terminal_reason = Some(r);
                }
                // （2026-10-15 收尾保障） 预算暂停前的收尾编译探针——
                // 本轮写过代码时跑一次快速编译检查，把树状态诚实注记进
                // 暂停消息（只报告不回滚；无写操作/配置关/无生态标记全部
                // 静默直通，暂停消息一字不动）。
                if matches!(reason, Some("budget_exhausted") | Some("max_turns")) {
                    self.attach_pre_pause_probe_note(&mut ev, &st).await;
                }
                // 续跑搁置 flush（2026-12-24）：有持有正文时在通知文案
                // （含上方探针注记）之后合成投出——通知在前、类别行留在
                // 首段；无持有事件逐字节不变。
                events.push(st.flush_terminal_event(ev));
                break;
            }

            // （集群无人值守硬化 A2） 会话 token 预算顶检。hard ≥100% =
            // 终局 Error（文案以 SESSION_TOKEN_BUDGET_MARKER 开头——worker
            // classify_terminal_failure 识别为 fail_class=token_budget，走
            // 既有 error 回调链回 master）；soft ≥75% = 一次性提示 + 压缩，
            // 继续本轮。budget=0（关，默认）时器官零开销直通。
            if let Some(ev) = self.check_session_budget(instance, context).await {
                st.terminal_reason = Some("token_budget");
                events.push(ev);
                break;
            }

            // L13-b（2026-11-03 三期）：mandate 轮顶检。时限过期 / token
            // 预算超限 / 调用次数超限 = 终局 Error（文案以
            // MANDATE_VIOLATION_MARKER 开头——worker classify_terminal_failure
            // 识别为 fail_class=mandate_violation，走既有 error 回调链回
            // master，board_review 按能力类失败处理）。guard 缺席（任务无
            // mandate = 旧行为）零开销直通。
            if let Some(ev) = self.check_mandate_round(instance, context) {
                st.terminal_reason = Some("mandate_violation");
                events.push(ev);
                break;
            }

            // （2026-11-19） 全局用量配额顶检。usage.budget 四维
            // 各 0 = 关（显式 0 恒关；缺省按安全档位——basic/off 全关
            // 零开销直通，standard/strict token 维档位默认 2M/20M，
            // 费用维恒显式配置才生效，BUG-20261215-017 doc 契约修正）；
            // 任一超限 = mode=reject 终局停车 / mode=warn 只告警。
            // data_store 缺席/聚合失败 = 诚实下界
            // （按 0 放行，宁可晚炸不误炸）。
            if let Some(ev) = self.check_usage_budget_round(instance, context) {
                st.terminal_reason = Some("usage_budget");
                events.push(ev);
                break;
            }

            // 轮顶压力闸（2026-11-27，turn 中途自动压缩；同日第二批起为
            // **唯一**压缩点）：与 turn 末同一条 maybe_update_summary 路径
            // ——自量压力（混合信号）、自带全套守卫（tool-safe 边界/
            // 推进闸/空转前缀闸/失败退避/policy 槽），低压 = 纯计算 no-op
            // 零事件。压缩期间走既有 compaction_start 徽章 + 完成注记，UI
            // 零新增。estop/cancel 已由上方器官 1 顶检兜住；此处再查一次
            // 取消（器官间隙窗口），已取消不花几分钟压一个将死的 turn。
            // 压缩失败/无进展 = 诚实早退，turn 照常继续（撞 overflow 仍有
            // 下方应急链兜底，fail-open 叠加）。
            //
            // 轴规则（2026-11-27 第二批，轮末点停用后承接全部触发职责）：
            // turns_used == 0（turn 尚无完成轮）+ compact_boundary 开 =
            // 任务边界轴（B17 soft 位——「边界压缩」从 turn N 尾挪到
            // turn N+1 头，仍是任务边界、仍带余量，最终回复不再被压缩
            // 卡住）；其余恒标准触发位（中途压缩 =「别撞墙」到点即压）。
            // steer 豁免轮不计 turns_used——首个有效轮之前恒属边界，语义
            // 自洽（豁免轮本就是无进展重试，没开始真活）。
            if !context.session_key.is_empty() && !cancel_token.is_cancelled() {
                let at_boundary = st.turns_used == 0 && self.current_compact_boundary();
                self.maybe_update_summary(
                    instance,
                    &context.session_key,
                    &context.channel,
                    &context.chat_id,
                    at_boundary,
                )
                .await;
            }

            // 器官 2（§4.2）：inbox claim → @file 展开 → URL 媒体预取 →
            // 附加链 → chat_log 落行。
            self.claim_steer_messages(instance, context, &mut st).await;

            // 器官 3（§4.2）：memory 预取 + annotated build + 瞬时注入族 +
            // LLM pre-hooks + tool_defs + LlmRequest observer + boundary
            // marker/T8 台账。Err = hook 拦截终局。
            let (messages, tool_defs, active_model, request_had_images, round_start) = match self
                .build_round_messages(instance, context, trace_id, voice_playback, &st)
                .await
            {
                Ok(v) => v,
                // Err = LLM pre-hook 否决终局（通知型 Done）——有持有正文
                // 时合成投出（2026-12-24 续跑吞结论修复）。
                Err(ev) => {
                    events.push(st.flush_terminal_event(ev));
                    break;
                }
            };

            // 器官 4（§4.2）：LLM 调用 + 上下文/429/transient 三恢复环 +
            // post-hooks——P2-1 搬入 loop/recovery.rs。终局出口经 Err 返回
            // 事件（§4.3 约定），骨架在此统一 push + break。
            // （cache-warmer） 开关开启时快照本轮请求（消息 + 工具 defs
            // 字节级副本）——warm 重放 = 同一请求 max_tokens=1，快照是「前缀
            // 字节不变」的唯一真相源（纪律同源）。默认关 = 仅一次新鲜读，
            // 无克隆；多轮 turn 后写覆盖 → 天然收敛到最后一轮请求。
            // detached 模型覆盖回合不快照——warm 重放走 loop 主 provider/
            // 主模型，与覆盖请求不同源（重放会打到错误模型）。
            let warm_snapshot = if self.cache_warmer_capture_enabled()
                && instance.detached_model_name().is_none()
            {
                Some((messages.clone(), tool_defs.clone()))
            } else {
                None
            };
            let mut response = match self
                .call_llm_with_recovery(
                    instance,
                    context,
                    trace_id,
                    messages,
                    tool_defs,
                    &active_model,
                    cancel_token,
                    voice_playback,
                    request_had_images,
                    round_start,
                    &st,
                )
                .await
            {
                Ok(resp) => {
                    if let Some((msgs, tds)) = warm_snapshot {
                        self.store_warm_candidate(
                            &context.session_key,
                            msgs,
                            tds,
                            active_model.clone(),
                        );
                    }
                    resp
                }
                // Err = LLM 调用面终局：取消 / 急停 / post-hook 否决是
                // 通知型 Done——有持有正文时合成投出（2026-12-24 续跑吞
                // 结论修复：打断出口同样是「正文滞留模型历史、对人的面
                // 全缺」）；LLM 错误是 Error 契约面，原样透传。
                Err(ev) => {
                    events.push(st.flush_terminal_event(ev));
                    break;
                }
            };

            // 插话专轮预算（2026-11-21 用户拍板：插话自身不计入，插话触发
            // 的工具流程计入）——阶段内纯文本轮 = 收口轮，不计入；含工具
            // 调用的轮照常计数。豁免带独立预算（BUG-20261122-002，
            // MAX_STEER_EXEMPT_ROUNDS）：策略槽可对纯文本候选恒返
            // RetryWithNudge——此类轮不进 Accept 臂（闩不清）、又落进本
            // 豁免 → turns_used 冻结、max_turns 闸永不触发（builtin 裁决
            // 空内容有 empty_final_count 预算不受影响）。预算耗尽 = 豁免
            // 失效、轮恢复计入，max_turns 闸兜底终局。
            if !(st.steer_phase_active
                && response.tool_calls.is_empty()
                && st.steer_exempt_rounds < MAX_STEER_EXEMPT_ROUNDS)
            {
                st.turns_used += 1;
            } else {
                st.steer_exempt_rounds += 1;
            }

            // 器官 5（§4.2 → observer.rs）：LlmResponse observer 事件 +
            // data store 计价明细。
            let round_duration = round_start.elapsed();
            self.record_round_usage(
                context,
                trace_id,
                &active_model,
                &mut response,
                round_duration,
                st.turns_used,
            )
            .await;

            // A1（缺陷整改批次 2026-11-14）：会话轨迹的轮次锚点。反思侧
            // avg_rounds / avg_tool_calls_per_round 从此读真实 LLM 轮数——
            // tool_call 事件只刻画工具节奏，llm_turn 是「一轮对话完成」的
            // 标记，build_conversation_traces 把两者合并成完整轨迹。
            // session_key 与经验台账同格式（tool_dispatch 先例）。
            #[cfg(feature = "forge")]
            if let Some(ref forge) = self.forge {
                // 与经验记录同闸：runtime 主开关关 = 不写观测数据。
                if forge.is_enabled() {
                    forge
                        .record_trace_event(nemesis_forge::trace::TraceEvent {
                            id: uuid::Uuid::new_v4().to_string(),
                            event_type: "llm_turn".into(),
                            session_key: format!("{}:{}", context.channel, context.chat_id),
                            timestamp: chrono::Local::now().to_rfc3339(),
                            data: serde_json::json!({}),
                        })
                        .await;
                }
            }

            // 自查②（2026-10-18 B 级清零；R2 2026-10-22 口径补全；B2 实报
            // 锚定）：provider 实报输入 token 进 compaction 混合触发信号
            // 缓存（完整输入 = prompt + cache_creation + cache_read，P8 会
            // 话预算记账同口径，`usage_full_input` 单一真相源）；锚点 =
            // 此刻 history.len()——note 点在本轮 assistant turn 追加之前
            // （handle_length_continuation / judge_final_answer 才追加），
            // 恰为请求构建时长度，锚后切片只含新增轮次。无 usage 的 lane
            // 不写 = 纯估算诚实回落。
            if let Some(ref usage) = response.usage {
                self.note_compaction_provider_signal(
                    &context.session_key,
                    super::token_budget::usage_full_input(usage),
                    instance.get_history().len(),
                );
            }

            // 器官 6（§4.2）：max_tokens 截断续写判定。Some(Continue) =
            // 截断已追加续写提示（continue 下一轮）；Some(Stop) = 续写
            // 预算耗尽终局；None = 未截断（计数清零）落回终答判定。
            match self.handle_length_continuation(instance, context, &response, &mut st) {
                Some(TurnFlow::Continue) => continue,
                Some(TurnFlow::Stop(ev)) => {
                    events.push(ev);
                    break;
                }
                None => {}
            }

            // ⑧ Cross-round prose repetition: if the model's content is
            // near-identical to the previous round's, queue a transient nudge
            // for the next build. Catches "saying the same thing while churning
            // tools" — a loop ⑥ cannot see (it watches tool results, not prose).
            if let Some(nudge) = st.turn_guard.check_text_repetition(&response.content) {
                info!("[AgentLoop] loop guard: response content repeating across rounds; nudging");
                st.repetition_nudge_pending = Some(nudge);
            } else {
                st.repetition_nudge_pending = None;
            }

            // 器官 7（§4.2）：终答判定。Some(Continue) = 续轮（steer
            // escape / turn-end hook / 退化 nudge 三出口归一）；Some(Stop)
            // = 终局事件（push + break）；None = 非终答落器官 8。
            match self
                .judge_final_answer(instance, context, &response, &mut st)
                .await
            {
                Some(TurnFlow::Continue) => continue,
                Some(TurnFlow::Stop(ev)) => {
                    events.push(ev);
                    break;
                }
                None => {
                    // 截断链断裂（2026-12-24 续跑吞结论修复）：非终答 =
                    // 模型转去调工具——上一轮截断累积的正文是工具前中间
                    // 行文，不是终答的前半截，摘出终局投递面；按未截断
                    // 工具轮行文同待遇发布到 Work 时间线（器官 8 只发布
                    // 本轮行文，截断那轮的行文此前对人的面全缺）。
                    let dropped = st.discard_seamless();
                    self.emit_round_output(&context.session_key, &context.chat_id, &dropped, None);
                }
            }

            // 器官 8（§4.2 → tool_batch.rs）：中间消息落账 + 批次执行。
            // Continue = 批次毕；Stop = 终局事件 push + break（批内
            // cancel/estop 亦走此出口——2026-10-31 双发遗留修正后单发）。
            match self
                .execute_tool_batch(
                    instance,
                    context,
                    trace_id,
                    &response,
                    cancel_token,
                    &mut st,
                    &mut events,
                )
                .await
            {
                TurnFlow::Continue => continue,
                TurnFlow::Stop(ev) => {
                    events.push(ev);
                    break;
                }
            }
        }

        // 器官 9（§4.2）：turn 收尾——state Idle + turn_end 边界标记。
        self.finalize_turn(instance, context, cancel_token, &st);

        // 扩展（提示词型钩子 / LLM 执行体）：turn **完整收尾后**注入。
        // Done 已发、checkpoint 已落、前端已看到本轮回复——注入发生在轮与
        // 轮之间。通道 = inbox next-turn 队列（gate 排队同款机理，用户拍板
        // 「按正常方式执行 HOOK 点」）：enqueue 进 inbox → run_llm_loop 返回
        // → process_admitted 尾部 drain_next_turn_queue 取队首 → reinject_tx
        // 回灌 inbound mpsc → run_bus 消费 → pump_dispatch 正常闸门（estop
        // 早期闸 / 会话路由全生效）。**零新基建**，与普通排队消息完全同路径。
        // 新轮结束 Stop 钩点再次触发 → 自然循环（永续语义）。
        // 仅 Accept 路径 armed（judge_final_answer 的 Inject 臂）；工具批次
        // Stop / GiveUp / error / cancel 出口本字段恒 None，零副作用。
        if let Some(prompt) = st.pending_prompt_inject.clone() {
            // Reject 模式：hook prompt 是 User 类形，队列认领谓词
            //（claim_head_by_mode，BUG-20261231-014）拒认领 User 头（弹回
            // 契约不变式）——enqueue 进去仍是死信（滞留 inbox 永不消费），
            // 诚实跳过（指令类不受此限：政策臂排队 + drain 类谓词放行）。
            if self.concurrent_mode == ConcurrentMode::Reject {
                warn!(
                    "[AgentLoop] prompt hook armed for session '{}' but concurrent mode is Reject \
                     (no next-turn drain path) — injection skipped, loop stops",
                    context.session_key
                );
            } else {
                // 计时锚续传（2026-11-24）：armed 必然在 turn 任务体内
                // （TurnTimelineGuard 活着），读出本轮起点烧进回灌消息——
                // 回灌轮以此起步，执行态卡 ⏱ 跨轮连续。条目不在（极端
                // 交错）= 不塞 = 旧行为。bus.rs 侧仅认 hook_prompt 章，
                // 外部消息无法伪造此锚。
                let timeline_anchor = self
                    .work_timeline_snapshot(&context.session_key)
                    .map(|e| e.turn_started_ms.to_string());
                let mut metadata: std::collections::HashMap<String, String> =
                    [("hook_prompt".to_string(), "1".to_string())]
                        .into_iter()
                        .collect();
                if let Some(anchor) = timeline_anchor {
                    metadata.insert("timeline_anchor_ms".to_string(), anchor);
                }
                let msg = nemesis_types::channel::InboundMessage {
                    channel: if context.channel.is_empty() {
                        "web".to_string()
                    } else {
                        context.channel.clone()
                    },
                    sender_id: "system".to_string(),
                    chat_id: context.chat_id.clone(),
                    content: prompt,
                    media: Vec::new(),
                    session_key: context.session_key.clone(),
                    correlation_id: String::new(),
                    metadata,
                    voice_playback: None,
                    // 直塞门（拍板永久不动）：hook_prompt 走 enqueue_for_mode
                    // 绕过 busy gate，落点即 inbox 队列本体——msg_class 必须
                    // 显式 User 才能过 detection net（User + 内部形状标记 =
                    // 拦截）；User 类无 busy/snooze 闸介入，直塞语义不变。
                    msg_class: nemesis_types::channel::MsgClass::User,
                };
                let queued = crate::inbox::QueuedMessage {
                    msg,
                    timestamp: chrono::Local::now().to_rfc3339(),
                    priority: crate::inbox::MessagePriority::Normal,
                };
                match self.inbox.enqueue_for_mode(
                    &context.session_key,
                    queued,
                    self.concurrent_mode == ConcurrentMode::Steer,
                ) {
                    crate::inbox::EnqueueOutcome::QueuedForNextTurn
                    | crate::inbox::EnqueueOutcome::QueuedForNextStep => {
                        info!(
                            "[AgentLoop] prompt hook injected (session '{}') — new round queued, \
                             begins after turn drain",
                            context.session_key
                        );
                    }
                    crate::inbox::EnqueueOutcome::Rejected
                    | crate::inbox::EnqueueOutcome::RejectedSoft => {
                        // 队满（容量/软水位）——注入未入队，循环就此停止
                        //（诚实刹车，不静默丢）。
                        warn!(
                            "[AgentLoop] prompt hook injection rejected (queue full, session '{}') \
                             — loop stops (honest brake)",
                            context.session_key
                        );
                    }
                }
            }
        }

        events
    }

    /// 器官 6（§4.2）：max_tokens 截断续写判定。返回 `Option<TurnFlow>`：
    /// `Some(Continue)` = 命中截断且续写预算未耗尽（已追加续写提示，骨架
    /// `continue` 下一轮）；`Some(Stop)` = 续写预算耗尽终局（骨架 push +
    /// break）；`None` = 未截断（计数清零，落回终答判定）。三态塞不进
    /// 「双臂 TurnFlow / None」出口约定——如实偏离（计划只给两态）。
    fn handle_length_continuation(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        response: &LlmResponse,
        st: &mut TurnState,
    ) -> Option<TurnFlow> {
        // Continue-generation on max_tokens truncation.
        // When completion hits the cap, output is cut mid-way —
        // often mid tool-call JSON, which args_validator would report as
        // "Arguments are not valid JSON" and burn the validation budget
        // (big tier budget = 2 since P2C — one truncated burn gets the
        // model a re-feed, but truncated JSON recurs every round, so
        // consecutive invalid burns still force-stop with a misleading
        // error). Detect it here: drop the truncated tool calls (executing
        // them would write a partial file / run half-formed args), keep
        // partial content, append a "continue" prompt, re-loop. Bounded so
        // a genuinely too-large file surfaces a clear error, not a loop.
        // NOTE: detection assumes chat_opts.max_tokens is Some — the agent
        // always sets Some(>0) when building chat_opts (per-model >
        // agents.defaults > DEFAULT_MAX_TOKENS). If that ever becomes None
        // (provider's own default cap), gate on is_some(): the fallback
        // could false-positive against a higher cap.
        // §6.2：翻倍阶梯发生过时优先用 escalated_to（事实值）——否则
        // config 8192 + learned floor 32768 时，完整响应 usage 10000 ≥ 8192
        // 会对未截断响应误触发 continue-generation。
        let token_cap = response
            .escalated_to
            .or(st.chat_opts.max_tokens.map(|t| t as u64))
            .unwrap_or(nemesis_types::capability::DEFAULT_MAX_TOKENS as u64);
        let hit_cap = match response.usage.as_ref() {
            // 有 usage：数值判定（精确）。§6.2：escalated_to 优先——config
            // 8192 + learned floor 32768 时，完整响应 usage 10000 ≥ 8192
            // 会对未截断响应误触发。
            Some(u) => (u.completion_tokens as u64) >= token_cap,
            // 无 usage（上游剥离 usage 的代理/流形态）：回落 finish_reason
            // 判定（2026-10-18 B 级清零）——finish_reason=="length" 是
            // provider 的权威截断信号，不依赖本地 cap 猜测（chat_opts 缺省
            // 8192 的 false-positive 风险也随之消失）。CLI lane（claude-cli/
            // codex-cli）恒 "stop"/"tool_calls"（子进程吞截断信息），此回落
            // 对它们诚实无效——无法检测就不假装检测。
            None => response.finish_reason.as_deref() == Some("length"),
        };
        if hit_cap {
            // M4-B（A13）：空内容撞 cap ≠ 大文件被截断——零产出继续喂
            // continue 提示只会每轮烧一次全量 prefill。第 1 次按截断续写
            // （偶发瞬态），连续第 2 次提前停轮（诚实报错）。
            if response.content.trim().is_empty() {
                st.empty_length_continuations += 1;
                if st.empty_length_continuations >= MAX_EMPTY_LENGTH_CONTINUATIONS {
                    warn!(
                        "[AgentLoop] empty content at token cap {} consecutive round(s); \
                         stopping early to save prefill budget",
                        st.empty_length_continuations
                    );
                    // §6.2：翻倍阶梯发生过的形态（思考烧穿）与非翻倍形态
                    // （配置上限太小）文案分开——前者给动作指引，不再误导
                    // 「上限太小没配置」。
                    let notice = match response.escalated_to {
                        Some(v) => format!(
                            "模型连续 {} 轮空输出且撞 max_tokens 上限：翻倍重试至 {} 仍为空\
                             （思考烧穿形态——思考 token 计入 max_tokens 把正文挤空）。\
                             请调大该模型条目的 max_output_tokens 或 agents.defaults.\
                             max_output_ceiling（当前封顶）后重试，或检查模型健康度。",
                            st.empty_length_continuations, v
                        ),
                        None => format!(
                            "模型连续 {} 轮空输出且撞 max_tokens 上限（{}），已提前停止续写\
                             以节省预算。请为该模型条目配置 max_output_tokens（真实输出上限），\
                             或调大 agents.defaults.max_tokens；若为思考型模型，思考 token \
                             也计入该上限。也可检查模型健康度。",
                            st.empty_length_continuations, token_cap
                        ),
                    };
                    instance.add_assistant_message(&notice, Vec::new(), None);
                    // 停轮终局走合成（2026-12-24）：此前截断轮可能已累积
                    // seamless_prefix（先非空截断续写、后连续空输出撞 cap
                    // 的序列），通知文案直接投出会丢前文。通知在前（系统
                    // 通知型），持有正文附后。
                    return Some(TurnFlow::Stop(AgentEvent::Error(
                        context.format_rpc_message(
                            &st.compose_notice(&notice, crate::held_text::NOTICE_HELD_CLARIFIER),
                        ),
                    )));
                }
                warn!(
                    "[AgentLoop] empty content at token cap ({}); continue-generation {}/{} \
                     (empty-output guard: {})",
                    token_cap,
                    st.length_continuations,
                    MAX_LENGTH_CONTINUATIONS,
                    st.empty_length_continuations
                );
            } else {
                st.empty_length_continuations = 0;
            }
            if st.length_continuations < MAX_LENGTH_CONTINUATIONS {
                st.length_continuations += 1;
                warn!(
                    "[AgentLoop] response truncated at max_tokens cap ({}); \
                     continue-generation {}/{}",
                    token_cap, st.length_continuations, MAX_LENGTH_CONTINUATIONS
                );
                // 无缝累积（2026-12-24 续跑吞结论修复）：截断正文是同一段
                // 话的前半截——入 seamless_prefix（不闭合段），续写轮终局时
                // 与后续正文直接拼接。修复前截断轮正文只进模型历史，终答
                // 只剩续写段（da40 形态：长答案只显尾巴）。
                st.push_truncated(&response.content);
                instance.add_assistant_message(
                    &response.content,
                    Vec::new(),
                    response.reasoning_content.clone(),
                );
                instance.add_user_message(LENGTH_CONTINUE_PROMPT);
                return Some(TurnFlow::Continue);
            }
            // Budget exhausted: clear, non-misleading error.
            warn!(
                "[AgentLoop] length-continuation budget exhausted; \
                 output keeps exceeding max_tokens ({token_cap})"
            );
            let notice = format!(
                "输出反复超过 max_tokens 上限（{}）被截断，文件可能太大。\
                 请调大 max_tokens，或让我分段写入。",
                token_cap
            );
            instance.add_assistant_message(&notice, Vec::new(), None);
            // 停轮终局走合成（2026-12-24）：既有截断累积（seamless_prefix）
            // 与此前 hold 段一并投出——长答案不再只显「被截断」通知。通知
            // 在前（系统通知型）。本轮被截断的正文不入：模型历史同样只
            // 记了通知（追加会让两条 assistant 消息相连，破坏 provider
            // 交替），投递文本与模型已记录文本同口径——用户说「继续」时
            // 模型从上一段截断处无缝接续。
            return Some(TurnFlow::Stop(AgentEvent::Error(
                context.format_rpc_message(
                    &st.compose_notice(&notice, crate::held_text::NOTICE_HELD_CLARIFIER),
                ),
            )));
        }
        // Complete (non-truncated) response — reset the counter.
        st.length_continuations = 0;
        st.empty_length_continuations = 0;
        None
    }

    /// 器官 7（§4.2）：终答判定——heartbeat 特例 → ⑦ 退化三判 → I1
    /// steer escape → K2 turn-end hooks → Accept 落地。`Some(Continue)`
    /// = 续轮（escape/hook/nudge 三 `continue` 出口归一）；`Some(Stop)`
    /// = 终局事件（heartbeat/Accept/GiveUp 三 push+break 出口归一）；
    /// `None` = 非终答（有未完工具调用），落器官 8 工具批次。
    async fn judge_final_answer(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        response: &LlmResponse,
        st: &mut TurnState,
    ) -> Option<TurnFlow> {
        if response.tool_calls.is_empty() || response.finished {
            // No tool calls: candidate final response. ⑦ Check for degenerate
            // (empty / whitespace-only / reasoning-only) content and nudge
            // the model to retry before accepting. Skipped for heartbeat —
            // an empty heartbeat response means "nothing to do", a valid
            // outcome, not a broken answer.
            let content = response.content.clone();
            if context.user == "heartbeat" {
                instance.add_assistant_message(
                    &content,
                    Vec::new(),
                    response.reasoning_content.clone(),
                );
                // 终局合成（2026-12-24）：heartbeat 轮内同样可能先有截断
                // 续写（seamless_prefix）——同口径合成；无持有时返回值与
                // 本轮正文逐字节一致（heartbeat 既有断言不受影响）。
                let formatted = context.format_rpc_message(&st.compose_final(&content));
                return Some(TurnFlow::Stop(AgentEvent::Done(formatted)));
            }
            // message 工具中途回复收作终局（2026-12-07 中途回复接线批，
            // 拍板 4）：终局正文为空 + 本 turn 投递过中途回复 + 非插话
            // 阶段 → 中途回复直接收作正式终局（取最后一条），不 nudge、
            // 不多跑 LLM——空终答 nudge 往返与「模型多次未给出有效答复」
            // 假警报（MAX_EMPTY_FINAL_RETRIES 耗尽）在本路径不可达；下方
            // verdict/Accept 臂/Done 全流程自然复用（替换后的非空正文走
            // 既有路径）。无中途回复的回合守卫行为逐字节不变（本块条件
            // 不命中即透传）。插话阶段不适用（steer 收口空响应走自己的
            // empty 处理——豁免预算 + RetryWithNudge，语义不同）。
            let content = if content.trim().is_empty()
                && st.mid_reply_sent
                && !st.steer_phase_active
            {
                let adopted = st.mid_reply_contents.last().cloned().unwrap_or_default();
                info!(
                    "[AgentLoop] empty final answer adopted last mid-reply ({} chars), session '{}'",
                    adopted.len(),
                    context.session_key
                );
                // 收作终局的是一条独立完整的中途回复——此前若有截断前缀
                // 未闭合，先闭合独立成段（截断前缀与中途回复不是同一段
                // 话，无缝拼接会把两段不相干文本粘在一起）。
                st.seal_seamless_prefix();
                adopted
            } else {
                content
            };
            // 循环策略槽（WASM 样板工程批 1）：终答裁决开放。Builtin =
            // 内置 TurnGuard 判定；显式裁决由宿主执行与内置完全相同的
            // 分支代码（canvas/hooks/steer/Done 骨架副作用不外泄，见
            // policy.rs 模块文档）。
            use crate::r#loop::policy::FinalJudgeVerdict;
            let verdict = {
                let input = crate::r#loop::policy::FinalJudgeInput {
                    session_key: context.session_key.clone(),
                    content: content.clone(),
                    turns_used: st.turns_used,
                    validation_failures: st.validation_failures,
                };
                let slot = self.final_judge_policy.read().clone();
                match slot.judge(&input).await {
                    FinalJudgeVerdict::Accept => crate::turn_guard::FinalAnswerVerdict::Accept,
                    FinalJudgeVerdict::RetryWithNudge(nudge) => {
                        crate::turn_guard::FinalAnswerVerdict::RetryWithNudge(nudge)
                    }
                    FinalJudgeVerdict::GiveUp(notice) => {
                        crate::turn_guard::FinalAnswerVerdict::GiveUp(notice)
                    }
                    FinalJudgeVerdict::Builtin => st.turn_guard.check_final_answer(&content),
                }
            };
            match verdict {
                crate::turn_guard::FinalAnswerVerdict::Accept => {
                    instance.add_assistant_message(
                        &content,
                        Vec::new(),
                        response.reasoning_content.clone(),
                    );
                    // 批次二（2026-10-31）：终答轮思考链以 `("", reasoning)`
                    // 形态发布——终答正文走 Done 既有通路，思考链单独成轮
                    // 供 Work 时间线 / UI 折叠展示（直答轮也能看到思考）。
                    // canvas/hook 续轮时每次 Accept 各对应一条新响应，不重发。
                    self.emit_round_output(
                        &context.session_key,
                        &context.chat_id,
                        "",
                        response.reasoning_content.as_deref(),
                    );
                    // 插话专轮收口（2026-11-21）：纯文本响应 = 阶段收口而非
                    // turn 终答。① 中间回应实时出站：note frame
                    // kind="steer_response"（role=system 投影、occupies=None
                    // ——瞬态帧不落 jsonl 行，落盘载体是 work 键的
                    // steer_response 段）+ work 时间线插话轮记回应段；
                    // ② 清阶段闩；③ 排空队列：还有排队插话 → Continue
                    // （下一轮顶 claim 开新阶段——先排空后回外层，避免外层
                    // 刚续跑又被排队插话立刻打断）；④ 队列空 → 注入续跑
                    // 引导（持久 user 消息，LENGTH_CONTINUE 家族同形态）→
                    // Continue；⑤ return——插话回应不是终答：不经 canvas
                    // 预检 / I1 escape / turn-end hook / Done。
                    if st.steer_phase_active {
                        st.steer_phase_active = false;
                        // 续跑搁置持有（2026-12-24 续跑吞结论修复）：插话
                        // 回应不是 turn 终答——下方两条 Continue 出口（排空
                        // / STEER_RESUME 续跑）之后 turn 继续跑到新终答，
                        // 本轮已验收正文若不入列将被 Done 单值槽顶掉
                        // （修复前 48b8/e17c 形态）。注记帧照发（拍板 2：
                        // busy 期实时可见面与持久气泡面并存）。
                        st.hold_segment(&content);
                        self.work_recorder
                            .record_steer_response(&context.session_key, &content);
                        info!(
                            "[AgentLoop] steer phase closed: mid-turn response delivered \
                             ({} chars), session '{}'",
                            content.len(),
                            context.session_key
                        );
                        self.send_note_badge_frame(
                            &context.channel,
                            &context.chat_id,
                            &context.session_key,
                            "steer_response",
                            &content,
                            None,
                        )
                        .await;
                        if self.inbox.has_next_step(&context.session_key) {
                            return Some(TurnFlow::Continue);
                        }
                        instance.add_user_message(STEER_RESUME_PROMPT);
                        return Some(TurnFlow::Continue);
                    }
                    // （WS14） canvas 块检出 + JS 语法预检。有问题且回灌
                    // 预算未尽 → 反馈落 user 消息续一轮（模型整条重发自纠，
                    // 与 length-continuation / turn-end hook 同一持久回灌
                    // 形态）；预算耗尽 → 诚实放行（canvas 块按普通代码块
                    // 留在正文，不发 CanvasOpen）。
                    let canvas_scan = crate::canvas::scan_canvas_blocks(&content);
                    if !canvas_scan.is_ok() {
                        if st.canvas_retries < crate::canvas::MAX_SYNTAX_RETRIES {
                            st.canvas_retries += 1;
                            let feedback = canvas_scan.feedback_text(
                                st.canvas_retries,
                                crate::canvas::MAX_SYNTAX_RETRIES,
                            );
                            warn!(
                                "[AgentLoop] canvas 预检失败（{} 处问题），回灌自纠 ({}/{})",
                                canvas_scan.issues.len(),
                                st.canvas_retries,
                                crate::canvas::MAX_SYNTAX_RETRIES
                            );
                            instance.add_user_message(&feedback);
                            // 截断链换起点（2026-12-24）：canvas 回灌后模型
                            // 整条重发自纠——新正文可能与截断前缀重叠（从
                            // 头重发）也可能只补后半截，无法判定。前缀
                            // 闭合独立成段：两种模型行为下都不丢字，也
                            // 不把重叠文本无缝粘在一起。
                            st.seal_seamless_prefix();
                            return Some(TurnFlow::Continue);
                        }
                        warn!(
                            "[AgentLoop] canvas 预检回灌预算耗尽（{} 轮），\
                             canvas 块按普通代码块放行",
                            st.canvas_retries
                        );
                    }
                    // turn escape hatch: the model is about to
                    // finish, but an unclaimed steer message arrived in
                    // the last moments — hand it to the model for one
                    // more round instead of answering past it — pending
                    // next-step input keeps the turn open. At most once
                    // per turn
                    // (steer_escape_used) so `!`-spam cannot loop the
                    // turn forever.
                    if !st.steer_escape_used
                        && self.inbox.has_next_step(&context.session_key)
                        && self.concurrent_mode == ConcurrentMode::Steer
                    {
                        st.steer_escape_used = true;
                        info!(
                            "[AgentLoop] escape hatch: pending steer at turn end, one more round"
                        );
                        // 续跑搁置持有（同插话收口）：本轮已验收正文入列，
                        // 终局统一合成——修复前 escape 续跑直接顶掉本正文。
                        st.hold_segment(&content);
                        // Loop again — the claim at the top of the next
                        // iteration injects the steer message(s).
                        return Some(TurnFlow::Continue);
                    }
                    // turn-end lifecycle hooks (Stop
                    // dialect event). Runs after the assistant message
                    // is recorded, before the Done event. `Continue`
                    // injects the hook feedback as a user message and
                    // grants one more round, bounded by
                    // `agents.turn_end_continues` (default 2 = legacy
                    // const behavior; explicit 0 = unlimited opt-in;
                    // finite cap exhausted → stop anyway, fail-open).
                    // Only the normal Accept path fires —
                    // heartbeat (its own branch above), GiveUp and
                    // error/stop paths do not.
                    //
                    // 扩展（提示词型钩子 / LLM 执行体）：`Inject` 把
                    // 提示词暂存进 st.pending_prompt_inject，turn 照常
                    // 收尾（下面的 Done 照发、finalize_turn 照跑、
                    // checkpoint 照落），收尾后由 run_llm_loop 注入开启
                    // 新一轮。**无封顶**——每轮结束 Stop 钩点再次触发，
                    // 循环是钩点正常执行的自然副作用（用户需求的永续
                    // 语义）；estop/取消打断 turn → 非 Accept 路径 →
                    // 本块不执行 → 循环自然停。
                    {
                        let lifecycle = self.hooks.lifecycle_hooks.read().snapshot();
                        if !lifecycle.is_empty() {
                            let end = crate::hooks::HookTurnEnd {
                                session_key: context.session_key.clone(),
                                channel: context.channel.clone(),
                                chat_id: context.chat_id.clone(),
                                final_content: content.clone(),
                                stop_hook_active: st.turn_end_continues > 0,
                            };
                            match crate::hooks::run_turn_end_hooks(&lifecycle, &end).await {
                                crate::hooks::TurnEndDecision::Continue { feedback } => {
                                    // 持续性预算（2026-11-23 拍板二次修订）：
                                    // `agents.turn_end_continues` 世代快照读
                                    // （改键下轮生效），缺省 2 = 修复前硬编码
                                    // 常量行为（兼容老版本）；**显式 0 = 不限
                                    // （opt-in 新特性）**；显式 N>0 = 拦 N 次，
                                    // 第 N+1 次停车 fail-open 放行（防钩子故障
                                    // 把会话钉死在续轮）。无上限时的兜底上界是
                                    // max_tool_iterations 迭代闸（每轮迭代都计数，
                                    // 到顶 grace+暂停；2026-11-23 起缺省 0=不限，
                                    // 迭代闸仅在显式配置非 0 时存在，常驻护栏 =
                                    // turn_guard 循环检测 + estop）。
                                    let cap = self.current_turn_end_continues();
                                    if cap == 0 || st.turn_end_continues < cap {
                                        st.turn_end_continues += 1;
                                        // 续跑搁置持有（2026-12-24 续跑吞结
                                        // 论修复）：hook 续跑 = 本轮已验收
                                        // 正文不作为终答投出，入列待终局统
                                        // 一合成。fail-open 臂（预算耗尽向
                                        // 下方 Done 直通）不持有——那条路
                                        // Done 照发正文。
                                        st.hold_segment(&content);
                                        if cap == 0 {
                                            info!(
                                                "[AgentLoop] turn-end hook blocked stopping \
                                                 (continue #{}, unlimited, session '{}') — \
                                                 one more round",
                                                st.turn_end_continues, context.session_key
                                            );
                                        } else {
                                            info!(
                                                "[AgentLoop] turn-end hook blocked stopping \
                                                 ({}/{}, session '{}') — one more round",
                                                st.turn_end_continues, cap, context.session_key
                                            );
                                        }
                                        instance.add_user_message(&feedback);
                                        return Some(TurnFlow::Continue);
                                    }
                                    warn!(
                                        "[AgentLoop] turn-end hook keeps blocking stop after {} \
                                         continues (agents.turn_end_continues); stopping anyway \
                                         (fail-open), session '{}'",
                                        cap, context.session_key
                                    );
                                }
                                crate::hooks::TurnEndDecision::Inject { prompt } => {
                                    st.pending_prompt_inject = Some(prompt);
                                    info!(
                                        "[AgentLoop] turn-end prompt hook armed for session \
                                         '{}' — turn finalizes normally, then a new round \
                                         starts with the injected prompt",
                                        context.session_key
                                    );
                                }
                                crate::hooks::TurnEndDecision::Stop => {}
                            }
                        }
                    }
                    // （WS14） 终答合法且含 canvas 块 → 逐块发布
                    // CanvasOpen（index 0 起递增）。放在 steer-escape /
                    // turn-end hook 判定**之后**：只有真正 Done 时才发布，
                    // 续轮重答时按新终答重新扫描，不产生双重 emit。
                    if canvas_scan.is_ok() {
                        for (index, block) in canvas_scan.blocks.iter().enumerate() {
                            self.emit_canvas_open(
                                &context.session_key,
                                &context.chat_id,
                                &block.html,
                                index,
                            );
                        }
                    }
                    // 终局合成（2026-12-24 续跑吞结论修复，单一出口）：
                    // held 段 + 截断前缀 + 本轮正文统一投递——无持有轮次
                    // compose_final 返回值与本轮正文逐字节一致（零行为变
                    // 化锚点）；有续跑轮次把被搁置的已验收段落一并送达
                    // （修复前 Done 单值槽只装最后一次响应正文，48b8/e17c
                    // 形态根修）。
                    let formatted = context.format_rpc_message(&st.compose_final(&content));
                    return Some(TurnFlow::Stop(AgentEvent::Done(formatted)));
                }
                crate::turn_guard::FinalAnswerVerdict::RetryWithNudge(nudge) => {
                    warn!(
                        "[AgentLoop] degenerate final answer (empty/no visible text); nudging retry"
                    );
                    // Record the empty attempt in history, then queue the
                    // nudge for transient re-injection on the next build.
                    instance.add_assistant_message(
                        &content,
                        Vec::new(),
                        response.reasoning_content.clone(),
                    );
                    // 截断链换起点（2026-12-24，与 canvas 回灌同款）：空
                    // 响应后的 nudge 重答——模型可能从截断处接着写，也可能
                    // 从头重发，无法判定。截断前缀闭合独立成段：两种行为下
                    // 已产出正文都不丢（丢弃则「只显尾巴」在本路径复现），
                    // 最坏是重发时前缀重复一段。
                    st.seal_seamless_prefix();
                    st.degenerate_nudge_pending = Some(nudge);
                    return Some(TurnFlow::Continue);
                }
                crate::turn_guard::FinalAnswerVerdict::GiveUp(notice) => {
                    warn!("[AgentLoop] degenerate final answer retry budget exhausted; giving up");
                    instance.add_assistant_message(&notice, Vec::new(), None);
                    // 通知型终局合成（2026-12-24）：GiveUp 前可能已有
                    // hook/插话 hold 的段落或未闭合的截断前缀——通知在前，
                    // 持有正文附后。无持有时返回值与通知文案逐字节一致。
                    let formatted = context.format_rpc_message(
                        &st.compose_notice(&notice, crate::held_text::NOTICE_HELD_CLARIFIER),
                    );
                    return Some(TurnFlow::Stop(AgentEvent::Done(formatted)));
                }
            }
        }
        // `None` = 非终答落器官 8；截断链断裂的摘除在骨架该臂统一处理
        //（`run_llm_loop` 器官 7/8 之间，工具批次唯一入口）。
        None
    }

    /// 器官 9（§4.2）：turn 收尾——state Idle + turn_end 边界标记。
    /// 终端原因取 break-site latch（`st.terminal_reason`），不从 Done
    /// 文案嗅探；`cancel_token` 入参为 cancelled 判定所需（计划签名漏列，
    /// 如实补上）。
    fn finalize_turn(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        cancel_token: &tokio_util::sync::CancellationToken,
        st: &TurnState,
    ) {
        instance.set_state(crate::types::AgentState::Idle);

        // durable turn_end marker with the terminal reason.
        // (full review): the reason comes from the break-site latch
        // (terminal_reason), not from sniffing the Done text — a model
        // reply containing the paused-after wording can no longer be
        // misclassified as max_turns.
        let end_reason = if cancel_token.is_cancelled() {
            "cancelled"
        } else {
            st.terminal_reason.unwrap_or("done")
        };
        if st.log_boundaries {
            crate::chat_log::append_boundary_event(&context.session_key, "turn_end", end_reason);
        } else if st.terminal_reason == Some("budget_exhausted") {
            // cron turns are exempt from per-turn boundary events
            // (a recurring job would grow the sidecar unboundedly), but a
            // budget-exhausted stop is a rare, one-shot terminal fact worth
            // exactly one marker — the budget's observability requirement.
            crate::chat_log::append_boundary_event(&context.session_key, "turn_end", end_reason);
        }

        // A2（2026-10-21 引入）：守卫事件随 turn 收尾落账
        // （⑥/④/⑤/⑤′/⑦/⑧/T1 nudge 总数 → `guard_event_stats` 表 →
        // `models.health` tier 校准建议）。0 事件内部短路不写行。
        self.record_guard_events_stats(
            &self.effective_model(instance),
            st.turn_guard.guard_event_count(),
        );
    }

    // -----------------------------------------------------------------------
    // Round organs（P2-3/P2-4：§4.2 器官 1-9 自 run_llm_loop 内联块收编为
    // 方法，1-4/6/9 留本文件、5 留 observer.rs、4 系 recovery.rs；跨轮
    // 可变状态经 `&TurnState`/`&mut TurnState` 传递）
    // -----------------------------------------------------------------------

    /// 器官 1：MCP/config 热重载 + cancel/estop 顶检 + ①/② max_turns cap +
    /// grace round + T3 cron 预算判定。`Some((终局事件, 终端原因))` = 结束
    /// 本 turn（骨架 push + 记 terminal_reason + break）；grace 授予写回
    /// `st.grace_round`；其余 = `None` 继续。`is_cron_turn` 取
    /// `context.user == "cron"`（run_agent_loop_internal 按 cron_job_id
    /// 设置，同 log_boundaries 的判定惯例）——预算暂停文案随来源分岔：
    /// cron 延续可续（job 未删下次 fire 重获预算），派生执行（headless
    /// run / 子代理）不可续（2026-10-15 产品验证实验 #2：run 模式撞预算
    /// 却收到 cron 文案「下次触发时会重新获得预算」，误导）。
    fn prepare_round(
        &self,
        turn_budget: Option<u32>,
        cancel_token: &tokio_util::sync::CancellationToken,
        st: &mut TurnState,
        is_cron_turn: bool,
    ) -> Option<(AgentEvent, Option<&'static str>)> {
        let turns_used = st.turns_used;
        let grace_round = &mut st.grace_round;
        // Auto-reload MCP tools if config file changed.
        self.check_mcp_reload();
        // Phase 4a: re-resolve capability tier if config.json changed on
        // disk (dashboard model add, CLI `model set-tier` while running).
        self.check_config_reload();

        // Check cancellation at the top of each iteration.
        if cancel_token.is_cancelled() {
            info!(
                "[AgentLoop] LLM loop cancelled at top of iteration, turns_used={}",
                turns_used
            );
            // 取消出口 flush（2026-12-24 续跑吞结论修复；三方同款：goose
            // 中断保存已流出输出并补回应、codex 打断路径显式交付）。这里
            // 只返回裸文案，合成统一在骨架 `flush_terminal_event`（澄清行
            // 按文案选 cancel 专用）；held 为空时返回原文案逐字节不变。
            return Some((
                AgentEvent::Done(super::recovery::CANCEL_DONE_MSG.to_string()),
                None,
            ));
        }

        // 全局急停检查：触发则立刻结束当前轮。未接线（None）时整块跳过。
        let estop_engaged = self.security.is_engaged();
        if estop_engaged {
            info!(
                "[AgentLoop] E-stop engaged at top of iteration, turns_used={}",
                turns_used
            );
            // reason 照记 "estop"（2026-10-31 与 tool_batch 批内 estop 臂同款
            // 纪律）：finalize_turn 的 end_reason 优先采 terminal_reason——
            // 缺省 unwrap_or("done") 会把急停终局谎报成 done。
            // 急停出口 flush（2026-12-24）：恢复指引文案保留在前，合成在
            // 骨架 `flush_terminal_event`（急停专用澄清行），held 非空时
            // 把已验收正文附于其后。
            let estop_notice =
                "⛔ 已急停 (E-STOP) — 已停止当前任务。发送 `nemesisbot estop --release` 恢复。";
            return Some((AgentEvent::Done(estop_notice.to_string()), Some("estop")));
        }

        // ①/② max_turns cap + grace round. max_turns == 0 means unlimited
        // (opt-in). T3: when a per-turn budget override is set
        // (cron continuation's max_rounds), it REPLACES the global cap for
        // this turn. On the first hit we grant one grace round (with
        // GRACE_ROUND_NUDGE injected below) so the model can finalize from
        // completed work; a second hit stops resumably — no work is lost.
        // M6-1（2026-10-10 机制加固）：全局预算每轮新鲜读 config.json
        // （`current_max_tool_iterations`；fallback 启动值）——dashboard/
        // CLI 改 `agents.defaults.max_tool_iterations` 即时生效，不等
        // mtime 翻转（同 tier 的热读纪律；turn_budget 仍最高优先）。
        let effective_max_turns = turn_budget.unwrap_or(
            self.current_max_tool_iterations()
                // n ≤ u32::MAX 由 resolver 上界闸保证（BUG-20261117-085）；
                // 负值→0=不限，正数 cast 安全。
                .map(|n| if n <= 0 { 0 } else { n as u32 })
                .unwrap_or(self.config.max_turns),
        );
        if effective_max_turns > 0 && turns_used >= effective_max_turns {
            if !*grace_round {
                *grace_round = true;
                info!(
                    "[AgentLoop] max_turns ({}) reached after {} turns; granting one grace round to finalize",
                    effective_max_turns, turns_used
                );
                // Fall through: this iteration runs as the grace round.
            } else if turn_budget.is_some() {
                warn!(
                    "[AgentLoop] paused after {} tool-call rounds (per-turn budget exhausted, grace round spent, cron={})",
                    effective_max_turns, is_cron_turn
                );
                // budget-driven stop, message keyed by budget
                // ORIGIN (2026-10-15): cron continuation is resumable (the
                // job that fired this turn is NOT deleted — the next fire
                // re-budgets), but a detached run (headless `run` /
                // subagent) is not — promising a "next trigger" there is a
                // lie.
                if is_cron_turn {
                    return Some((
                        AgentEvent::Done(format!(
                            "已在定时任务预算 {} 轮工具调用后暂停，已完成的工作已保存。定时任务未被删除，下次触发时会重新获得预算。",
                            effective_max_turns
                        )),
                        Some("budget_exhausted"),
                    ));
                }
                return Some((
                    AgentEvent::Done(format!(
                        "已在任务预算 {} 轮工具调用后暂停，已完成的工作已保存。本轮任务不会自动续跑——需要继续时请以更大的轮数预算重跑（run 模式：--max-turns；子代理：spawn max_turns）。",
                        effective_max_turns
                    )),
                    Some("budget_exhausted"),
                ));
            } else {
                warn!(
                    "[AgentLoop] paused after {} tool-call rounds (grace round exhausted)",
                    effective_max_turns
                );
                return Some((
                    AgentEvent::Done(format!(
                        "已在 {} 轮工具调用后暂停，已完成的工作已保存。发送下一条消息可继续，或调大 max_tool_iterations（设为 0 表示不限）。",
                        effective_max_turns
                    )),
                    Some("max_turns"),
                ));
            }
        }
        None
    }

    /// 器官 2：inbox claim → @file 展开 → URL 媒体预取 → 统一附加链 →
    /// chat_log 落行 + steer_injected 边界事件。无出口（原内联块原样）。
    async fn claim_steer_messages(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        st: &mut TurnState,
    ) {
        let log_boundaries = st.log_boundaries;
        // 插话专轮原子性（2026-11-21）：阶段进行中不再认领——后续插话留
        // 队列，收口时排空（judge_final_answer Accept 臂专分支）。已开跑
        // 的阶段不允许与后续插话合并（用户拍板：后续插话只能排队）。
        if st.steer_phase_active {
            return;
        }
        // inbox claim — before EVERY LLM call of this turn, take
        // all pending steer messages (next-step) into history as real user
        // messages (persisted: they ARE genuine user input). Placement
        // after the existing history = same position as the time/env
        // injection's protected prefix zone (appended user turn), so the
        // provider prefix stays stable.
        //
        // ROUND-5 EFFICIENCY FIX: claim BEFORE build_messages (it used to
        // run after, so every steered round built the full message list
        // twice — skills catalog scan + instruction-chain file IO + 2
        // sha256s — and threw the first build away). One build, always.
        let steer_batch = self.inbox.claim_next_step(&context.session_key);
        if !steer_batch.is_empty() {
            // 插话专轮置位（2026-11-21）：turn 非首轮（turns_used > 0）→
            // 本批插话进专轮处理（LLM 先完整处理插话并即时回应，再回外层
            // 续跑原任务）；首轮 claim 到的残留 = 新 turn 输入的一部分
            // （存量语义——正常入站消息进首轮上下文），不置位。
            if st.turns_used > 0 {
                st.steer_phase_active = true;
                // 截断链换起点（2026-12-24 续跑吞结论修复）：插话专轮开启
                // 后本轮产出的是插话回应——与截断前缀不是同一段话。前缀
                // 闭合独立成段（专轮内若再截断，续写在同一专轮内无缝），
                // 防专轮收口时把前缀和插话回应并成一段粘连。
                st.seal_seamless_prefix();
                info!(
                    "[AgentLoop] steer phase armed: {} queued message(s) claimed at round \
                     boundary (turns_used={})",
                    steer_batch.len(),
                    st.turns_used
                );
            }
            for m in &steer_batch {
                // (full review) + round-5: strip the marker via the
                // SINGLE shared rule (inbox::strip_steer_marker) — it is a
                // ROUTING signal, not content, and the same message must
                // arrive marker-free whether injected in-turn (here) or
                // replayed post-turn (drain path).
                let content = crate::inbox::strip_steer_marker(&m.msg.content).to_string();
                // steer 消息与首轮同源（原则延伸）——@文件引用同样
                // 展开（同基准/同安全闸），不因注入时点而异。
                let at_base = self
                    .workspace_root
                    .read()
                    .clone()
                    .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
                let content = crate::message_preprocess::expand_at_files(
                    &content,
                    &at_base,
                    &m.msg.channel,
                    #[cfg(feature = "security")]
                    self.security.security_plugin.as_deref(),
                    #[cfg(not(feature = "security"))]
                    None,
                );
                // （2026-09-03 二次回归） steer 消息与首轮同源——同样可能
                // 携带图片（media 引用 + 文本点名路径）。走与 process_admitted
                // 同一附加链（URL 预取 + 统一附加 + 诚实注记 + image_refs），
                // 不静默丢图。
                // 会话资产区根（2026-11-16 污染修复）：session_homes_root
                // 统一裁决。steer 与首轮同源——同样可能携带图片（media 引用 +
                // 文本点名路径）。走与 process_admitted 同一附加链（URL 预取 +
                // 统一附加 + 诚实注记 + image_refs），不静默丢图。绑定会话的
                // 预取产物落自家 home/uploads（home 已在首轮 admission 惰性
                // 分配，此处只消费）；未绑定落全局。
                let uploads_base = self.session_homes_root();
                let uploads_dir =
                    crate::session_home::resolve_session_home(&uploads_base, &context.session_key)
                        .map(|h| nemesis_path::resolve_uploads_dir_in_home(&h))
                        .unwrap_or_else(|| {
                            nemesis_path::resolve_uploads_dir_in_workspace(&uploads_base)
                        });
                let (media_for_attach, url_notes) = crate::image_attach::fetch_url_media(
                    &m.msg.media,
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
                // 同 process_admitted——降采样开关 fresh-read，产物落 uploads。
                let downscale_dir = self.current_image_downscale().then(|| uploads_dir.clone());
                let attach = crate::image_attach::attach_turn_images(
                    &content,
                    &media_for_attach,
                    self.workspace_root.read().as_deref(),
                    downscale_dir.as_deref(),
                    &m.msg.channel,
                    #[cfg(feature = "security")]
                    self.security.security_plugin.as_deref(),
                    #[cfg(not(feature = "security"))]
                    None,
                );
                let content = attach.merge_into_text(content);
                let content = crate::image_attach::AttachOutcome {
                    attached: Vec::new(),
                    notes: url_notes,
                }
                .merge_into_text(content);
                instance.add_user_message_with_images(&content, &attach.ref_strings());
                // （2026-09-04 四轮盲审） steer 的 chat_log 行也要带图片
                // 路径引用——首轮路径用 append_chat_log_full_with_images，
                // steer 路径却用 3 参变体丢掉 images → 会话浏览器/self-heal
                // 重建/fork 时 steer 轮的图片凭空消失（instance 里有图、
                // 落盘行无图，两套存储分叉）。
                // BUG-20261025-19：steer 行带 `"steer": true` 标记——role
                // 仍是 "user" 但不是轮首，rewind/fork 轮边界判定据此跳过
                // （否则截断点切在 steer 行上，「撤销最后一轮」只删尾巴）。
                crate::chat_log::append_chat_log_meta(
                    &context.session_key,
                    "user",
                    &format!("[steer] {}", content),
                    &crate::chat_log::ChatLogMeta {
                        // 批 C ⑥：steer 行也是真人消息（busy 中插话），
                        // 同样带来源通道标记。
                        channel: Some(m.msg.channel.as_str()),
                        images: &attach.ref_strings(),
                        steer: true,
                        ..Default::default()
                    },
                );
                info!(
                    "[AgentLoop] steer message injected before LLM call: session_key={}, len={}",
                    context.session_key,
                    m.msg.content.len()
                );
                if log_boundaries {
                    crate::chat_log::append_boundary_event(
                        &context.session_key,
                        "steer_injected",
                        &format!("len={}", m.msg.content.len()),
                    );
                }
            }
            // 插话注入注记（2026-11-20 插话打断感修复；2026-11-21 二次改版
            // ——用户拍板「注记插进 LLM 返回的过程中」）：注记同时进 work
            // 时间线（record_steer_note 注记轮——前端在思考卡/工具行同一
            // 过程流里渲染插话落点，独立注记行不再单独露出）+ jsonl 落盘
            // system 行（note_kind="steer_inject"，占行锚；前端隐藏渲染，
            // 会话浏览器/审计链照常可见）。文本自带插话内容摘要（strip_
            // steer_marker 后原文按字符截断——@文件展开后的长文不进注记，
            // byte 切片会多字节 panic）。实时徽标帧（role=system 投影）为
            // live 载体，前端收到后并入 pendingWork 注记轮。终局回复只扫
            // 瞬态 busy_receipt 徽标，注记随 work 键落盘保留。
            let steer_summary = |raw: &str| -> String {
                crate::tool_event_hook::truncate_chars(
                    crate::inbox::strip_steer_marker(raw).trim(),
                    50,
                )
            };
            let note = if steer_batch.len() == 1 {
                format!(
                    "⚡ 插话已注入本轮思考：{}",
                    steer_summary(&steer_batch[0].msg.content)
                )
            } else {
                let summaries: Vec<String> = steer_batch
                    .iter()
                    .map(|m| steer_summary(&m.msg.content))
                    .collect();
                format!(
                    "⚡ {} 条插话已注入本轮思考：{}",
                    steer_batch.len(),
                    summaries.join("；")
                )
            };
            // 时间线注记轮：claim 在上一轮工具批次之后、下一轮 LLM 输出
            // 之前——注记轮落时间线末尾即注入时刻；末轮分组规则要求叙述
            // 或思考非空，注记轮（三者皆空）不会被后续工具批次复用。
            self.work_recorder
                .record_steer_note(&context.session_key, &note);
            crate::chat_log::append_steer_inject_note(&context.session_key, &note);
            // 帧路由用最后一条插话自身的通道/聊天（注入事件归属这批消息；
            // 与 turn 上下文不一致的场景 = 插话来自另一端点）。
            if let Some(last) = steer_batch.last() {
                self.send_note_badge_frame(
                    &last.msg.channel,
                    &last.msg.chat_id,
                    &context.session_key,
                    "steer_inject",
                    &note,
                    // 注记行已落盘（system 行占行号锚）→ Some(true)。
                    Some(true),
                )
                .await;
            }
        }
        // 系统通告合并注入（2026-11-21 幻影通告根治）：busy 期间 stash 的
        // 通告在本轮下一次 LLM 调用前合并注入（与 steer claim 同位；上方
        // steer_phase_active 早退同样罩住这里——插话专轮不被掺和，通告留
        // stash 由下一边界或 turn 收口 drain）。模型侧载体 = instance 历史的
        // user 消息（框注文本——系统生成文本无媒体无 @引用，不走展开链）；
        // 持久真相 = jsonl system 注记行（note_kind="bg_notice"，全文），
        // **不是 user 行**（user 行 = 幻影通告，本批根治的事故形态）。实时
        // 徽标帧路由最后一条通告的来源端点。
        if let Some(merged) = self.inbox.drain_notices_merged(&context.session_key) {
            let framed = crate::inbox::frame_merged_notices(&merged.content);
            info!(
                "[AgentLoop] merged notice(s) injected before LLM call: session_key={}, count={}, len={}",
                context.session_key,
                merged.count,
                merged.content.chars().count()
            );
            instance.add_user_message(&framed);
            let head = crate::tool_event_hook::truncate_chars(merged.content.trim(), 50);
            let note = format!("🔔 系统通告已注入本轮（{} 条）：{}", merged.count, head);
            crate::chat_log::append_bg_notice_note(&context.session_key, &merged.content);
            self.work_recorder
                .record_steer_note(&context.session_key, &note);
            self.send_note_badge_frame(
                &merged.channel,
                &merged.chat_id,
                &context.session_key,
                "bg_notice",
                &note,
                // 注记行已落盘（system 行占行号锚）→ Some(true)。
                Some(true),
            )
            .await;
        }
    }

    /// 器官 3：memory 预取 + annotated build + 瞬时注入族（voice/grace/
    /// degenerate/repetition）+ K1b LLM pre-hooks + tool_defs 折叠 +
    /// LlmRequest observer + durable llm_request marker + T8 projection
    /// 台账（P2-3 连同 boundary marker 块一并收入——台账消费 organ 内
    /// 产物 replay_injections/replay_voice/build_annotation）。返回
    /// `(messages, tool_defs, active_model, request_had_images, round_start)`
    /// 五件套供器官 4；`Err` = hook 拦截终局事件（骨架 push + break，§4.3）。
    async fn build_round_messages(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        trace_id: &str,
        voice_playback: bool,
        st: &TurnState,
    ) -> Result<
        (
            Vec<LlmMessage>,
            Vec<crate::types::ToolDefinition>,
            String,
            bool,
            std::time::Instant,
        ),
        AgentEvent,
    > {
        let turns_used = st.turns_used;
        let grace_round = st.grace_round;
        let degenerate_nudge_pending = &st.degenerate_nudge_pending;
        let repetition_nudge_pending = &st.repetition_nudge_pending;
        let doom_directive_pending = &st.doom_escalation.directive_pending;
        let log_boundaries = st.log_boundaries;
        // P3.1 (sixth batch): auto-inject memory prefetch — async search
        // against the CURRENT (latest) user message, done OUTSIDE
        // build_messages (which is sync; search is async). Per round: the
        // latest user message changes when steer messages land, so
        // re-prefetching per LLM round keeps the section in sync with
        // what the model is about to see. Off (default) ⇒ None ⇒ the
        // build is byte-identical to pre-P3.1.
        let memory_hits: Option<Vec<String>> = self
            .prefetch_memory_context(instance, &context.session_key)
            .await;

        // Build the message list from instance history (AFTER the steer
        // claim so injected turns are already included).
        //
        // the annotated build + the injection records below
        // form this round's projection ledger — everything a later
        // byte-exact replay needs beyond the session store (the
        // transient injections are never persisted). See `crate::replay`.
        // 传会话 key——分支前情提要（Branch Context）节按会话
        // sidecar meta 注入（无摘要/非 fork 会话 = 字节不变）。
        // prompt-pack pro：同时传来源通道——Pro 体系外部通道触发
        // 来源降权节（Classic 体系该参数字节不变）。
        let (mut messages, build_annotation) = self.build_messages_with_memory_annotated_for(
            instance,
            memory_hits.as_deref(),
            Some(&context.session_key),
            Some(&context.channel),
        );
        let mut replay_injections: Vec<crate::replay::InjectionRecord> = Vec::new();
        if let Some(idx) = build_annotation.digest_index {
            replay_injections.push(crate::replay::InjectionRecord {
                index: idx,
                role: messages[idx].role.clone(),
                source: crate::replay::INJECTION_CONTEXT_DIGEST.to_string(),
                content: messages[idx].content.clone(),
            });
        }
        // （2026-12-13 稳定上下文前置批）前置稳定块 + Branch Context 两条
        // 同账：与 digest 同为 rebuilt-on-every-request 且从不持久化的
        // 注入，replay 按 index 重插（rebuild 的 sort-by-index 插入机制
        // 零改动覆盖）。
        if let Some(idx) = build_annotation.stable_index {
            replay_injections.push(crate::replay::InjectionRecord {
                index: idx,
                role: messages[idx].role.clone(),
                source: crate::replay::INJECTION_STABLE_CONTEXT.to_string(),
                content: messages[idx].content.clone(),
            });
        }
        if let Some(idx) = build_annotation.branch_index {
            replay_injections.push(crate::replay::InjectionRecord {
                index: idx,
                role: messages[idx].role.clone(),
                source: crate::replay::INJECTION_BRANCH_CONTEXT.to_string(),
                content: messages[idx].content.clone(),
            });
        }
        // （2026-12-14 缓存命中修复 F1）时间/环境快照恒尾消息同账：同
        // rebuilt-on-every-request 且从不持久化，replay 按 index 重插。
        if let Some(idx) = build_annotation.time_index {
            replay_injections.push(crate::replay::InjectionRecord {
                index: idx,
                role: messages[idx].role.clone(),
                source: crate::replay::INJECTION_TIME_SNAPSHOT.to_string(),
                content: messages[idx].content.clone(),
            });
        }
        let mut replay_voice: Option<crate::replay::VoiceAppend> = None;

        // Voice playback prompt injection: append to last user message (not stored in history).
        // （2026-12-14 F1）排除恒尾时间/环境快照消息——它 role=snapshot_role
        //（默认 user）恒在最后，rposition 不排除会错把语音后缀加到时间消息上。
        let voice_pos = messages
            .iter()
            .rposition(|m| m.role == "user")
            .filter(|&pos| Some(pos) != build_annotation.time_index);
        if voice_playback && let Some(pos) = voice_pos {
            messages[pos].content.push_str(VOICE_PLAYBACK_SUFFIX);
            replay_voice = Some(crate::replay::VoiceAppend {
                index: pos,
                suffix: VOICE_PLAYBACK_SUFFIX.to_string(),
            });
        }

        // ② Grace-round nudge. Transient — NOT persisted to instance history
        // or session_log; only this turn's message list carries it.
        if grace_round {
            messages.push(LlmMessage {
                role: "system".to_string(),
                content: GRACE_ROUND_NUDGE.to_string(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            });
            replay_injections.push(crate::replay::InjectionRecord {
                index: messages.len() - 1,
                role: "system".to_string(),
                source: crate::replay::INJECTION_GRACE_NUDGE.to_string(),
                content: GRACE_ROUND_NUDGE.to_string(),
            });
        }

        // ⑦ Re-inject a pending degenerate-answer nudge (transient, like the
        // grace nudge — never persisted to instance history / session_log).
        if let Some(nudge) = degenerate_nudge_pending {
            messages.push(LlmMessage {
                role: "user".to_string(),
                content: nudge.clone(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            });
            replay_injections.push(crate::replay::InjectionRecord {
                index: messages.len() - 1,
                role: "user".to_string(),
                source: crate::replay::INJECTION_DEGENERATE_NUDGE.to_string(),
                content: nudge.clone(),
            });
        }

        // ⑧ Re-inject a pending prose-repetition nudge (transient).
        if let Some(nudge) = repetition_nudge_pending {
            messages.push(LlmMessage {
                role: "system".to_string(),
                content: nudge.clone(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            });
            replay_injections.push(crate::replay::InjectionRecord {
                index: messages.len() - 1,
                role: "system".to_string(),
                source: crate::replay::INJECTION_REPETITION_NUDGE.to_string(),
                content: nudge.clone(),
            });
        }

        // （2026-12-10 doom 卡接入技术总监前置裁决计划 批1）：总监指令
        // 一次性注入。check_escalation 的 Remedy 臂置入 pending，本轮消
        // 息构建注入，模型产生工具调用（有进展点，tool_batch organ 处）
        // 后清除——与 ⑦/⑧ 同款瞬时模式（不进 history / session_log）。
        // 指令文本由 bot 侧总监渲染（evidence+directives+acceptance 三要
        // 素），agent 侧只透传并加稳定前缀；role=system（治理层话语，
        // 不冒充用户）。尾部追加——同族形态保 T8 replay ledger 索引不位移。
        if let Some(directive) = doom_directive_pending {
            let text = format!("{}{}", crate::turn_guard::DOOM_DIRECTIVE_PREFIX, directive);
            messages.push(LlmMessage {
                role: "system".to_string(),
                content: text.clone(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            });
            replay_injections.push(crate::replay::InjectionRecord {
                index: messages.len() - 1,
                role: "system".to_string(),
                source: crate::replay::INJECTION_DOOM_DIRECTIVE.to_string(),
                content: text,
            });
        }

        // 插话专轮语义包（2026-11-21）：阶段内瞬时 system 注入（不落盘，
        // 每阶段轮重建，阶段关即消失）。尾部追加——grace/repetition nudge
        // 同族形态，保 T8 replay ledger 已记账索引不被位移。
        if st.steer_phase_active {
            messages.push(LlmMessage {
                role: "system".to_string(),
                content: STEER_PHASE_CONTRACT.to_string(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            });
            replay_injections.push(crate::replay::InjectionRecord {
                index: messages.len() - 1,
                role: "system".to_string(),
                source: crate::replay::INJECTION_STEER_PHASE.to_string(),
                content: STEER_PHASE_CONTRACT.to_string(),
            });
        }

        debug!("[AgentLoop] Sending {} messages to LLM", messages.len());

        // K1b: LLM-call-level pre hooks. Runs AFTER messages are
        // built (nudges included) and BEFORE the LlmRequest observer
        // event — appended messages land in request_log and in the T8
        // replay ledger (byte-exact replay keeps holding).
        {
            let llm_hooks = self.hooks.llm_hooks.read().snapshot();
            if !llm_hooks.is_empty() {
                let hook_call = crate::hooks::HookLlmCall {
                    model: self.effective_model(instance),
                    session_key: context.session_key.clone(),
                    round: turns_used as usize + 1,
                };
                match crate::hooks::run_llm_pre_hooks(&llm_hooks, &hook_call, &messages).await {
                    Ok(appended) => {
                        for m in appended {
                            replay_injections.push(crate::replay::InjectionRecord {
                                index: messages.len(),
                                role: m.role.clone(),
                                source: crate::replay::INJECTION_LLM_HOOK.to_string(),
                                content: m.content.clone(),
                            });
                            messages.push(m);
                        }
                    }
                    Err(reason) => {
                        warn!(
                            "[AgentLoop] LLM hook blocked the call, turns_used={}: {}",
                            turns_used, reason
                        );
                        // 前缀常量（recovery.rs `HOOK_BLOCK_DONE_PREFIX`）：
                        // 本出口的 Done 文案带 reason 后缀，骨架
                        // `flush_terminal_event` 按前缀识别为 hook Block
                        // 终局（两出口同款识别）；合成前逐字节不变。
                        return Err(AgentEvent::Done(format!(
                            "{}{} — A registered LLM hook denied this round. Do NOT retry unless the user changes the hook policy.",
                            super::recovery::HOOK_BLOCK_DONE_PREFIX,
                            reason
                        )));
                    }
                }
            }
        }

        // Build tool definitions from registered tools for LLM function calling.
        // Mirrors Go's ToolRegistry.ToProviderDefs() which calls tool.Description() and tool.Parameters().
        // Sort by name so the order is stable across runs — a deterministic
        // tool order gives reproducible behaviour and avoids unnecessary prompt
        // variation between requests.
        // Y1 (Phase4-a): fold AFTER the tier filter — description text only,
        // byte-identical passthrough whenever folding is off/degrades.
        let tool_defs: Vec<crate::types::ToolDefinition> = self.effective_tool_defs(instance);
        debug!(
            "[AgentLoop] Sending {} tool definitions to LLM",
            tool_defs.len()
        );

        // Emit LLM request observer event.
        // F-J：经 observer_msg_values 剥掉图片 base64（见其 doc）。
        let msg_values: Vec<serde_json::Value> = observer_msg_values(&messages);
        let tool_values: Vec<serde_json::Value> = tool_defs
            .iter()
            .filter_map(|t| serde_json::to_value(t).ok())
            .collect();
        // Extract model string before emit so RwLockReadGuard doesn't span the await.
        // detached 模型覆盖回合：观测与实调一致（覆盖名经 effective_model）。
        let active_model = self.effective_model(instance);
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::LlmRequest {
            trace_id: trace_id.to_string(),
            round: turns_used + 1,
            model: active_model.clone(),
            messages_count: messages.len(),
            tools_count: tool_defs.len(),
            messages: msg_values,
            tools: tool_values,
            provider_name: String::new(),
            api_key: String::new(),
            api_base: String::new(),
        })
        .await;
        self.emit_llm_request_started(
            context,
            &active_model,
            messages.len(),
            tool_defs.len(),
            turns_used + 1,
        );

        // Call LLM.
        instance.set_state(crate::types::AgentState::Thinking);
        let round_start = std::time::Instant::now();

        // durable llm_request marker (model + size estimate,
        // no bodies). Heartbeat/internal-channel exemption (see
        // turn_start).
        //
        // projection-ledger sidecar for this round — the
        // durable record of every non-persisted injection (full bodies),
        // enabling byte-exact replay from the session store. Same
        // cron/heartbeat/internal exemption as the marker above: those
        // turns recur forever and would grow the ledger unboundedly.
        if log_boundaries {
            crate::chat_log::append_boundary_event(
                &context.session_key,
                "llm_request",
                &format!(
                    "model={} messages={} turns_used={}",
                    active_model,
                    messages.len(),
                    turns_used
                ),
            );
            // content-addressed snapshots of the instruction/tool faces
            // this round actually sent (persona edits later must not blur
            // what a historical round saw). Best-effort store; the hashes
            // are recorded either way.
            let system_prompt_sha256 = messages
                .first()
                .filter(|m| m.role == "system")
                .map(|m| crate::replay::snapshot_system_prompt(&context.session_key, &m.content));
            let tools_sha256 = crate::replay::snapshot_tool_defs(&context.session_key, &tool_defs);
            crate::replay::append_projection_record(&crate::replay::RequestProjectionRecord {
                trace_id: trace_id.to_string(),
                session_key: context.session_key.clone(),
                round: turns_used as usize + 1,
                ts: crate::replay::now_rfc3339(),
                messages_count: messages.len(),
                roles: messages.iter().map(|m| m.role.clone()).collect(),
                history_len_at_build: build_annotation.history_len,
                injections: replay_injections,
                voice_append: replay_voice,
                summary_as_of: build_annotation.summary_as_of.clone(),
                vision_projected: build_annotation.vision_projected,
                vision_source: build_annotation
                    .vision_source
                    .map(|s| s.as_str().to_string()),
                system_prompt_sha256,
                tools_sha256,
            });
        }

        // （多模态 D4 ③） provider 兜底提示的判定输入——最终请求里
        // 是否真的带了图片字节（vision=yes/默认放行时图才会进来；nudge/
        // hook 注入消息恒无图）。
        let request_had_images = messages.iter().any(|m| !m.images.is_empty());
        Ok((
            messages,
            tool_defs,
            active_model,
            request_had_images,
            round_start,
        ))
    }
    // -----------------------------------------------------------------------
    // Tool handling
    // -----------------------------------------------------------------------
}

// M4-B（A13）：空内容撞 max_tokens cap 提前停轮守卫测试。
#[cfg(test)]
#[path = "m4b_empty_cap_tests.rs"]
mod m4b_empty_cap_tests;

// （2026-10-18 B 级清零） 无 usage 时 finish_reason 截断回退测试。
#[cfg(test)]
#[path = "length_fallback_tests.rs"]
mod length_fallback_tests;

// （2026-12-24 续跑吞结论修复） 续跑搁置正文持有 + 终局合成测试。
#[cfg(test)]
#[path = "held_segments_tests.rs"]
mod held_segments_tests;
