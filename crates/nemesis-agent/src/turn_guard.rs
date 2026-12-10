//! Turn-scoped guards that detect a stuck / no-progress agent loop and nudge
//! the model toward recovery *before* the hard `max_turns` backstop fires.
//!
//! All state here is per-`process_message` (one user turn): construct a fresh
//! [`TurnGuard`] at the top of each request. Nothing carries across requests.
//!
//! Design principle: signatures key on `(tool, error)` — **not** on arguments.
//! A stuck model reworks the arguments cosmetically while failing identically,
//! so arg-based matching misses the loop. See the plan doc
//! `agent-loop-turn-management-and-stuck-detection`
//! (⑥) for the rationale.
//! Exception: ⑤′ (`record_read_success`, the read-repeat advisory) keys on
//! `(tool, canonical args)` on purpose — it detects *identical* re-queries of
//! read-like tools, where exact-args matching is precisely the signal.

use std::collections::{HashMap, HashSet};

use tracing::warn;

/// ⑥ Per-turn threshold for the alternating-loop guard. When the same
/// `(tool, error_signature)` fails this many times within one user turn —
/// counting **across intervening successes**, unlike a consecutive-only storm
/// counter — we nudge the model to change approach. This is what catches
/// `edit(ok) → build(fail) → edit(ok) → build(fail)` loops.
pub const ALTERNATING_LOOP_THRESHOLD: u32 = 3;

/// ⑥ Escalation: when the same `(tool, error_signature)` fails this many times
/// in a turn we stop hard — every level of the intervention ladder
/// （循环干预阶梯）has been ignored. Bounds the worst-case cost of
/// a stuck model that would otherwise run all the way to `max_turns`.
///
/// 计次分级阶梯：3–5 通用 nudge → 6–11 换方法 → 12–17 换路径/
/// 分解 → 18–23 绕过+记录缺口 → ≥24 终级（无超时严重卡问用户；asker
/// 缺席 = fail-closed 停轮）。旧值 6 是审批化时代的硬停点；阶梯化后
/// 终级前先走完四级 nudge 干预，24 给模型完整的四级自纠机会。
pub const ALTERNATING_LOOP_HARD_STOP: u32 = 24;

/// ⑥ 干预阶梯分级边界（与 [`ALTERNATING_LOOP_HARD_STOP`] 同一真相源）：
/// 起点 6、 起点 12、 起点 18；≥ [`ALTERNATING_LOOP_HARD_STOP`] 由
/// escalation 终级接手（不再发 nudge）。[`Self::alternating_nudge`] 消费。
pub const LADDER_LEVEL_BOUNDS: [u32; 3] = [6, 12, 18];

/// 升级硬停文案的稳定前缀（P2A）：[`TurnGuard::escalation_message`]
/// 与集群 worker 侧（`cluster_agent`）共用同一权威定义——worker 据此识别
/// 「升级停轮」形态的终结交付并按失败上报（fail_class=escalation），A 端
/// 验收决策不再把停止告知当工作交付评审后盲重派。改文案必须保留此前缀
/// （跨 crate 识别依赖）。
pub const ESCALATION_MARKER: &str = "检测到循环无法打破：";

/// （2026-12-10 doom 卡接入技术总监前置裁决计划 批1）：终级卡前置总监
/// 裁决的两轮预算上限——与 board_review/director.rs 的 `DIRECTOR_MAX_ROUNDS`
/// 同教义（两轮无法处理才升级人工，用户 2026-12-10 拍板方案1）。消费在
/// loop 侧 `check_escalation` 前置臂（`doom_director_hook`）。
pub const DOOM_DIRECTOR_MAX_ROUNDS: u32 = 2;

/// （2026-12-10 批1）：总监 Remedy 后签名重臂的目标值——L3 区起点
/// （[`LADDER_LEVEL_BOUNDS`][2]）。不清零：给模型 6 次尝试窗口到硬停 24，
/// 窗口烧完再次触发 escalation（第 2 轮 hook / 终级卡）。最坏总账
/// 24 + 6 + 6 = 36 次失败到人，有界。
pub const DOOM_REARM_TARGET: u32 = LADDER_LEVEL_BOUNDS[2];

/// （2026-12-10 批1）：总监指令注入的消息前缀——与 [`ESCALATION_MARKER`]
/// 同款稳定前缀纪律（测试/审计识别依赖）。bot 侧总监渲染的三要素指令
/// （evidence+directives+acceptance）以此前缀注入 system 消息。
pub const DOOM_DIRECTIVE_PREFIX: &str = "[director directive] ";

/// （2026-12-10 批1）：末次失败错误摘录上限（字符数）——error_tail 供
/// 总监读现场，够定位即可，防超长堆栈/二进制噪声灌入 LLM 档案。
pub const DOOM_ERROR_TAIL_CAP: usize = 480;

/// （2026-12-10 批1）doom 终级卡前置总监裁决的返回。
#[derive(Debug, Clone)]
pub enum DoomDirectorVerdict {
    /// 总监给出三要素指令——注入续跑 + 签名重臂 [`DOOM_REARM_TARGET`]。
    Remedy { directive: String },
    /// 总监穷尽（不可行 / 第 2 轮指纹与第 1 轮相同 / 解析烧完两轮预算）
    /// ——落终级卡。
    Exhausted,
    /// 总监不可用（caller 解析失败 / issue 锚解析失败 / 权威不在场）
    /// ——落终级卡（fail-closed，与「无锚直达卡」同形）。
    Unavailable,
}

/// （2026-12-10 批1）doom 终级卡前置 hook 契约：bot 侧（nemesisbot）在
/// A端主 gateway loop 装配闭包（session_key → board 任务锚 → 总监两轮
/// 裁决，进程内直调零新 RPC）；未装配 = `None` = 现状直达卡，零回归。
/// 闭包侧负责 director LLM 调用与记账（🎩 评论 / record_auto_decide
/// 审计行），agent 侧只消费 verdict——计数与记录分两层（计划 3.2）。
#[async_trait::async_trait]
pub trait DoomDirectorHook: Send + Sync {
    /// `sig` = `\x00` 分隔的 `(tool, 错误首行)` 签名（与 `fail_freq` 键
    /// 同源）；`count` = 硬停时累计次数（恒 ≥ [`ALTERNATING_LOOP_HARD_STOP`]）；
    /// `error_tail` = 末次失败错误摘录（≤ [`DOOM_ERROR_TAIL_CAP`] 字符）；
    /// `round` = 本 turn 内已派发指令的轮数（0-based——桥接侧指纹去重的
    /// 依据：round 0 记指纹、round 1 比对，同指纹 = [`DoomDirectorVerdict::Exhausted`]）；
    /// `context` = 请求上下文（session_key 是 board 任务锚解析入口）。
    async fn adjudicate(
        &self,
        sig: &str,
        count: u32,
        error_tail: Option<&str>,
        round: u32,
        context: &crate::context::RequestContext,
    ) -> DoomDirectorVerdict;
}

/// （2026-12-10 批1）doom 终级卡的 loop 侧 per-turn 状态：两轮总监预算、
/// 回合闸、待注入指令槽。每 turn 随 `TurnState` 新建（turn 完即重置，
/// 下个 turn 预算自然刷新）。计数与记录分两层：这里只计数；board 侧
/// `doom:` 前缀键只落记录（评论/审计，clear_issue_ledgers 覆盖），见
/// 计划 3.2。
#[derive(Default)]
pub struct DoomEscalationState {
    /// 总监已派发指令的轮数（只计 Remedy 臂；上限 [`DOOM_DIRECTOR_MAX_ROUNDS`]，
    /// Exhausted/Unavailable 不消耗预算——它们直接落卡）。
    pub rounds: u32,
    /// 回合闸：终级卡已亮过（含无人应答的 fail-closed 尝试与批准续跑）
    /// ——后续 doom 直达卡不再问总监，防「总监→卡→人批→总监」乒乓。
    pub card_shown: bool,
    /// 待注入总监指令（一次性：下一轮消息构建注入，模型产生工具调用
    /// 的有进展点清除；与 ⑦ 退化 nudge 同款瞬时模式）。
    pub directive_pending: Option<String>,
}

/// ④ Per-turn threshold for the storm guard: the same `(tool, error)` failing
/// this many times **consecutively** (no intervening success or different
/// error) is a death-spiral — nudge. Lower priority than ⑥ (consecutive is a
/// subset of cumulative), but the nudge is more specific ("no progress at all"
/// vs "root cause elsewhere"), so both run.
pub const STORM_THRESHOLD: u32 = 3;

/// ⑤ Per-turn threshold for the repeat-success guard: a write-like tool
/// succeeding this many times with identical args within one turn is a no-op /
/// write loop — nudge. (Post-execution nudge, not pre-execution block: the
/// write is idempotent, the point is to break the loop.)
pub const REPEAT_SUCCESS_THRESHOLD: u32 = 2;

/// ⑤′ Per-turn threshold for the READ-side repeat nudge: a read-like tool
/// (grep/read_file/exec…) succeeding this many times with identical args
/// within one turn is a re-query loop — the model is not consuming the result.
/// Higher than the write threshold (read retries are harmless, so we tolerate
/// more before nudging) and the nudge text differs: the point for reads is
/// "change approach or conclude", not "verify the write".
pub const READ_REPEAT_NUDGE_THRESHOLD: u32 = 3;

/// ⑧ Similarity (4-gram Jaccard) at which two consecutive response contents
/// count as a repeat.
pub const TEXT_REPETITION_SIM_THRESHOLD: f64 = 0.8;

/// ⑦ Max degenerate (empty / whitespace-only / reasoning-only) final answers
/// before giving up. Below this, retry with a nudge.
pub const MAX_EMPTY_FINAL_RETRIES: u32 = 3;

/// （扩展计划）：收据环容量——本轮最多保留 32 张执行收据（FIFO
/// 驱逐最旧）。环只服务本轮防谎报核对与诊断，容量上限防长轮无界增长。
pub const RECEIPT_RING_CAP: usize = 32;

/// 无执行收据的"成功"合成失败签名用的错误标记（进 `(tool, error)`
/// 签名，与真实错误文本不可能撞车）。
pub const RECEIPT_MISSING_MARKER: &str =
    "\x00receipt-missing: success claimed without execution proof";

/// ⑤ Tools whose success is "write-like" — repeating an identical successful
/// call is almost always a no-op loop. Conservative list; extend as needed.
/// the long-reserved "multi_edit" placeholder is now live as
/// the actual `multiedit` tool name.
const WRITE_LIKE_TOOLS: &[&str] = &[
    "edit_file",
    "write_file",
    "create_file",
    "save_file",
    "patch_file",
    "multiedit",
];

/// ⑦ Verdict from checking a candidate final answer.
#[derive(Debug)]
pub enum FinalAnswerVerdict {
    /// Answer has visible content — accept as the final response.
    Accept,
    /// Degenerate answer — inject this nudge and let the model retry.
    RetryWithNudge(String),
    /// Degenerate-answer retry budget exhausted — finalize with this notice.
    GiveUp(String),
}

/// Per-turn guard state. Construct fresh per request; no cross-request state.
#[derive(Default)]
pub struct TurnGuard {
    /// ⑥ `(tool, error_signature) → cumulative failure count this turn`.
    /// Deliberately NOT reset on intervening successes — that is the whole
    /// point: it catches alternating success/fail loops that a consecutive-only
    /// counter misses.
    fail_freq: HashMap<String, u32>,
    /// ④ Storm: the last consecutive `(tool, error)` signature and its run
    /// length. Reset on any success or a different error signature.
    storm_sig: Option<String>,
    storm_count: u32,
    /// ⑤ `(write tool, canonical args) → success count this turn`.
    success_counts: HashMap<String, u32>,
    /// ⑤′ `(read tool, canonical args) → success count this turn`. Separate
    /// map so the read threshold (3) cannot interact with the write threshold
    /// (2): a mixed read/write tool name is keyed once per side and each side
    /// counts independently.
    read_success_counts: HashMap<String, u32>,
    /// ⑦ Consecutive degenerate final answers this turn.
    empty_final_count: u32,
    /// ⑧ Last non-empty response content, for cross-round prose repetition.
    last_content: Option<String>,
    /// （扩展计划）：本轮真实执行收据环（cap 32，FIFO 驱逐）——
    /// `(receipt, ts_ms)`。由 [`Self::record_tool_outcome_verified`] 对每个
    /// 真实执行的 registry 结果入账；结果文本自称成功但无收据 → 合成
    /// 失败签名喂 escalation。防幻觉执行证明，不进 LLM 上下文不落盘。
    receipts: std::collections::VecDeque<(String, u64)>,
    /// 本轮是否发生过写类工具成功——预算暂停
    /// 前编译探针的触发闸（见 `loop/pre_pause_probe`）。只在
    /// [`Self::record_write_success`] 的写类门内置位（失败不算：edit 原子、
    /// 失败即未落；exec 类副作用刻意不在触发集合——exec 同时承载只读
    /// 命令，纳入会退化成逢 exec 必探针）。
    had_writes: bool,
    /// （引入）：本轮守卫事件计数——④/⑥ 失败
    /// nudge、⑤/⑤′ 重复成功 nudge、⑦ 退化重试/放弃、⑧ 行文重复 nudge、
    /// 无收据合成失败，每次实际发出即 +1（判定未触发不计）。turn 收尾
    /// 经 `finalize_turn` 落 usage 账本 `guard_event_stats` 表，
    /// `models.health` 按「原地打转」口径消费（tier 校准建议）。
    guard_events: u32,
    /// （2026-12-10 doom 卡接入技术总监前置裁决计划 批1）：末次失败的
    /// 错误**尾部**摘录（供 doom 总监前置 hook 读现场，[`Self::last_error_tail`]）。
    /// 只在 `record_tool_outcome` 失败臂更新，cap [`DOOM_ERROR_TAIL_CAP`]
    /// 字符；成功不清——escalation 触发点必然紧跟一次失败。
    last_error_tail: Option<String>,
}

impl TurnGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// ④/⑥ Record a tool outcome. On failure, increment BOTH:
    /// - ⑥ alternating: per-turn cumulative count (never reset by success);
    /// - ④ storm: consecutive-run count (reset on any success or different
    ///   error signature).
    ///   When either reaches its threshold, return a nudge to append to the tool
    ///   result fed back to the model. The ④ storm nudge (more specific: "no
    ///   progress at all") is preferred when both fire. Returns `None` for
    ///   successes and below-threshold failures.
    ///
    /// `error` should be `None` on success, or the error text on failure
    /// (typically the tool result string starting with `Error:` / `Tool error:`).
    pub fn record_tool_outcome(&mut self, tool: &str, error: Option<&str>) -> Option<String> {
        let error = match error {
            None => {
                // Success: ④ storm run is broken. ⑥ fail_freq is intentionally
                // NOT reset (that is what catches alternating loops).
                self.storm_sig = None;
                self.storm_count = 0;
                return None;
            }
            Some(e) => e,
        };
        let sig = error_signature(tool, error);

        // （2026-12-10 批1，同日复审修正）：记录末次失败**尾部**摘录——
        // doom 总监前置 hook 的现场输入。诊断负载在错误文本尾部（exec 失败
        // 形态 `{stdout}\nSTDERR:\n{stderr}\nExit code: N`，stderr 在后段；
        // cargo 构建连败时头 480 字符只会截到 Compiling/Downloaded 进度
        // 噪声）——截尾保诊断，截头喂给总监的只有噪声。
        let total = error.chars().count();
        let skip = total.saturating_sub(DOOM_ERROR_TAIL_CAP);
        self.last_error_tail = Some(error.chars().skip(skip).collect());

        // ⑥ Alternating — cumulative across the whole turn. Nudge text is
        // level-keyed (循环干预阶梯)：count is the ladder, no separate
        // intervention map.
        let alt_count = self.fail_freq.entry(sig.clone()).or_insert(0);
        *alt_count += 1;
        let alt_nudge =
            (*alt_count >= ALTERNATING_LOOP_THRESHOLD).then(|| alternating_nudge(tool, *alt_count));

        // ④ Storm — consecutive identical failure only.
        let storm_nudge = if Some(&sig) == self.storm_sig.as_ref() {
            self.storm_count += 1;
            if self.storm_count >= STORM_THRESHOLD {
                Some(format!(
                    "\n[loop guard] {} 已连续 {} 次以完全相同的方式失败，且中间没有任何其他有效操作。换个说法重发同样没用。请换工具、换思路，或在最终答复里说明阻塞点。",
                    tool, self.storm_count
                ))
            } else {
                None
            }
        } else {
            self.storm_sig = Some(sig);
            self.storm_count = 1;
            None
        };

        let nudge = storm_nudge.or(alt_nudge);
        if nudge.is_some() {
            self.guard_events += 1;
        }
        nudge
    }

    /// （扩展计划）：带执行收据核对的结果入账——生产 dispatch 路径
    /// （`apply_tool_guards`）唯一入口。收据先入环（cap 32 FIFO）；随后
    /// 一致性核对：
    /// - `error=None`（结果文本自称成功）但 `receipt=None`（无执行证明）
    ///   → 谎报/注入路径：合成失败签名（[`RECEIPT_MISSING_MARKER`]）按
    ///   失败语义入 ⑥/④ 计数，喂 escalation 判定，并返回合成 nudge；
    /// - 其余组合（有收据的成功 / 任意失败）→ 原样走
    ///   [`Self::record_tool_outcome`]。
    pub fn record_tool_outcome_verified(
        &mut self,
        tool: &str,
        error: Option<&str>,
        receipt: Option<(&str, u64)>,
    ) -> Option<String> {
        if let Some((r, ts)) = receipt {
            self.record_receipt(r, ts);
        }
        if error.is_none() && receipt.is_none() {
            // 无执行证明的"成功"——合成失败签名喂 escalation（fail_freq
            // 累计到硬停阈值会停轮）。本身也返回 nudge 提示模型。
            let sig = error_signature(tool, RECEIPT_MISSING_MARKER);
            let count = self.fail_freq.entry(sig.clone()).or_insert(0);
            *count += 1;
            warn!(
                "[loop guard] '{}' claimed success without an execution receipt (x{}) — synthetic failure recorded",
                tool, *count
            );
            self.guard_events += 1;
            return Some(format!(
                "\n[loop guard] 工具 '{}' 的结果声称成功，但本回合没有对应的执行收据（可能未真实执行）。请确认操作确实已执行（重新调用工具核实），不要在未执行的情况下宣称完成。",
                tool
            ));
        }
        self.record_tool_outcome(tool, error)
    }

    /// 收据入环（cap [`RECEIPT_RING_CAP`]，FIFO 驱逐最旧）。
    fn record_receipt(&mut self, receipt: &str, ts_ms: u64) {
        self.receipts.push_back((receipt.to_string(), ts_ms));
        while self.receipts.len() > RECEIPT_RING_CAP {
            self.receipts.pop_front();
        }
    }

    /// 当前环内收据数（诊断/测试用）。
    pub fn receipt_count(&self) -> usize {
        self.receipts.len()
    }

    /// ⑥ Escalation: returns a hard-stop message if any single `(tool, error)`
    /// has failed at least [`ALTERNATING_LOOP_HARD_STOP`] times this turn — the
    /// model is ignoring the nudges, so stop the turn to avoid burning the whole
    /// `max_turns` budget. The caller breaks the loop and surfaces the message.
    /// 派生自 [`Self::escalating_signature`]。
    pub fn escalation_check(&self) -> Option<String> {
        self.escalating_signature()
            .map(|(sig, count)| Self::escalation_message(&sig, count))
    }

    /// (devtool-upgrade)：当前已到硬停阈值的第一个 `(tool, error)`
    /// 签名 `(sig, count)`（无则 `None`）。escalation 审批化（loop 侧）据此
    /// 发提问卡，批准后用 [`Self::clear_signature`] 清计数；
    /// [`Self::escalation_check`] 亦由此派生。
    pub fn escalating_signature(&self) -> Option<(String, u32)> {
        self.fail_freq
            .iter()
            .find(|(_, count)| **count >= ALTERNATING_LOOP_HARD_STOP)
            .map(|(sig, count)| (sig.clone(), *count))
    }

    /// #41 通用授权决策器（W5 2026-12-05）：turn 内最坏 `(tool, error)`
    /// 签名的连击数（无失败 = 0）。agent loop 每批次喂进 SecurityPlugin
    /// 漂移信号表（`set_session_drift`），policy_engine 按安全档位阈值
    /// 判定是否把高危操作升格人工审批——只读不写，失败循环治理
    /// （阶梯/硬停）语义零变化。
    pub fn max_failure_streak(&self) -> u32 {
        self.fail_freq.values().max().copied().unwrap_or(0)
    }

    /// escalation 停轮文案（签名 + 次数 → 用户可见消息）。审批被拒 /
    /// 超时 / 通路缺失时 loop 侧用同一文案停轮，与 [`Self::escalation_check`]
    /// 的输出一字不差。
    pub fn escalation_message(sig: &str, count: u32) -> String {
        let tool = sig.split('\x00').next().unwrap_or("tool");
        format!(
            "{ESCALATION_MARKER}{} 在本任务中已 {} 次报相同错误，多次提示后仍未改变方向。已停止本轮以避免空耗，已完成的工作已保存。请人工介入，或换一种思路后重试。",
            tool, count
        )
    }

    /// 审批通过后清签名计数——用户确认可继续后，同一 `(tool, error)`
    /// 从零重新计数；再次撞到硬停阈值会**再次发卡**（一次批准不等于永久
    /// 豁免该循环）。故意不清其它签名：其它循环的累计证据仍然有效。
    pub fn clear_signature(&mut self, sig: &str) {
        self.fail_freq.remove(sig);
    }

    /// （2026-12-10 批1）：总监 Remedy 后把签名计数**重臂**到指定值——
    /// 与 [`Self::clear_signature`] 的全部区别就在不清零：生产消费恒用
    /// [`DOOM_REARM_TARGET`]（L3 区起点 18），给模型 6 次尝试窗口到硬停
    /// 24；窗口内烧完再次触发 escalation（第 2 轮 hook / 终级卡）。
    /// 只动目标签名，其它签名的累计证据原样保留（与 clear 对称）。
    pub fn rearm_signature(&mut self, sig: &str, count: u32) {
        self.fail_freq.insert(sig.to_string(), count);
    }

    /// （2026-12-10 批1）：末次失败错误摘录（`record_tool_outcome` 失败
    /// 臂更新，cap [`DOOM_ERROR_TAIL_CAP`] 字符；成功不清——escalation
    /// 触发点必然紧跟一次失败）。
    pub fn last_error_tail(&self) -> Option<&str> {
        self.last_error_tail.as_deref()
    }

    /// ⑤ Record a successful write-like tool call; returns a nudge if this
    /// exact `(tool, args)` has now succeeded more than `REPEAT_SUCCESS_THRESHOLD`
    /// times this turn (a no-op / write loop). Call AFTER the tool succeeds;
    /// the caller appends the nudge to the tool result. Non-write tools are
    /// ignored.
    pub fn record_write_success(&mut self, tool: &str, args: &str) -> Option<String> {
        if !is_write_like_tool(tool) {
            return None;
        }
        // 写类成功即置位（预算暂停探针触发闸；详情见字段注记）。
        self.had_writes = true;
        let sig = format!("{}\x00{}", tool, canonical_args(args));
        let count = self.success_counts.entry(sig).or_insert(0);
        *count += 1;
        if *count > REPEAT_SUCCESS_THRESHOLD {
            self.guard_events += 1;
            Some(format!(
                "\n[loop guard] {} 已在本任务中以相同参数成功 {} 次。重复同样的写操作没有意义。请确认结果（读回 / 测试），或换下一步操作，或在最终答复里收尾。",
                tool, *count
            ))
        } else {
            None
        }
    }

    /// 本轮是否发生过写类工具成功——预算暂停
    /// 前编译探针的触发闸（消费方 `loop/pre_pause_probe`）。
    pub(crate) fn had_writes(&self) -> bool {
        self.had_writes
    }

    /// 本轮守卫事件总数（`finalize_turn` 落账用；判定未触发不计）。
    pub fn guard_event_count(&self) -> u32 {
        self.guard_events
    }

    /// ⑤′ Record a successful READ-like tool call; returns a nudge when this
    /// exact `(tool, args)` has succeeded at least [`READ_REPEAT_NUDGE_THRESHOLD`]
    /// times this turn — the model is re-querying instead of consuming the
    /// result it already has. Advisory only (never blocks): legitimate repeats
    /// (e.g. re-reading a file the model itself just edited) merely get one
    /// extra line appended. Write-like tools are ignored here — ⑤ owns them.
    /// The nudge text is deliberately softer than ⑤'s: a read retry has no
    /// side effects, so the ask is "change approach or conclude", not "verify
    /// the write".
    pub fn record_read_success(&mut self, tool: &str, args: &str) -> Option<String> {
        if is_write_like_tool(tool) {
            return None;
        }
        let sig = format!("{}\x00{}", tool, canonical_args(args));
        let count = self.read_success_counts.entry(sig).or_insert(0);
        *count += 1;
        if *count >= READ_REPEAT_NUDGE_THRESHOLD {
            self.guard_events += 1;
            Some(format!(
                "\n[loop guard] {} 已在本任务中以相同参数查询 {} 次，每次结果都一样。重复查询不会带来新信息。请重读上一次的结果并基于它行动、调整查询参数或搜索范围，或在最终答复里收尾。",
                tool, *count
            ))
        } else {
            None
        }
    }

    /// ⑧ Cross-round prose repetition. Returns a nudge when the model's
    /// response content is near-identical (≥ [`TEXT_REPETITION_SIM_THRESHOLD`])
    /// to the previous round's content — a "saying the same thing while
    /// churning tools" loop. Empty content is ignored ([check_final_answer]
    /// owns that) and does not update the baseline.
    pub fn check_text_repetition(&mut self, content: &str) -> Option<String> {
        if content.trim().is_empty() {
            return None;
        }
        let similar = self
            .last_content
            .as_ref()
            .map(|prev| similarity(prev, content) >= TEXT_REPETITION_SIM_THRESHOLD)
            .unwrap_or(false);
        if similar {
            // 第一对相似即 nudge——不是「第二次连续相似才提示」：历史计数
            // 阶梯从未接线，`>= 1` 恒真死条件与计数字段已除（行为与清理前
            // 逐字节一致，tests::text_repetition_third_consecutive_still_nudges
            // 钉死）。
            self.last_content = Some(content.to_string());
            self.guard_events += 1;
            return Some(format!(
                "\n[loop guard] 你连续两轮给出了几乎相同的内容（相似度 ≥{:.0}%）。请给出新信息、新角度，或直接收尾。",
                TEXT_REPETITION_SIM_THRESHOLD * 100.0
            ));
        } else {
            self.last_content = Some(content.to_string());
        }
        None
    }

    /// ⑦ Check a candidate final answer. Empty / whitespace-only `content` is
    /// degenerate (this also covers reasoning-only answers, since reasoning
    /// lives in a separate field from `content`).
    pub fn check_final_answer(&mut self, text: &str) -> FinalAnswerVerdict {
        if !text.trim().is_empty() {
            return FinalAnswerVerdict::Accept;
        }
        self.empty_final_count += 1;
        self.guard_events += 1;
        if self.empty_final_count >= MAX_EMPTY_FINAL_RETRIES {
            FinalAnswerVerdict::GiveUp(
                "（模型多次未给出有效答复，已停止重试。请重试或换一种问法。）".to_string(),
            )
        } else {
            FinalAnswerVerdict::RetryWithNudge(
                "你的上一条回复没有可见正文。请直接给出实际答复。".to_string(),
            )
        }
    }
}

/// ⑥ 循环干预阶梯：`alt_count` 计次分级 nudge 文案——级别是
/// 计数的纯函数（无独立干预计数、无清零窗口）。每次失败都返回当级文案
/// （nudge 通道逐次重现，模型不会「忘」上一轮的指导）；计数到
/// [`ALTERNATING_LOOP_HARD_STOP`] 后 escalation 终级接手——并行批窗口
/// 期内 escalation 在批收口才判定，短暂越线的调用仍进本函数落最高级
/// 文案（行为无碍）。文案与阶梯化前逐字节一致（既有测试/账本兼容）。
fn alternating_nudge(tool: &str, count: u32) -> String {
    let level = if count < LADDER_LEVEL_BOUNDS[0] {
        0
    } else if count < LADDER_LEVEL_BOUNDS[1] {
        1
    } else if count < LADDER_LEVEL_BOUNDS[2] {
        2
    } else {
        3
    };
    match level {
        // （3–5）：通用纠偏（原文案）。
        0 => format!(
            "\n[loop guard] {} 在本任务中已 {} 次报相同错误。中间的修改并没有消除这个错误——根因可能在别处。请换方向：检查依赖配置 / 构建配置 / 环境依赖是否正确安装，或换一条完全不同的实现路径；若实在无法解决，请在最终答复里说明阻塞点。",
            tool, count
        ),
        // （6–11）：换方法——此前几轮的微调已被证伪，停止在同一方法上打磨。
        1 => format!(
            "\n[loop guard] {} 已 {} 次报相同错误——前几轮的修改没有解决问题，继续微调当前方法没有意义。请彻底放弃这一步的当前做法：换一个工具、换一条命令或换一种完全不同的实现方式来完成同样的目标。",
            tool, count
        ),
        // （12–17）：换路径/分解——方法级换血仍无进展，质疑任务拆法与前提。
        2 => format!(
            "\n[loop guard] {} 已 {} 次报相同错误——多轮换方法仍无进展，说明前提假设可能有问题。请重新审视目标本身：换一条根本不同的实现路径，或把任务分解成更小的子步骤逐个击破，必要时先解决前置依赖，或明确放弃不可行的子目标。",
            tool, count
        ),
        // （18–23）：绕过+记录缺口——停止尝试修复，转向有界交付。
        _ => format!(
            "\n[loop guard] {} 已 {} 次报相同错误——干预阶梯最后一级。停止继续尝试：绕过该阻塞点完成其余能完成的工作，在最终答复里明确记录缺口（失败原因、已尝试过的方法、建议的人工处理方式），交付已完成的部分。不要再次重试同一调用。",
            tool, count
        ),
    }
}

/// Build a stable signature for a tool failure. Keys on `(tool, first error
/// line)` — NOT on arguments. The first line is usually the discriminator
/// (e.g. `error[]: unresolved import...`); taking the first line and
/// truncating ignores volatile line numbers / surrounding output while still
/// distinguishing genuinely-different errors. Char-bounded truncation so it is
/// safe on multi-byte (e.g. Chinese) text.
/// Whether a tool's result string indicates failure. Tools in this codebase
/// signal errors three ways, and the guards must recognize all of them:
/// - `Error:...` — framework-wrapped (e.g. unknown tool).
/// - `Tool error:...` — `handle_tool_call` wrapping a tool's `Err(_)` return.
/// - `Exit code: <N>\n...` — `ExecTool` returns this as `Ok(_)` for non-zero
///   exits. A non-zero exit IS a failure even though it's `Ok`, so without this
///   case the most common loop shape — repeated failing builds — would look like
///   a stream of successes and the guards would never fire.
/// - `Command timed out...` — `ExecTool` timeout-kill, also `Ok(_)`. Same
///   logic as the non-zero-exit case: a hung-command loop (interactive prompt
///   wait, long test suite) must count as repeated failures. This matches
///   [`crate::loop_tools::exec_output_passed`] (the exec-shape truth source):
///   all three exec failure forms (`Exit code:` / `Command timed out` / `Err`)
///   are recognized, keeping the guard / WAL / observer / Forge classifications
///   on the same scale.
pub fn tool_result_indicates_error(result: &str) -> bool {
    result.starts_with("Error:")
        || result.starts_with("Tool error:")
        || result.starts_with("Exit code:")
        || result.starts_with("Command timed out")
}

/// Build a stable signature for a tool failure. Keys on `(tool, first
/// meaningful error line)` — NOT on arguments. Skips `ExecTool` boilerplate
/// lines (`Exit code:` / `stdout:` / `stderr:` headers) so the signature
/// reflects the actual error — otherwise every build failure keys to
/// "Exit code: 101" and distinct errors (fix-one-expose-next progress) would
/// collide into a false-positive loop signal. Char-bounded truncation so it is
/// safe on multi-byte (e.g. Chinese) text.
fn error_signature(tool: &str, error: &str) -> String {
    let stripped = error
        .trim_start_matches("Error:")
        .trim_start_matches("Tool error:")
        .trim();
    // Skip ExecTool's `Exit code:` / `stdout:` / `stderr:` headers. The latter
    // two are INLINE prefixes on the same line as the content (e.g.
    // "stderr: error[]:..."), so we strip the prefix and look at the
    // remainder — otherwise every build failure keys to "Exit code: N" and
    // distinct errors collide into a false-positive loop signal.
    let meaningful = stripped
        .lines()
        .filter_map(|l| {
            let s = l
                .trim_start_matches("stdout:")
                .trim_start_matches("stderr:")
                .trim();
            if s.is_empty() || s.starts_with("Exit code:") {
                None
            } else {
                Some(s)
            }
        })
        .next()
        .unwrap_or_else(|| stripped.lines().next().unwrap_or(stripped).trim());
    let normalized: String = meaningful.chars().take(120).collect();
    format!("{}\x00{}", tool, normalized)
}

/// ⑤ Whether a tool's success is "write-like" (repeating an identical
/// successful call is a no-op loop). Conservative allow-list.
fn is_write_like_tool(name: &str) -> bool {
    WRITE_LIKE_TOOLS.contains(&name)
}

/// ⑤ Canonicalize raw tool args for the repeat-success signature. Parses JSON
/// and re-serializes compactly (serde_json sorts object keys by default), so
/// cosmetically-reformatted but semantically-identical args compare equal.
/// Falls back to whitespace-collapsing for non-JSON args.
fn canonical_args(args: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(args) {
        Ok(v) => v.to_string(),
        Err(_) => args.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

/// ⑧ Jaccard similarity over char-level `n`-grams. Char-level so it is safe on
/// multi-byte (Chinese) text. Returns 1.0 for two empty inputs.
fn similarity(a: &str, b: &str) -> f64 {
    let sa: HashSet<String> = shingles(a, 4).into_iter().collect();
    let sb: HashSet<String> = shingles(b, 4).into_iter().collect();
    if sa.is_empty() && sb.is_empty() {
        return 1.0;
    }
    let union = sa.union(&sb).count();
    if union == 0 {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count();
    inter as f64 / union as f64
}

/// Char-level n-grams (shingles). Strings shorter than `n` produce a single
/// shingle equal to the whole string, so two identical short strings stay
/// similar (1.0) and two different short strings stay dissimilar (0.0).
fn shingles(s: &str, n: usize) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() < n {
        return vec![s.to_string()];
    }
    chars.windows(n).map(|w| w.iter().collect()).collect()
}

#[cfg(test)]
mod tests;

// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;
