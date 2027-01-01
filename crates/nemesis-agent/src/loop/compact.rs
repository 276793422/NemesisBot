//! 上下文压缩：CompactState、三级 context_window 解析链、maybe_update_summary、force_compression(_opts)、compact_session、session_context_status、请求历史投影。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// ⑩ Per-session compaction tracking for graded tiers + failure backoff.
/// Keyed by session; lives on `AgentLoop`.
#[derive(Default)]
pub(crate) struct CompactState {
    /// Whether the soft-tier (50%) notice has already been emitted this session
    /// (one-shot; do not nag).
    soft_noticed: bool,
    /// （口径补全）：最近一次
    /// provider 实报的整请求完整输入 token（prompt + cache_creation +
    /// cache_read，与会话预算记账同口径）。压缩触发
    /// 比较的混合信号锚点——锚点在时判定/观测信号 = 实报 + 锚后增量估算
    /// （见 [`compact_signal_components`]）；无 usage 的 lane（claude-cli/
    /// codex-cli）保持 None = 纯估算诚实回落。
    pub(crate) last_provider_prompt_tokens: Option<u64>,
    /// （实报锚定）：锚点时刻的会话历史长度。note 点在轮次 assistant
    /// turn 追加**之前**（run_loop 器官 5 之后、handle_length_continuation /
    /// judge_final_answer 之前），此刻 `history.len()` 恰为刚完成请求的
    /// 构建时长度。与 [`Self::last_provider_prompt_tokens`] 同点写入、同点
    /// 作废（[`Self::invalidate_provider_anchor`]）：信号 = 实报 +
    /// est(history[at_len..])——旧尾部已被实报按 provider 真值包含，切片
    /// 恰好只含锚后新增轮次，误差每轮被新实报清零（双向收敛，max 单向
    /// 偏早口径废除）。None = legacy 混合态（热升级在途/老测试直写字段）
    /// → 保守 max(tail, tokens) 不倒退。
    pub(crate) last_provider_prompt_at_len: Option<usize>,
    /// 压缩点钳制一次性告知：用户 `compact_context_tokens`
    /// 超过真实窗口被钳时 warn 一次（per-session one-shot，防每轮刷屏）。
    clamped_noticed: bool,
    /// （加固）：最近一次自动压缩注记的限频记账
    /// `(档位 tag, 墙钟 ms)`。同会话同档位 [`COMPACT_NOTE_RATELIMIT_MS`]
    /// 内不重复注记；不同档位互不挤占（soft 预警与 summarize 触发是两个
    /// 事实）。
    last_auto_note: Option<(&'static str, i64)>,
    /// 空转前缀一次性注记闸（小窗口实测根修）：边界只覆盖
    /// system/超限轮（无可摘要内容）时跳过摘要并发一次性注记——不发注记
    /// 用户就面对「pct 长期 100% 却零解释」的无声态（本次事故的起点）。
    noop_noticed: bool,
    /// 摘要 LLM 失败退避截止时刻（2026-12-23 减法手术）：一次摘要尝试内层
    /// 重试/升档/降级全部尽力后仍 Err → 置 `now + [`COMPACT_FAILURE_BACKOFF_SECS`]`，
    /// 期间自动压缩静默跳过（不再空烧 LLM）。**有界自释放**（到期自动恢复
    /// 尝试），替代旧 stuck 永闩 + 救援 + 熔断三件套——退避只表达「上游
    /// 此刻不可用」，不表达「会话被判死刑」；「信号永不回落 + 闩永在」的
    /// 永久死锁形态不可能再发生。成功采用 / 信号回落呼吸臂 / force 成功
    /// 均清退避。None = 不在退避。
    backoff_until: Option<std::time::Instant>,
    /// 增量摘要链自上次全前缀 grounding（校准）成功以来的采纳计数（纯内存，
    /// 重启归零）。增量采纳 +1；达 [`COMPACT_GROUNDING_EVERY_ADOPTIONS`]
    /// 时下一次摘要先走全前缀 grounding 路径——**全前缀重摘成功**采纳后
    /// 归零（产物自报 `grounded`，见 [`SummarizeOutcome`]），校准轮降级成
    /// 增量折叠时照常 +1（诚实表达「距上次成功校准的采纳数」）。
    pub(crate) since_grounding: u32,
}

/// 压缩进行中登记条目（2026-11-09 刷新恢复方案 A）：compaction_start
/// 徽标帧是瞬态实时帧（刻意不落盘——历史只持久化完成结果），刷新/断连
/// 后前端无从恢复。本表是「压缩是否正在跑」的**后端真相源**：前端经
/// chat.context_status 查询投影，running 且本地无徽标 → 按服务端原钟
/// 物化徽标（计时跨刷新连续，不归零）；not running 且本地有 → 摘除。
/// 网关重启 = 表空 = 诚实（压缩进程确实没了，与 summarizing 槽同寿命）。
#[derive(Clone)]
pub(crate) struct CompactionInFlight {
    /// 徽标文案（手动/自动两档标签原样——前端渲染同款剥前缀逻辑）。
    pub label: String,
    /// 开始时刻墙钟（本地时区 RFC3339，与 web 协议帧时间戳同形，
    /// `Date.parse` 安全）——计时起点，跨刷新连续。
    pub started_at: String,
}

/// [`CompactionInFlight`] 的 RAII guard：Drop 摘除登记——成功/失败/弃用/
/// panic 各出口一致，无僵尸态。
struct CompactionInFlightGuard {
    registry: Arc<parking_lot::Mutex<HashMap<String, CompactionInFlight>>>,
    session_key: String,
}

impl Drop for CompactionInFlightGuard {
    fn drop(&mut self) {
        self.registry.lock().remove(&self.session_key);
    }
}

/// [`AgentLoop.summarizing`] 槽位的 RAII guard（BUG-20261113-170）：
/// Drop 摘除旗标——成功/失败/早退/panic 各出口一致。此前是函数尾显式
/// remove，panic/任务取消路径跳过 → 旗标永久滞留，该会话自动压缩从此
/// 静默失效直到重启（`contains_key` 早退）——与 `SessionBusyGuard`
/// 根治过的「永久 busy 死会话」同事故形态。函数体无 spawn（全 inline
/// await），guard 活到函数作用域结束即等价于原尾部 remove，panic 面
/// 额外兜住。
struct SummarizingSlotGuard {
    registry: Arc<parking_lot::Mutex<HashMap<String, bool>>>,
    session_key: String,
}

impl Drop for SummarizingSlotGuard {
    fn drop(&mut self) {
        self.registry.lock().remove(&self.session_key);
    }
}

/// （实报锚定）压缩混合信号单一真相源：判定面
/// [`AgentLoop::maybe_update_summary`] 与观测面
/// [`AgentLoop::session_context_status`] 同源消费，防轴间口径漂移。
///
/// - 锚点全在 `(tokens, at_len)`：signal = tokens +
///   est(history[at_len..])（切片钳位 `at_len.min(len)` 防缩短形态）。
///   旧尾部已被实报按 provider 真值包含，切片恰好只含锚后新增轮次——
///   不重复计数；新增轮的估算误差在下一轮实报 note 时整体清零（双向
///   收敛：高估低估都不累积）。
/// - legacy 混合态 `(Some(tokens), None)`（热升级在途/老测试直写）：
///   保守 `max(tail, tokens)` 不倒退。
/// - 无实报（无 usage lane / 新会话 / fork 出的新键）：纯 tail 估算。
///
/// 返回 `(signal, anchor_tokens, delta_tokens)`；`anchor_tokens = None`
/// 即无锚点（delta 恒 0）。
pub(crate) fn compact_signal_components(
    st: Option<&CompactState>,
    history: &[crate::types::ConversationTurn],
    tail_tokens: usize,
) -> (usize, Option<usize>, usize) {
    let Some(st) = st else {
        return (tail_tokens, None, 0);
    };
    let Some(tokens) = st.last_provider_prompt_tokens else {
        return (tail_tokens, None, 0);
    };
    let anchor = tokens as usize;
    let Some(at_len) = st.last_provider_prompt_at_len else {
        return (tail_tokens.max(anchor), Some(anchor), 0);
    };
    let delta = estimate_tokens_for_turns_projected(&history[at_len.min(history.len())..]);
    (anchor.saturating_add(delta), Some(anchor), delta)
}

/// ⑩ Summarize tier: at this fraction, trigger summarization.
/// 压缩点一等公民化后此比例只作用于「无用户压缩点」的窗口派生臂（比例
/// 一律不动）；用户 `compact_context_tokens` 到点即压不乘此值。
/// soft 档从触发点推导（`trigger * 2 / 3`）——默认路径数学恒等旧形态
/// `window * 50%`（0.75w × 2/3 = 0.5w）；用户压缩点下 soft 随点走（旧公式
/// 会在「1M 模型设 200K 压缩点」场景于 500K 才响）。
const COMPACT_SUMMARIZE_RATIO: usize = 75; // % (unchanged from legacy behavior)

/// 压缩无进展守卫阈值——摘要采用前用同一信号源
/// 比较压缩前后，省幅不足信号的 5% 视为无进展 → 弃用（用有损摘要换零空间
/// 是纯亏损）。纯相对阈值：计划原案 max(5%, 500 tokens) 中的 500 绝对地板
/// 只在 <10k token 的微型窗口生效（生产触发规模 = 75% × ≥128k 窗口，5% 恒
/// 为数千 token，地板无增益），为不误伤小窗口会话与既有测试取纯相对。
const COMPACT_NO_PROGRESS_RATIO: usize = 5; // %

/// （devtool-upgrade）：context_window 三级解析链的最后一级兜底。
/// 历史 32000 对现代 128k+ 模型意味着 24000 token 就触发压缩（编码场景过早
/// 失忆）——未配置且价目表未命中时按 128000 猜。：fallback
/// 窗口下自动压缩**照常跑**（旧「窗口未知整条停用」形态废除）——猜大了有
/// 既有溢出应急链（`context_length_exceeded` → `force_compression` → 重试）
/// 自愈，猜小了只是早压不失忆，两个方向都比不压安全。
pub const FALLBACK_CONTEXT_WINDOW: usize = 128_000;

/// 三级 context_window 解析（纯函数，`AgentLoop` 与 CLI `model list` /
/// `model probe` 共用同一真相源）。返回 `(窗口, 来源)`：
/// - config 显式 → `(Some(w), "config")`
/// - 价目表命中（`max_input_tokens > 0`，custom > downloaded > embedded
///   分层 + bare-suffix 匹配，`zhipu/glm-4.7`→`glm-4.7`）→ `(Some(w), "catalog")`
/// - 都没有 → `(None, "fallback-128k")`，调用方用
///   [`FALLBACK_CONTEXT_WINDOW`] 兜底。
pub fn resolve_context_window_tiered(
    cfg: Option<&serde_json::Value>,
    alias: &str,
    pricing: Option<&nemesis_data::PricingStore>,
) -> (Option<usize>, &'static str) {
    if let Some(cfg) = cfg
        && let Some(w) = nemesis_types::capability::resolve_context_window(cfg, alias)
    {
        return (Some(w as usize), "config");
    }
    if let Some(store) = pricing {
        // 直接用活动别名查（standalone 形态下 alias 即 full
        // model 名，bare-suffix 匹配在 store.lookup 内部完成）。
        if let Some(w) = store
            .lookup(alias)
            .and_then(|p| p.max_input_tokens)
            .filter(|w| *w > 0)
        {
            return (Some(w as usize), "catalog");
        }
        // config 条目把别名映射到 full model 名（如
        // `glm`→`zhipu/glm-4.7`）时，用 full 名再查一轮——bare-suffix
        // `glm-4.7` 命中目录条目。
        if let Some(cfg) = cfg {
            let full = cfg
                .get("model_list")
                .and_then(|v| v.as_array())
                .and_then(|arr| {
                    arr.iter().find(|m| {
                        let name = m.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
                        let full_model = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
                        name == alias || full_model == alias
                    })
                })
                .and_then(|m| m.get("model"))
                .and_then(|v| v.as_str());
            if let Some(full) = full
                && let Some(w) = store
                    .lookup(full)
                    .and_then(|p| p.max_input_tokens)
                    .filter(|w| *w > 0)
            {
                return (Some(w as usize), "catalog");
            }
        }
    }
    (None, "fallback-128k")
}

/// 压缩点一等公民化：有效压缩点解析结果（组合层，钳制在这做）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactTrigger {
    /// 真实窗口（三级链解析值 + fallback）——`force_compression` 的
    /// max_msg_tokens 守卫与 `session_context_status` 的窗口显示继续用它。
    pub window: usize,
    /// 有效压缩点（token）。混合信号 ≥ trigger 即触发压缩。
    pub trigger: usize,
    /// 触发点来源：`"user"`（compact_context_tokens 到点即压）/ `"config"` /
    /// `"catalog"` / `"instance"`（实例窗口兜底 × 75%）/ `"fallback-128k"`
    /// （CLI 展示等无实例场景 × 75%；后两者 = 窗口来源 × 75%）。
    pub source: &'static str,
    /// **窗口**来源（config/catalog/instance/fallback-128k）。与 `source`
    /// 分离：用户压缩点（source="user"）下窗口另有来源；注记与 Dashboard
    /// 展示用窗口来源，不用触发点来源。
    pub window_source: &'static str,
    /// Some(原值) = 用户压缩点超过真实窗口被钳到 window。想突破目录值先设
    /// `context_window`（是用户显式意志）。
    pub clamped_from: Option<usize>,
}

/// 组合解析：per-model 绝对压缩点（`compact_context_tokens`，到点即压）→
/// 未设回落窗口×75% 既有行为（比例一律不动，零行为变化）。纯函数可单测；
/// fresh-read 胶水在 `config_watch::current_compact_trigger`。
///
/// `fallback` = 三级链全 miss 时的（窗口, 来源标签）：agent 侧传实例窗口
/// （启动时三级链物化值 / 测试显式 set_context_window——**旧路径语义**，
/// config 无 model_list 时行为与既有 `unwrap_or_else(instance.context_window)`
/// 完全一致）；CLI 展示传编译期默认 128k。
pub fn resolve_compact_trigger(
    cfg: Option<&serde_json::Value>,
    alias: &str,
    pricing: Option<&nemesis_data::PricingStore>,
    fallback: (usize, &'static str),
) -> CompactTrigger {
    let (window_opt, window_source) = resolve_context_window_tiered(cfg, alias, pricing);
    let (window, fallback_source) = window_opt.map_or(fallback, |w| (w, window_source));
    // 窗口来源独立记录——window_opt=Some 时是三级链来源（config/catalog），
    // None 时是调用方兜底标签（agent 运行期 "instance" / CLI 展示
    // "fallback-128k"）。：三级链全 miss 时按 fallback
    // 窗口照常自动压缩（旧 「窗口未知整条停用」形态废除）——查内置
    // 价目表已有，查不到兜底 128k，两态都可压。
    let resolved_window_source: &'static str = if window_opt.is_some() {
        window_source
    } else {
        fallback.1
    };
    let user = cfg
        .and_then(|c| nemesis_types::capability::resolve_compact_context_tokens(c, alias))
        .filter(|t| *t > 0)
        .map(|t| t as usize);
    match user {
        Some(t) if t > window => CompactTrigger {
            window,
            trigger: window,
            source: "user",
            window_source: resolved_window_source,
            clamped_from: Some(t),
        },
        Some(t) => CompactTrigger {
            window,
            trigger: t,
            source: "user",
            window_source: resolved_window_source,
            clamped_from: None,
        },
        None => CompactTrigger {
            window,
            trigger: window * COMPACT_SUMMARIZE_RATIO / 100,
            source: fallback_source,
            window_source: resolved_window_source,
            clamped_from: None,
        },
    }
}

/// （2026-11-08 七轮调研落地批次③） 轮末有效触发点（纯函数）。
/// 任务边界压缩开启时触发点提前到 soft 位（trigger ×2/3——soft 的既有
/// 定义，默认路径数学恒等窗口 50%）；关闭时与压缩点重合（行为与现状
/// 逐位一致）。只动触发时机，不动判定核心（混合信号/守卫/摘要链零变化）。
pub(crate) fn turn_end_effective_trigger(boundary_on: bool, trigger: usize) -> usize {
    if boundary_on {
        trigger * 2 / 3
    } else {
        trigger
    }
}

// ---------------------------------------------------------------------------
// （加固）：压缩原因档位 + 会话注记
// ---------------------------------------------------------------------------

/// 压缩事件档位：自动压缩注记的限频/文案档位（注记 = 折叠小徽标，见
/// [`AgentLoop::emit_compaction_note`]；触发细节在日志，用户面只留档位名）。
/// 手动 /compact 的回执走 `compact_session` 返回值（行为不变），`Manual`
/// 仅用于方言 PreCompact/PostCompact hook 标签（原 "manual" 字面量的
/// 枚举化，输出不变）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompactReason {
    /// soft 档首次越过（接近压缩点的预警；soft 本身不压缩，只提示）。
    AutoSoft,
    /// summarize 档触发（自动压缩真正发生）。
    AutoSummarize,
    /// 手动 /compact（compact_session；回执走返回值，不落注记）。
    Manual,
}

impl CompactReason {
    /// 方言 PreCompact/PostCompact hook 的 kind 标签（"auto"/"manual" 二值
    /// 不变——hook 消费方零影响）。
    pub(crate) fn hook_kind(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            _ => "auto",
        }
    }

    /// 会话注记的档位名。
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::AutoSoft => "压缩预警",
            Self::AutoSummarize => "自动压缩",
            Self::Manual => "手动压缩",
        }
    }

    /// 限频记账键（同会话同档位共享限频窗）。
    pub(crate) fn note_tag(self) -> &'static str {
        match self {
            Self::AutoSoft => "soft",
            Self::AutoSummarize => "summarize",
            Self::Manual => "manual",
        }
    }
}

/// 同会话同档位注记限频窗（10 分钟；防长会话在阈值附近反复震荡刷屏）。
const COMPACT_NOTE_RATELIMIT_MS: i64 = 10 * 60 * 1000;

/// 注记限频判定（纯函数）。`last` = (上次档位 tag, 上次墙钟 ms)；不同
/// 档位随时可发，同档位限频窗内静默。
pub(crate) fn compaction_note_allowed(
    last: Option<(&'static str, i64)>,
    reason_tag: &str,
    now_ms: i64,
) -> bool {
    match last {
        Some((tag, ts)) => {
            tag != reason_tag || now_ms.saturating_sub(ts) >= COMPACT_NOTE_RATELIMIT_MS
        }
        None => true,
    }
}

/// soft 预警注记文本（纯函数；含信号/阈值/窗口来源三要素——细节收进
/// 前端徽标的展开面，折叠态只露「压缩预警」档位名）。
pub(crate) fn compaction_soft_note_text(
    signal: usize,
    threshold: usize,
    window_source: &str,
) -> String {
    format!(
        "[{}] 压力信号 {} / {}（窗口来源 {}）——接近压缩点，到点将自动把较早历史折叠为摘要。",
        CompactReason::AutoSoft.label(),
        signal,
        threshold,
        window_source,
    )
}

/// 压缩耗时片段（2026-11-09 用户需求：完成记录带耗时，历史里永久可查——
/// 「压缩花了多久」此前只活在实时徽标，完成即丢）。<60s →「32 秒」；
/// ≥1min →「1分32秒」。
pub(crate) fn fmt_compact_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    if secs >= 60 {
        format!("{}分{}秒", secs / 60, secs % 60)
    } else {
        format!("{secs} 秒")
    }
}

/// 压缩完成注记文本（2026-11-09 压缩提示徽标化）：结果导向短句——历史里
/// 这条是「本轮自动压缩发生了」的唯一持久痕迹（触发细节在日志）。`covered`
/// = 本次新折叠条数，`kept` = 逐字保留尾巴条数，`elapsed` = 本次压缩耗时
/// （从进行中徽标发出起测——用户看到「开始」到看到「完成」的真实间隔）。
pub(crate) fn compaction_outcome_text(
    covered: usize,
    kept: usize,
    elapsed: std::time::Duration,
) -> String {
    format!(
        "[自动压缩] 已折叠较早历史为摘要（本次覆盖 {covered} 条，最近 {kept} 条原样保留，耗时 {}）。",
        fmt_compact_elapsed(elapsed)
    )
}

/// 压缩进行中徽标文本（2026-11-09 压缩提示徽标化）：每次尝试必发、
/// **不落盘**——前端渲染为带流动竖条的进行中徽标，完成注记或最终回复到场
/// 时移除。历史里持久化的只有完成结果（无「正在折叠」中间态）。
pub(crate) const COMPACT_IN_PROGRESS_NOTE: &str = "[自动压缩] 正在折叠较早历史为摘要…";

/// 手动 /compact 的进行中徽标文本（2026-11-09）：同 [`COMPACT_IN_PROGRESS_NOTE`]
/// 形态，括号档位区别「自动/手动」——手动压缩要走摘要 LLM（先估后发分带，
/// 装不下走级联/降级梯，见 summarize_prefix_owned 规则 R）可达分钟级，是
/// 「busy 挂死」体感的主要来源，徽标让用户一眼看出是在压缩而非卡死。
pub(crate) const COMPACT_IN_PROGRESS_NOTE_MANUAL: &str = "[手动压缩] 正在折叠会话历史为摘要…";

/// 无进展弃用回执文本（仅实时不落盘；历史零痕迹——弃用轮 covers 不推进，
/// 重载后世界状态与压缩前一致）。
pub(crate) const COMPACT_DISCARDED_NOTE: &str =
    "[自动压缩] 摘要未取得有效进展，已弃用，稍后自动重试。";

/// 摘要生成失败回执文本（仅实时不落盘，同 [`COMPACT_DISCARDED_NOTE`]）。
/// 只用于**不置退避**的失败臂（策略槽 Skip 判定——下一次触发照常尝试，
/// 所以说「稍后」）；置退避的臂走 [`compaction_failed_note_with_reason`]
/// （文案自带退避去向，与 [`CompactState::backoff_until`] 行为一致）。
pub(crate) const COMPACT_FAILED_NOTE: &str = "[自动压缩] 摘要未能生成，稍后自动重试。";

/// 失败退避的去向说明：时长与 [`COMPACT_FAILURE_BACKOFF_SECS`] 同源推导
/// （常量改动文案自动跟；测试钉死分钟数与「/compact 可立即重试」出口）。
pub(crate) fn compaction_backoff_hint() -> String {
    format!(
        "约 {} 分钟后自动重试，手动 /compact 可立即重试",
        COMPACT_FAILURE_BACKOFF_SECS / 60
    )
}

/// 失败注记组装（带原因链 + 退避去向）：用户要求放弃必须说清「为什么」——
/// 正文点明「失败 → 已自动重试仍失败 → 本轮放弃 → 之后怎么办」，原因截断
/// 钳位（防上游错误文本千字刷屏，见 [`truncate_reason_for_note`]）。
/// 只用于**已置退避**的失败臂。
pub(crate) fn compaction_failed_note_with_reason(reason: &str) -> String {
    format!(
        "[自动压缩] 摘要未能生成，已自动重试仍失败：{}；本轮放弃——{}。",
        truncate_reason_for_note(reason),
        compaction_backoff_hint()
    )
}

/// 空转前缀一次性注记（小窗口实测根修）：触发点已过但边界
/// 无可摘要内容（逐字尾巴预算覆盖全部对话轮，前缀只剩 system/超限轮）时
/// 发。此前该状态静默——触发侧把空转当失败记账，两轮烧掉旧 stuck 闩暂停
/// 自动压缩（该闩已退役，历史注记保留），且日志只有一条误导性 WARN（「LLM failure」——实际零 LLM 调用）。
pub(crate) const COMPACT_NOOP_PREFIX_NOTE: &str = "[自动摘要无事可做] 上下文已过压缩触发点，但逐字保留尾巴已覆盖全部对话内容，没有可折叠的前缀（system 提示与超限单消息不可摘要）。本次跳过摘要且不计失败；若 context 百分比长期偏高，多为 system/工具常量超出窗口配置——调大 context_window 或调小 compact_keep_recent_tokens 可缓解。";

/// 摘要 LLM 失败退避时长（秒，2026-12-23 减法手术）：一次摘要尝试（内层
/// with_one_retry 同窗重试 + 空输出升档 + 超窗降级/降级梯各档）全部尽力后
/// 仍 Err →
/// 本会话自动压缩退避此时长，期间静默跳过。600s = 与旧救援冷却同量级的
/// 成本上界（每会话至多每 10 分钟一次摘要尝试），且**有界自释放**——
/// 不会像旧 stuck 永闩那样在「信号永不回落」场景下永久死锁。成功采用 /
/// 信号回落 / 手动 /compact 成功即提前清退避。
const COMPACT_FAILURE_BACKOFF_SECS: u64 = 600;

/// 增量摘要链的 grounding（全前缀校准）节奏：每这么多次采纳后，下一次
/// 摘要先走全前缀 grounding 路径（全量单请求/级联，见
/// [`summarize_prefix_owned`]），全前缀重摘成功采纳后归零。
///
/// **尽力而为（2026-12-23）**：全前缀随会话长度无界增长，超出可行域
/// （估算 > 2×窗口）或级联仍超限时**降级为增量折叠**而不是失败——历史
/// 越长越摘不动全前缀是滚动摘要的固有几何（折叠掉的原文不可能再整段
/// 重读），降级轮按增量臂计数（+1，不归零）。默认配置下每周期折叠量
/// 约占窗口六成，第 8 次采纳时前缀已远超可行域 → 定期校准实际只在
/// 「压缩点远低于窗口」的小周期配置下生效；大周期会话等价于纯滚动摘要。
const COMPACT_GROUNDING_EVERY_ADOPTIONS: u32 = 8;

/// 折叠增量短路阈值（F5，防御性封底）：折叠切片
/// 折叠增量短路一次性注记（与 [`COMPACT_NOOP_PREFIX_NOTE`] 同款单发闸
/// `noop_noticed`，不同文案——触发条件不同：有事可折但增量太小）。
const COMPACT_NO_INCREMENT_NOTE: &str = "[自动摘要跳过] 上下文已过压缩触发点，但本次可折叠的增量太小（省不回无进展守卫的 5% 门槛），单独跑一次摘要链不成比例。本次跳过且不计失败；增量累积到下一次触发时会正常压缩。";

/// 降级裁剪的单轮内容保留字符数**起始值**（头尾各留此量，中间注记截断
/// 量）。请求被上游判上下文超限/按估算装不下时进入「裁到预算」
/// （[`clip_turns_to_budget`]）：自此值起逐次减半，直到裁后切片的估算
/// ≤ 预算或降到下限 [`COMPACT_DEGRADE_CLIP_FLOOR_CHARS`]（下限仍超 →
/// 舍弃最旧轮）——请求体积有界是**构造保证**，不依赖「轮次恰好够长」
/// （固定值对一堆短轮原样保留，N 轮总量无上界 = 旧形态的洞）。
const COMPACT_DEGRADE_CLIP_CHARS: usize = 2000;

/// 降级裁剪的单轮内容保留字符数**下限**（头尾各留此量）。均裁到此仍超
/// 预算 = 轮数太多：不再继续压薄（每轮只剩几十字符的「均裁」摘要质量趋
/// 零，压到 0 更是只剩截断注记的零信息请求），改为**从最旧一侧整条舍弃**
/// 直到装下——降级摘要向近期倾斜（保留下来的每轮都还有头尾各 125 字符
/// 的实内容），至少保留最新 1 条。被舍弃的轮数由
/// [`finalize_summary_text`] 在摘要产物侧如实注记。
const COMPACT_DEGRADE_CLIP_FLOOR_CHARS: usize = 125;

/// 「裁到预算」的目标 token 余量（纯函数 [`degrade_target_tokens`] 用）：
/// 摘要指令骨架（头部 + 七节 schema 后缀 + UPDATE 措辞）与 wire 框架的
/// 估算余量。
const SUMMARY_INSTRUCTION_RESERVE_TOKENS: usize = 1024;

/// bare-concat wire 每轮的框架开销（`role: ` 前缀 + 换行）估算 token：
/// [`clip_turns_to_budget`] 估算裁后请求体积时按条数计入——条数上千时
/// 这项与内容同量级，不能漏。
const BARE_LINE_OVERHEAD_TOKENS: usize = 4;

/// 降级梯（裁到预算逐档收缩）的档数上限与逐档收缩倍率（2026-12-23
/// 三次加固）：第 1 档按 [`degrade_target_tokens`] 的目标裁剪，失败后目标
/// 逐档 ÷ [`COMPACT_CLIP_LADDER_SHRINK`] 重发——目标 T → T/4 → T/16，覆盖
/// 「真实 token 密度是估算 4~16 倍」的口径偏差（单档只兜 ≤2×：估算偏低
/// 更多的会话上裁后请求照样超限 = 首次折叠/摘要缓存丢失后永久失败）。
/// 档内**任何**失败都继续缩档、不以错误文案判死——梯子是最后一条路，
/// 见 [`summarize_clipped_ladder_owned`]；墙钟由一个
/// [`AUX_SUMMARY_TIMEOUT`] 预算封顶，不随档数放大。
const COMPACT_CLIP_LADDER_MAX_ROUNDS: usize = 3;
const COMPACT_CLIP_LADDER_SHRINK: usize = 4;
/// token 预算尾巴边界。从尾部按 MODEL-FACING 投影逐条回退累积，
/// 返回最小的 `start` 使 `history[start..]` 的估算 token ≤ budget——
/// 即逐字尾巴最多吃掉 `budget_tokens`。整段最后一条单独超预算时仍保留
/// 该条（尾巴至少含最近一条，与 pi keepRecentTokens 的语义一致）。
/// 纯 user/assistant 前缀下保证 ≤ 预算；随后的 tool_safe_boundary 回退
/// （永不切在 tool 对中间）可再轻微超出——那是正确性换预算的既定取舍。
pub(crate) fn token_budget_boundary(
    history: &[crate::types::ConversationTurn],
    budget_tokens: usize,
) -> usize {
    let mut acc = 0usize;
    let mut start = history.len();
    while start > 0 {
        let t = estimate_tokens_for_turns_projected(&history[start - 1..start]);
        // 首条（最后一条消息）无条件保留：`start < history.len()` 才 break。
        if acc + t > budget_tokens && start < history.len() {
            break;
        }
        acc += t;
        start -= 1;
    }
    start
}

/// 摘要请求单消息 token 上限的统一定义（[`summarize_prefix_owned`] 的
/// 超限守卫与触发侧「值得摘要」闸共用同一常量，防两处口径漂移）。
pub(crate) fn summarizer_max_msg_tokens(context_window: usize) -> usize {
    context_window / 2
}

/// 边界前进是否「真实」（小窗口实测根修）：新增可折叠段
/// `history[max(c,1)..new_c]` 里必须存在至少一条可摘要的 user/assistant 轮
/// （且不超摘要单消息上限）。`new_c > c` 本身可能是假前进——history[0] 是
/// system turn（[`project_history_for_request`] 每轮重建、永不摘要），当
/// 逐字尾巴预算覆盖全部对话轮时边界停在 1，前缀只剩 system：此前该状态
/// 会被当失败记账（瞬时 None + WARN），两轮烧掉旧 stuck 闩暂停自动压缩
/// （该闩已退役，历史注记保留），
/// 而真相只是「无事可做」。false = 跳过调用、不记失败。
pub(crate) fn summarize_advance_worthwhile(
    history: &[crate::types::ConversationTurn],
    c: usize,
    new_c: usize,
    context_window: usize,
) -> bool {
    let max_msg_tokens = summarizer_max_msg_tokens(context_window);
    let start = c.max(1).min(history.len());
    let end = new_c.min(history.len());
    // 边界倒退：`new_c > c` 是内置触发闸，但策略槽
    // `Compact`（WASM 组件意志，契约=强制压缩无前置条件）绕过它——rewind
    // 截断/config 热改 keep_recent_tokens 后 new_c < c 真实可达，切片
    // `history[start..end]` 直接 panic 炸掉整个 turn。倒退 = 无新增可折叠
    // 内容，与空切片同语义返回 false（跳过调用、不记失败）。
    if end <= start {
        return false;
    }
    history[start..end].iter().any(|t| {
        (t.role == "user" || t.role == "assistant")
            && crate::session::estimate_tokens(&t.content) <= max_msg_tokens
    })
}

/// 全前缀 `history[..new_c]` 是否含可摘要轮（user/assistant 且不超单消息
/// 上限）——与 [`summarize_prefix_owned`] 全量路径的超限守卫同谓词。
/// BUG-20261213-048：无可摘要轮时摘要请求根本不会发起（瞬时 None），
/// 调用方须按「未尝试」处理。
pub(crate) fn prefix_has_summarizable_turn(
    history: &[crate::types::ConversationTurn],
    new_c: usize,
    context_window: usize,
) -> bool {
    let max_msg_tokens = summarizer_max_msg_tokens(context_window);
    let end = new_c.min(history.len());
    history[..end].iter().any(|t| {
        (t.role == "user" || t.role == "assistant")
            && crate::session::estimate_tokens(&t.content) <= max_msg_tokens
    })
}

/// 前的旧尾巴语义，现降级为回退路径：`compact_keep_recent_tokens = 0`
/// （显式配置）时 `maybe_update_summary` 的逐字尾巴仍按「保留近
/// [`K_TARGET`] 条」计算。默认路径（非 0）按 token 预算
/// （[`AgentLoop::current_compact_keep_recent_tokens`]）定界，见
/// [`token_budget_boundary`]。
pub(crate) const K_TARGET: usize = 6;

/// Aggressive verbatim-tail size used by `force_compression` (the last-resort
/// retry path on LLM context errors). Smaller than `K_TARGET` because the
/// situation is already an emergency — prefer a larger summarized prefix over
/// failing the request. A second compression folds everything into the summary
/// (tail → 0).
pub(crate) const SMALL_K_FORCE: usize = 2;

/// Session-keyed state maps on `AgentLoop` (`compact_state`, `summarizing`) are
/// size-bounded: when one exceeds this many entries we clear it wholesale. These
/// maps are best-effort — losing an entry just re-learns the state on the next
/// relevant call — and a wholesale clear under size pressure avoids the
/// unbounded-growth anti-pattern (one entry per session, never evicted, leaking
/// for the whole bot-process lifetime).
pub(crate) const SESSION_STATE_MAX_ENTRIES: usize = 512;

/// Voice-playback suffix appended to the last user message when voice mode is
/// on (transient — never persisted to instance history / session_log).
/// hoisted from an inline literal so the replay ledger records the
/// exact same bytes the provider saw (single source of truth).
pub(crate) const VOICE_PLAYBACK_SUFFIX: &str = "（语音播报模式已开启，请用简洁、便于口语播报的方式回复，避免使用代码块、表格等不适合语音的内容。）";

/// Fold the summary cache over the history + enforce tool-pair consistency —
/// the persisted-derived projection every main-loop LLM request starts from.
///
/// extracted from `build_messages_with_memory` so the replay
/// ledger (`crate::replay`) rebuilds requests through the SAME code path —
/// production build and audit replay cannot drift apart (single source of
/// truth; same lesson as the memory-tool schema-drift fix).
///
/// `summary` is `(text, covers_up_to)`; `None` sends the history verbatim.
/// `covers_up_to` indexes the full history vector including the system prompt
/// at index 0. The system prompt is never summarized and never rewritten —
/// it is re-emitted byte-identical as the leading system message, and the
/// summary travels as a standalone user turn right after it (first turn when
/// there is no system prompt). That makes "first non-system message is user"
/// a structural property of the projection layer: the verbatim tail may
/// legitimately start at an assistant/tool turn, and the fold boundary no
/// longer has to chase a user anchor (the user-first clamp this replaced was
/// the dead-zone geometry behind BUG-20261211-023).
pub(crate) fn project_history_for_request(
    history: &[crate::types::ConversationTurn],
    summary: Option<(&str, usize)>,
) -> Vec<crate::types::ConversationTurn> {
    let mut turns: Vec<crate::types::ConversationTurn> = if let Some((text, covers_up_to)) = summary
    {
        let c_idx = covers_up_to.min(history.len());
        // Verbatim tail starts at c_idx but never re-includes the system
        // prompt at index 0 (it is re-emitted verbatim below).
        let tail_start = c_idx.max(1).min(history.len());
        let summary_block = format!("## Summary of Previous Conversation\n\n{}", text);

        let mut out: Vec<crate::types::ConversationTurn> =
            Vec::with_capacity(history.len() - tail_start + 2);
        if history.first().is_some_and(|t| t.role == "system") {
            // System prompt stays byte-identical across summary updates —
            // merging the summary into it used to rewrite (and thereby fully
            // invalidate) the cached prefix on every re-summarization.
            out.push(history[0].clone());
        }
        // Summary as a standalone user turn right after the system prompt
        // (or as the very first turn when there is no system prompt): the
        // provider's "first non-system message must be user" requirement is
        // satisfied by this turn alone.
        out.push(crate::types::ConversationTurn {
            role: "user".to_string(),
            content: summary_block,
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: chrono::Local::now().to_rfc3339(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        });
        out.extend(history[tail_start..].iter().cloned());
        out
    } else {
        history.to_vec()
    };

    // (projection prune): tool results fold to their bounded
    // model-facing form HERE — history keeps the originals (recoverable
    // mid-sections, branchable history), the provider never sees an
    // oversized tool result. Recorded override wins (spill locator / guard
    // nudges — not recomputable); else the pure prune recompute. Idempotent:
    // prune output stays under the inline threshold, so old sessions whose
    // tool content is already pruned pass through byte-untouched. Because
    // replay rebuilds through this same function, the fold automatically
    // applies to audit replay too (no injection-ledger entry needed — the
    // transform is a pure function of the history state).
    for turn in &mut turns {
        if turn.role == "tool" {
            turn.content = turn.model_facing_content().into_owned();
        }
    }

    // Enforce tool-pair consistency at the LLM boundary. Upstream paths
    // (summarization, session save/load) can leave an assistant tool_call
    // whose result was dropped — or vice versa — and providers then reject
    // the whole request with 400 "insufficient tool messages following
    // tool_calls". Every main-loop LLM call's messages flow through here,
    // so repairing this local copy is the universal guarantee: the
    // provider never sees an inconsistent sequence, regardless of which
    // upstream path produced the history. (Non-destructive: the instance's
    // own history is untouched; only the outgoing view is cleaned.)
    crate::types::repair_tool_message_pairs(&mut turns);
    turns
}

impl AgentLoop {
    /// Advance the summary cache if the verbatim tail is over the context
    /// threshold.
    ///
    /// Inline-summarization pipeline (replaces Go's `maybeSummarize`). The
    /// summary cache covers `history[..covers_up_to]`; `build_messages` sends
    /// `history[covers_up_to..]` verbatim. Token pressure is therefore on the
    /// *tail* (what the LLM actually receives), so the threshold is evaluated
    /// against the tail, not the full history.
    ///
    /// 尾巴边界从「条数 K_TARGET=6」改为「token 预算」
    /// （`agents.defaults.compact_keep_recent_tokens`，默认 20000；0 = 旧按
    /// 条数回退路径）。预算内从尾部逐条回退定界（[`token_budget_boundary`]），
    /// 再经 [`tool_safe_boundary`] 回退保证永不切在 tool_call/result 对中间。
    /// 压缩条件 = 尾巴超阈值 **且** `new_c > c`——后者保证摘要永远前进、
    /// 绝不重摘同一段（旧 `tail_len > K_TARGET` 的等价改写，并顺带封住
    /// tool 回退把边界顶回 c 之内的理论倒退）。History is never mutated
    /// (append-only); bounding is the session store's job.
    ///
    /// Persistence: this updates the in-memory cache on the instance. The save
    /// path persists the cache alongside the full history (see.3).
    ///
    /// 调用点（2026-11-27 第二批）：**唯一活调用点 = run_loop 轮顶**
    /// （每轮 LLM 调用前）。轮末 finalize 的调用点已停用（turn.rs 注释
    /// 保留备还原——它会阻塞最终回复出站；防溢出由轮顶「下 turn 第 1 轮、
    /// 任何调用前必压」结构性承担）。两轴语义不变：`at_turn_end=true` =
    /// 任务边界轴（soft 位），现由轮顶首回合（turns_used==0 +
    /// compact_boundary 开）消费；`false` = 标准触发位（「别撞墙」到点
    /// 即压），轮顶其余回合消费。
    pub(crate) async fn maybe_update_summary(
        &self,
        instance: &AgentInstance,
        session_key: &str,
        channel: &str,
        chat_id: &str,
        at_turn_end: bool,
    ) {
        let history = instance.get_history();
        // 压缩点一等公民化：触发点 = per-model `compact_context_tokens`
        // （到点即压）→ 未设回落窗口×75% 既有行为（三级链 fresh-read，
        // `current_compact_trigger` 组合钳制）。真实窗口（trig.window）继续
        // 供 summarize 的 max_msg_tokens 守卫使用，语义不变。
        let trig = self.current_compact_trigger(instance.context_window());
        let context_window = trig.window;

        // C indexes the full history (system prompt at index 0); the verbatim
        // tail build_messages sends is history[C..]. Clamp to history length
        // for safety against a stale cache index.
        let cache = instance.get_summary_cache();
        let c = cache
            .as_ref()
            .map(|c| c.covers_up_to)
            .filter(|&c| c >= 1)
            .unwrap_or(0)
            .min(history.len());
        let existing_summary = cache.as_ref().map(|c| c.text.as_str()).unwrap_or("");

        // Token pressure is on the tail (system + summary + history[C..] is
        // what build_messages emits). The covered prefix is already folded into
        // the summary, so it does not count toward pressure.: measured over
        // the MODEL-FACING projection — history keeps tool originals since the
        // size gates moved to build_messages, so the raw estimate would count
        // a 70KB original the provider only ever sees as a bounded locator.
        let tail_tokens = estimate_tokens_for_turns_projected(&history[c..]);
        // 混合信号（实报锚定，单一真相源 compact_signal_components）：
        // 锚点在 = 实报 + 锚后增量估算（误差每轮被新实报清零，双向收敛）；
        // legacy (Some, None) 保守 max；无 usage lane 回落纯估算。软位/
        // 触发/失效判定/记账全部用同一信号，守卫比较只认同轴估算（见下方
        // 无进展守卫）——单一信号源防轴间口径漂移。
        let (signal, anchor_tokens, delta_tokens) = {
            let states = self.compact_state.lock();
            compact_signal_components(states.get(session_key), &history, tail_tokens)
        };
        // policy 槽入参的 provider 分量：锚点在 = anchor+delta（provider
        // 真值 + 锚后增量投影），无锚 = 0（旧形态为裸存储值）。
        let provider_signal = anchor_tokens
            .map(|a| a.saturating_add(delta_tokens))
            .unwrap_or(0);
        // soft = 压缩点的 2/3：默认路径数学恒等旧形态（0.75w × 2/3 = 0.5w =
        // 旧 window×50%）；用户压缩点下 soft 随点走（沿用 window×50% 会在
        // 「1M 模型设 200K 压缩点」场景于 500K 才响——压缩点早过了）。
        let soft = trig.trigger * 2 / 3;
        let threshold = trig.trigger;
        // 任务边界压缩：开启时**轮末**触发点提前到 soft 位——此刻最终回复
        // 已出、下一任务未开始，压缩永远发生在任务边界且带足余量（中途撞
        // overflow 应急链=cache 全失效重算的概率随之坍缩）。轮顶中途调用点
        // （at_turn_end=false）不参与该提前——恒用标准触发位。
        // effective 只喂内置触发判定与失败退避呼吸臂（下方 will_summarize /
        // 清退避臂两处）；policy 槽 input 的 threshold 保持 trig.trigger 原语义
        // （组件契约不变）。
        let effective_threshold = if at_turn_end {
            turn_end_effective_trigger(self.current_compact_boundary(), trig.trigger)
        } else {
            trig.trigger
        };

        // new boundary — token budget (default) or legacy count fallback
        // (0), then back off any tool_call/result pair straddling it.
        // Summarize runs only when the tail is over threshold AND the new
        // boundary actually advances past C. A short tail that is huge in
        // tokens (a large system prompt or an early oversized tool result that
        // still fits the budget) can't be helped by advancing C — leave it to
        // force_compression.
        let keep_tokens = self.current_compact_keep_recent_tokens();
        let raw_new_c = if keep_tokens > 0 {
            token_budget_boundary(&history, keep_tokens)
        } else {
            history.len().saturating_sub(K_TARGET)
        };
        let new_c = tool_safe_boundary(&history, raw_new_c);
        // user-first 约束已上移到投影层（2026-12-11 层解耦重构）：摘要以
        // 独立 user turn 紧跟 system（[`project_history_for_request`]），
        // wire 的第一条非 system 消息**结构性恒为 user**——折叠边界不再
        // 需要回退到最近 user 轮，可以落在任意几何（含单 turn 无 user 的
        // 长工具尾）。此处曾有的 user-first 钳制正是与之组合成确定性自旋
        // 死区的根因（BUG-20261211-023），已删除。`tool_safe_boundary`
        // 保留：折叠边界永不切在 tool_call/result 对中间仍是硬约束。
        // 触发比较用混合信号（锚点实报 + 增量，双向收敛）。`new_c > c`
        // 闸保留——可折叠前缀没变化时（尾巴太短/工具与 system 占大头）摘要帮
        // 不上，交给 force_compression，不空转。
        // 比较轴 = effective_threshold（边界压缩开启时为 soft 位）。
        let mut will_summarize = signal >= effective_threshold && new_c > c;

        // 循环策略槽（WASM 样板工程）：触发裁决开放（盘点 #17）。
        // Builtin = 保留内置式；Compact/Skip = 组件覆盖。失败退避 / soft
        // 记账 / summarizing 互斥等状态治理仍在宿主，基于覆盖后的
        // will_summarize 走原路径（`policy` 模块文档是设计真相源）。
        {
            use crate::r#loop::policy::{CompactTriggerInput, CompactTriggerVerdict};
            let input = CompactTriggerInput {
                session_key: session_key.to_string(),
                tail_tokens,
                provider_signal,
                signal,
                threshold,
                soft,
                window: context_window,
                covers_up_to: c,
                new_boundary: new_c,
            };
            let slot = self.compact_policy.read().clone();
            match slot.should_compact(&input).await {
                CompactTriggerVerdict::Compact => will_summarize = true,
                CompactTriggerVerdict::Skip => will_summarize = false,
                CompactTriggerVerdict::Builtin => {}
            }
        }

        // 空转前缀闸（小窗口实测根修）：物理可能性优先于策略
        // 意志——前缀没有可摘要内容时任何策略的 Compact 都只能产出瞬时
        // None。闸门拦截发生在摘要尝试之前，空转不空烧 LLM 调用；
        // 一次性系统注记对齐停用态（用户侧 pct 长期偏高不再零解释）。
        if will_summarize && !summarize_advance_worthwhile(&history, c, new_c, context_window) {
            will_summarize = false;
            info!(
                "[AgentLoop] summarize skipped for {}: new boundary {new_c} covers no summarizable content (system turn / oversized messages only); no attempt made, no failure counted",
                session_key
            );
            let fire = {
                let mut states = self.compact_state.lock();
                if states.len() > SESSION_STATE_MAX_ENTRIES {
                    states.clear();
                }
                let st = states.entry(session_key.to_string()).or_default();
                if st.noop_noticed {
                    false
                } else {
                    st.noop_noticed = true;
                    true
                }
            };
            if fire {
                // 徽标化（2026-11-09）：落盘 note_kind="compaction" + 实时
                // 徽标帧（配置建议长文收进徽标展开面）。
                self.persist_and_send_compaction_note(
                    session_key,
                    channel,
                    chat_id,
                    COMPACT_NOOP_PREFIX_NOTE,
                )
                .await;
            }
        }

        // F5 折叠增量短路（BUG-20261211-023 防复发封底）：折叠切片
        // `history[c.max(1)..new_c]` 的投影估算（与 tail_tokens 同轴——
        // 含 tool 投影质量，被折掉的 tool 往返是真节省）连无进展守卫的
        // 5% 门槛（`min_save = est_before×RATIO/100`，与下方守卫同源）
        // 都够不到时直接跳过——守卫的弃用判决前移到闸门口，LLM 链一次
        // 都不烧（增量不够时摘了也必然被守卫丢弃：saved ≈ fold_increment
        // − 摘要增长）。曾有的 user-first 钳制 ×无 user 工具尾把折叠
        // 增量钉在 1 条消息却照烧 3 调用摘要链——层解耦（摘要独立 user
        // turn + 钳制删除）后死区消失，本闸封住残余退化几何。刻意用
        // **相对门槛**而非绝对 token 地板：绝对地板会误杀小窗口/小会话
        // 的正当地折叠（比例上划算但绝对值小），也让玩具尺度的机制单测
        // 无法触达摘要路径。
        if will_summarize {
            let slice_start = c.max(1).min(history.len());
            let slice_end = new_c.min(history.len());
            let fold_increment = if slice_end > slice_start {
                estimate_tokens_for_turns_projected(&history[slice_start..slice_end])
            } else {
                0
            };
            let est_before_floor =
                crate::session::estimate_tokens(existing_summary).saturating_add(tail_tokens);
            let min_save_floor = est_before_floor * COMPACT_NO_PROGRESS_RATIO / 100;
            if fold_increment < min_save_floor {
                will_summarize = false;
                info!(
                    "[AgentLoop] summarize skipped for {}: fold increment {slice_start}..{slice_end} ≈ {fold_increment} tokens < guard floor {min_save_floor} (adoption would be discarded anyway); no attempt made, no failure counted",
                    session_key
                );
                let fire = {
                    let mut states = self.compact_state.lock();
                    if states.len() > SESSION_STATE_MAX_ENTRIES {
                        states.clear();
                    }
                    let st = states.entry(session_key.to_string()).or_default();
                    if st.noop_noticed {
                        false
                    } else {
                        st.noop_noticed = true;
                        true
                    }
                };
                if fire {
                    self.persist_and_send_compaction_note(
                        session_key,
                        channel,
                        chat_id,
                        COMPACT_NO_INCREMENT_NOTE,
                    )
                    .await;
                }
            }
        }

        // ⑩ Graded tiers (soft notice). The old stuck-latch / deadman-rescue /
        // fuse machinery is retired (2026-12-23 减法手术)：失败面收敛为单条
        // 有界退避——摘要 LLM Err → backoff（失败臂置位，下方检查跳过），
        // 成功采用 / 信号回落呼吸臂 / force 成功即清。
        // soft 预警注记待发旗（emit 内部要再取 compact_state 锁——
        // parking_lot 不可重入，必须在下方锁作用域外发）。
        let mut soft_note_fired = false;
        // 失败退避激活旗（锁外判定 return，同 soft_note_fired 纪律）。
        let mut backoff_active = false;
        {
            let mut states = self.compact_state.lock();
            if states.len() > SESSION_STATE_MAX_ENTRIES {
                states.clear();
            }
            let st = states.entry(session_key.to_string()).or_default();

            // 压缩点钳制一次性告知（独立于 soft——配置错误应该立刻可见，
            // 不等上下文涨到软位）。
            if let Some(orig) = trig.clamped_from
                && !st.clamped_noticed
            {
                st.clamped_noticed = true;
                warn!(
                    "[AgentLoop] compact_context_tokens {} exceeds the real context window {} (source: {}); clamped to the window. To raise the window, set context_window explicitly",
                    orig, trig.window, trig.source
                );
            }

            if signal >= soft && !st.soft_noticed {
                st.soft_noticed = true;
                soft_note_fired = true;
                info!(
                    "[AgentLoop] context pressure at ~{}% of compaction point ({} / {}, source: {}); summarization will trigger at {}",
                    // saturating_mul：signal 可达 provider 实报钳负饱和后的
                    // u64 大量级，裸乘 100 debug panic（BUG-20261119-175）。
                    signal.saturating_mul(100) / trig.trigger.max(1),
                    signal,
                    trig.trigger,
                    trig.source,
                    trig.trigger
                );
            }

            // 呼吸臂：信号回落到触发点以下 = 压力解除，清失败退避
            //（清闩轴与触发轴同源（effective）——触发点提前后「回落到
            // 触发点以下」的判定跟着走，两轴不劈叉）。
            if signal < effective_threshold {
                st.backoff_until = None;
            }

            // 失败退避检查：仅在真要摘要（will_summarize）时拦截——
            // 退避期内的每轮触发静默跳过（info 留痕），不再空烧 LLM 调用。
            if will_summarize {
                backoff_active = st
                    .backoff_until
                    .is_some_and(|until| std::time::Instant::now() < until);
            }
        }
        if soft_note_fired {
            self.emit_compaction_note(
                session_key,
                channel,
                chat_id,
                CompactReason::AutoSoft,
                &compaction_soft_note_text(signal, soft, trig.window_source),
            )
            .await;
        }
        // 失败退避期：本轮静默跳过（有界自释放——到期自动恢复尝试；
        // 提前解除走成功臂/呼吸臂/force 成功）。
        if backoff_active {
            info!(
                "[AgentLoop] summarize skipped for {}: compaction failure backoff active",
                session_key
            );
            return;
        }
        if !will_summarize {
            return;
        }

        let summarize_key = format!("main:{}", session_key);
        {
            let mut map = self.summarizing.lock();
            if map.len() > SESSION_STATE_MAX_ENTRIES {
                map.clear();
            }
            if map.contains_key(&summarize_key) {
                return;
            }
            map.insert(summarize_key.clone(), true);
        }
        // RAII 摘除（BUG-20261113-170）：替代原函数尾显式 remove——panic/
        // 取消路径不再滞留旗标。guard 活到函数尾，成功/失败路径时序与
        // 旧实现逐点等价（PostCompact hook 之后摘除）。
        let _summarizing_slot = SummarizingSlotGuard {
            registry: self.summarizing.clone(),
            session_key: summarize_key.clone(),
        };

        // 压缩进行中徽标（2026-11-09 压缩提示徽标化）：拿到 summarizing 槽后
        // 每次尝试必发、**不落盘**（note_kind="compaction_start" → 前端渲染
        // 为带流动竖条的进行中徽标，完成注记或最终回复到场时移除）。旧的
        // summarize 档落盘注记（「正在折叠…」中间态）与此前的英文回执由此
        // 取代——历史里持久化的只有完成结果（见下方成功臂）。
        // 计时起点 = 徽标发出（用户看到「开始」的时刻）；成功臂把
        // `compact_started.elapsed()` 写进完成注记（耗时永久可查）。
        let compact_started = std::time::Instant::now();
        // 刷新恢复登记（2026-11-09 方案 A）：与徽标帧同位登记（后端真相源，
        // 见 `CompactionInFlight`）。摘除点刻意提前到摘要执行结束处（下方
        // drop）——采用/回执是快段，先摘再发 ✓ 保证回执到场时后端已非
        // running（30s 轮询不会在 ✓ 后复活徽标）。
        let _in_flight = self.register_compaction_in_flight(session_key, COMPACT_IN_PROGRESS_NOTE);
        self.send_note_badge_frame(
            channel,
            chat_id,
            session_key,
            "compaction_start",
            COMPACT_IN_PROGRESS_NOTE,
            None,
        )
        .await;

        // New boundary already computed above (token budget, or the
        // legacy K_TARGET count fallback): cover everything except the
        // budgeted verbatim tail kept for continuity. new_c > c is guaranteed
        // by the will_summarize check above, so we always advance and never
        // re-summarize the same prefix; tool_safe_boundary already backed the
        // boundary off any mid tool_call/result pair.

        let provider = self.provider.read().clone();
        let model = self.active_model.read().clone();
        let observer_mgr = self.observer_manager.clone();

        // 方言 PreCompact（观察型，三段化扩展）：exit 2 不阻止压缩
        // （稳定性机制）。先 clone Arc 再 await（不持锁跨 await）。
        let bridge_pre = self.cc_bridge.read().as_ref().cloned();
        if let Some(bridge) = bridge_pre {
            bridge
                .run_compact_hooks(CompactReason::AutoSummarize.hook_kind(), "pre", session_key)
                .await;
        }

        // 循环策略槽（WASM 样板工程）：摘要执行开放（盘点 #18）。
        // Builtin = 内置 provider 摘要链（增量 UPDATE 折叠 + 定期全前缀重摘，
        // 全量先估后发 + 逐级降级，见 `summarize_prefix_owned`）；Summary =
        // 采用组件文本
        // （宿主照跑无进展守卫 / covers 推进 / 通知 / hooks 全套）；
        // Skip = 同内置「无可摘要内容」路径（loud warn + covers 不推进）。
        // F3 grounding 节奏：增量链每 [`COMPACT_GROUNDING_EVERY_ADOPTIONS`]
        // 次采纳后下一次先走全前缀校准（可行域外/级联仍超限则降级为增量，
        // 见 `summarize_prefix_owned`；现有摘要非空时才有增量/grounding
        // 之分；首次折叠 existing 为空天然是全前缀）。
        let grounding_now = self
            .compact_state
            .lock()
            .get(session_key)
            .is_some_and(|st| st.since_grounding >= COMPACT_GROUNDING_EVERY_ADOPTIONS);
        let (summary, fail_reason): (Option<SummarizeOutcome>, Option<String>) = {
            use crate::r#loop::policy::{CompactExecInput, CompactExecVerdict};
            let exec_input = CompactExecInput {
                session_key,
                prefix: &history[..new_c],
                existing_summary,
                window: context_window,
                model: &model,
            };
            let slot = self.compact_policy.read().clone();
            match slot.generate_summary(&exec_input).await {
                // 组件摘要按全前缀重推导对待（= grounding 语义，采纳后归零）。
                // consumed = new_c 全量语义（tool_safe 复核幂等）。
                CompactExecVerdict::Summary(text) => (
                    Some(SummarizeOutcome {
                        summary: text,
                        consumed: new_c,
                        grounded: true,
                    }),
                    None,
                ),
                CompactExecVerdict::Skip => (None, None),
                CompactExecVerdict::Builtin => {
                    // Fold the prefix history[..new_c] into the summary, merged
                    // with the existing summary (which already covers
                    // history[..c])。增量轮只摘新增段 history[c..new_c]、
                    // 首次折叠/grounding 轮全前缀重摘（no "keep last N" —
                    // that would leave a gap between the summary and the
                    // verbatim tail）。existing_summary 非空时走 UPDATE
                    // 迭代修订指令（见 build_summary_instruction）。
                    let prefix_refs: Vec<&crate::types::ConversationTurn> =
                        history[..new_c].iter().collect();
                    // 先估后发 + 逐级降级：summarize_prefix_owned 内部按
                    // 「估算 ≤ 窗口 → 单请求全量 / ≤ 2×窗口 → 级联 / 更大 →
                    // 不发」分带，全量走不通时降级（grounding 轮 → 增量折叠；
                    // 首次折叠 → 降级梯裁到预算逐档收缩）。只有**按估算装
                    // 得下**的请求才在非「上下文超限」类失败（超时/网络等，
                    // 内层重试后）时原文本上抛；按估算装不下或上游实判超限
                    // 之后的任何失败都一路降级到梯（规则 R）。链级墙钟
                    // deadline 已退役（旧 180s 上界会把恒思考模型的长摘要
                    // 误杀——per-call 内层界 AUX_SUMMARY_TIMEOUT 足够，降级
                    // 梯另有同额墙钟预算）。
                    match summarize_prefix_owned(
                        &prefix_refs,
                        existing_summary,
                        new_c.saturating_sub(c),
                        context_window,
                        self.current_summarizer_prefix_reuse(),
                        grounding_now,
                        provider.as_ref(),
                        &model,
                        session_key,
                        observer_mgr,
                    )
                    .await
                    {
                        Ok(out) => (out, None),
                        Err(reason) => {
                            warn!(
                                "[AgentLoop] compaction failed for {}: {} (after in-call retry); keeping full history",
                                session_key,
                                truncate_reason_for_note(&reason)
                            );
                            (None, Some(reason))
                        }
                    }
                }
            }
        };

        // 采纳计数语义（仅成功采纳臂消费，下方 success 分支）：产物自报
        // `grounded`——全前缀重摘（含组件摘要/首次折叠/级联/裁到预算全量）
        // 归零，增量折叠（含 grounding 轮降级）+1；失败/弃用不碰计数器。

        // 摘要执行结束（最慢段完成）——登记先摘再进采用/回执快段（race-free
        // 语义，见上方登记处注释）。
        drop(_in_flight);

        if let Some(out) = summary {
            // 产物是否全前缀重摘（采纳计数用；`out.summary` 下方被移走，
            // Copy 字段先绑定）。
            let grounded = out.grounded;
            // ① 摘要产物自报实际消费边界（增量路径：consumed = 最后一个
            // valid 轮 + 1——尾随超限轮留观；全量路径 consumed = new_c）。
            // 统一公式复核 tool 边界（幂等：全量路径 consumed = new_c 原值
            // → new_c_eff = new_c，行为不变）。
            let new_c_eff = tool_safe_boundary(&history, out.consumed);
            // 无进展守卫——采用前用同轴估算比较
            // 压缩前后：基线 = 被折叠前的上下文（旧摘要 + 现尾巴），省幅不足
            // 基线 5% 视为无进展 → 弃用（covers 不推进——用有损摘要换零空间
            // 是纯亏损，且历史原文比同尺寸摘要信息量大）。基线刻意不用混合
            // `signal`：provider 实报含 system+tools 常量开销而 projected 不
            // 含，saved 会被开销抬高——开销 ≥ 5%×signal 时零进展摘要照样过闸
            // （守卫被架空；复查根修）。触发判定继续用 signal
            // （偏早触发是安全侧），守卫只认同轴省幅。弃用后下轮同 tail
            // 重新触发（F5 短路闸拦「增量太小」形态），每次触发至多一次
            // 调用、徽标限频单发——不设退避（模型能响应，只是质量不行；
            // 退避是给上游故障的，2026-12-23 减法手术语义）。
            let est_before =
                crate::session::estimate_tokens(existing_summary).saturating_add(tail_tokens);
            let projected = crate::session::estimate_tokens(&out.summary)
                .saturating_add(estimate_tokens_for_turns_projected(&history[new_c_eff..]));
            let saved = est_before.saturating_sub(projected);
            let min_save = est_before * COMPACT_NO_PROGRESS_RATIO / 100;
            if saved < min_save {
                warn!(
                    "[AgentLoop] compaction no progress for {}: est_before={est_before} projected={} (saved {saved} < {min_save}); discarding summary, full history kept",
                    session_key, projected
                );
                // 无进展弃用回执（2026-11-09 徽标化）：仅实时不落盘——弃用是
                // 重试途中的波折（covers 不推进，重载后世界状态与压缩前一致，
                // 历史零痕迹）；限频防重试风暴刷屏（与成功完成注记同档位闸，
                // 先到先得）。
                if self.compaction_note_gate(session_key, CompactReason::AutoSummarize.note_tag()) {
                    self.send_note_badge_frame(
                        channel,
                        chat_id,
                        session_key,
                        "compaction",
                        COMPACT_DISCARDED_NOTE,
                        None,
                    )
                    .await;
                }
            } else {
                // B3 压缩工件化（与 force 采纳点同款）：被覆盖段 [c..new_c_eff]
                // 的工具结果原文存档 + 摘要尾部追加回查节。无进展守卫在
                // 上方已用纯摘要估算判定——节在守卫之后追加，不参与省幅
                // 对账（节体 ~3 行，且 best-effort 缺席不破坏对账语义）。
                let archive_section =
                    self.archive_newly_covered(&history, c, new_c_eff, session_key);
                let adopted_text = match archive_section {
                    Some(section) => format!("{}\n\n{section}", out.summary),
                    None => out.summary,
                };
                instance.set_summary_cache(Some(crate::instance::SummaryCache {
                    covers_up_to: new_c_eff,
                    text: adopted_text,
                }));
                // 成功采用即清失败退避（2026-12-23 减法手术：旧 failures/
                // no_progress/last_summary_tokens/救援轴记账全部退役——
                // 压缩在干活 = 上游可用，退避无理由保留）。同时作废
                // provider 实报信号——它描述的是压缩前整请求（含已折叠前缀），
                // 压缩后即过时：混合触发与 context_status 的 max(估算,实报)
                // 会拿旧实报把 used 顶回压缩前水平（E2E 实测：
                // covers=6/est=181 而徽标 pct=100）。置 None = 纯估算回落
                // （invalidate_provider_anchor 单点语义），下一条
                // 消息的真实请求实报会重新注入。
                if let Some(st) = self.compact_state.lock().get_mut(session_key) {
                    st.backoff_until = None;
                    // F3 grounding 节奏：全前缀重摘采纳后归零；增量臂 +1
                    //（grounding 轮降级成增量 = 没校准成，照常 +1）。
                    st.since_grounding = if grounded {
                        0
                    } else {
                        st.since_grounding.saturating_add(1)
                    };
                }
                self.invalidate_provider_anchor(session_key);
                // auto 压缩成功采用计入会话统计。
                self.bump_session_stats(
                    session_key,
                    crate::session_stats::StatCounter::Compactions,
                );
                // 完成注记（2026-11-09 压缩提示徽标化）：结果导向短句，落盘
                // + 实时同闸限频——历史里这条是「本轮自动压缩发生了」的唯一
                // 持久痕迹（折叠小徽标，前端同时以此替换进行中动画徽标）。
                let covered = new_c_eff.saturating_sub(c);
                let kept = history.len().saturating_sub(new_c_eff);
                self.emit_compaction_note(
                    session_key,
                    channel,
                    chat_id,
                    CompactReason::AutoSummarize,
                    &compaction_outcome_text(covered, kept, compact_started.elapsed()),
                )
                .await;
            }
        } else {
            // 摘要静默失败修复：失败（或无可摘要内容）时绝不推进
            // covers —— 否则被折叠的上下文会静默丢失。Loud warn，不静默。
            // 失败原因带进日志；用户注记同带（见下方失败回执）。
            match fail_reason.as_deref() {
                Some(reason) => warn!(
                    "[AgentLoop] auto-summarization failed for {}: {} (after in-call retry); keeping full history, covers_up_to unchanged",
                    session_key,
                    truncate_reason_for_note(reason)
                ),
                None => warn!(
                    "[AgentLoop] auto-summarization produced no summary for {} (no valid content); keeping full history, covers_up_to unchanged",
                    session_key
                ),
            }
            // 失败退避置位（2026-12-23 减法手术）：真 LLM 失败（fail_reason
            // 在场——内层 with_one_retry/升档/降级已尽力）→ 本会话自动压缩
            // 退避 [`COMPACT_FAILURE_BACKOFF_SECS`]。有界自释放替代旧救援
            // 计数 + 熔断三件套；成功臂/呼吸臂/force 成功提前清。Skip 判定
            // （fail_reason=None，策略槽主动跳过）不置退避。
            if fail_reason.is_some() {
                let mut states = self.compact_state.lock();
                if let Some(st) = states.get_mut(session_key) {
                    st.backoff_until = Some(
                        std::time::Instant::now()
                            + std::time::Duration::from_secs(COMPACT_FAILURE_BACKOFF_SECS),
                    );
                }
                warn!(
                    "[AgentLoop] compaction failure backoff armed for {}s; auto attempts paused until then",
                    COMPACT_FAILURE_BACKOFF_SECS
                );
            }
            // 失败回执（2026-11-09 徽标化）：仅实时不落盘（无事发生 = 历史
            // 零痕迹），限频防重试风暴刷屏（同弃用回执闸）。注记带原因链
            // （用户要求：放弃必须说清是「失败 + 重试仍失败」才放弃的）。
            if self.compaction_note_gate(session_key, CompactReason::AutoSummarize.note_tag()) {
                let note_text = fail_reason
                    .as_deref()
                    .map(compaction_failed_note_with_reason)
                    .unwrap_or_else(|| COMPACT_FAILED_NOTE.to_string());
                self.send_note_badge_frame(
                    channel,
                    chat_id,
                    session_key,
                    "compaction",
                    &note_text,
                    None,
                )
                .await;
            }
        }

        // 方言 PostCompact（观察型）：压缩尝试结束（成败皆触发）。
        let bridge_post = self.cc_bridge.read().as_ref().cloned();
        if let Some(bridge) = bridge_post {
            bridge
                .run_compact_hooks(
                    CompactReason::AutoSummarize.hook_kind(),
                    "post",
                    session_key,
                )
                .await;
        }
        // summarizing 旗标摘除由 `_summarizing_slot` guard Drop 承担
        // （BUG-20261113-170；原显式 remove 块已删）。
    }

    /// （口径补全 + B2 实报锚定）：记录最近一次
    /// provider 实报的整请求完整输入 token（prompt + cache_creation +
    /// cache_read，`usage_full_input` 统一定义）及锚点时刻的历史长度，
    /// 供 [`Self::maybe_update_summary`] 的混合触发信号与
    /// [`Self::session_context_status`] 的观测口径使用（
    /// [`compact_signal_components`] 单一真相源）。每次 LLM 响应后调用
    /// （run_loop 器官 5 之后）——note 点在该轮 assistant turn 追加之前，
    /// `at_len = history.len()` 恰为请求构建时长度；tokens 与 at_len 同点
    /// 写入，作废走 [`Self::invalidate_provider_anchor`] 单点。无 usage 的
    /// 调用方不调 = 信号保持 None = 纯估算回落。
    pub(crate) fn note_compaction_provider_signal(
        &self,
        session_key: &str,
        total_input: u64,
        at_len: usize,
    ) {
        // 零实报不算实报：usage 结构在场但全输入为 0（流式 lane 未解析到
        // input、畸形上游等）写锚会把 used 塌缩成纯增量估算（实测 glm@中继
        // 全链 used 54 vs 真实 2.3 万）——与「无 usage lane 不调」同语义，
        // 保持 None 纯估算回落。真实请求不存在 0 整输入（恒含 system+user）。
        if total_input == 0 {
            return;
        }
        let mut states = self.compact_state.lock();
        if states.len() > SESSION_STATE_MAX_ENTRIES {
            states.clear();
        }
        let st = states.entry(session_key.to_string()).or_default();
        st.last_provider_prompt_tokens = Some(total_input);
        st.last_provider_prompt_at_len = Some(at_len);
    }

    /// （实报锚定）作废 provider 锚点（tokens + at_len 同置 None）。
    /// 锚点描述的是某一时刻的整请求，其状态被替换后即失真：压缩成功采用
    /// （auto / force——实报含已折叠前缀）、rewind 截断、clear 清空四个
    /// 时点都必须作废，回落纯估算；下一条消息的真实请求实报重新注入。
    /// 单点实现——四处调用点共享同一语义，不各写一遍字段清单。
    pub(crate) fn invalidate_provider_anchor(&self, session_key: &str) {
        if let Some(st) = self.compact_state.lock().get_mut(session_key) {
            st.last_provider_prompt_tokens = None;
            st.last_provider_prompt_at_len = None;
        }
    }

    /// （2026-11-09 压缩提示徽标化）：自动压缩注记单点出口——落盘走
    /// chat_log（append_compaction_note，`note_kind="compaction"`，历史重载
    /// =折叠小徽标）+ 同内容实时徽标帧（web 通道按 note_kind 映射
    /// role="system"，不触发回合完成语义）。限频：同会话同档位
    /// [`COMPACT_NOTE_RATELIMIT_MS`] 内不重复（落盘与实时同闸，两视图恒
    /// 一致）。锁内判定+记账、锁外落盘——不得在已持 compact_state 锁的
    /// 调用栈里调（parking_lot 不可重入）。
    pub(crate) async fn emit_compaction_note(
        &self,
        session_key: &str,
        channel: &str,
        chat_id: &str,
        reason: CompactReason,
        content: &str,
    ) {
        if self.compaction_note_gate(session_key, reason.note_tag()) {
            self.persist_and_send_compaction_note(session_key, channel, chat_id, content)
                .await;
        }
    }

    /// 注记限频闸（锁内判定+记账）：emit 与仅实时回执共用的单一决策点。
    /// 返回是否放行；放行即记账。
    fn compaction_note_gate(&self, session_key: &str, tag: &'static str) -> bool {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or_default();
        let mut states = self.compact_state.lock();
        if states.len() > SESSION_STATE_MAX_ENTRIES {
            states.clear();
        }
        let st = states.entry(session_key.to_string()).or_default();
        let ok = compaction_note_allowed(st.last_auto_note, tag, now_ms);
        if ok {
            st.last_auto_note = Some((tag, now_ms));
        }
        ok
    }

    /// 落盘 + 实时徽标帧（无闸；一次性注记与限频放行后的共用出口）。
    async fn persist_and_send_compaction_note(
        &self,
        session_key: &str,
        channel: &str,
        chat_id: &str,
        content: &str,
    ) {
        crate::chat_log::append_compaction_note(session_key, content);
        // 完成注记已落盘（system 行占行号锚）→ Some(true)（行号锚漂移根修）。
        self.send_note_badge_frame(
            channel,
            chat_id,
            session_key,
            "compaction",
            content,
            Some(true),
        )
        .await;
    }

    /// 实时系统徽标帧（2026-11-09 压缩注记首用，2026-11-20 更名泛化——
    /// 插话注入注记同源共用）：`receipt=true` + note_kind——web 通道
    /// 映射 role="system"（不触发前端回合完成语义）且帧带 note_kind 键
    /// （前端徽标渲染与 chat.sync 断线补拉同形态，切走切回不再变蓝字长文）。
    /// meta.session_key 传原始会话键——环记录键与帧 session_id 都从它推导
    /// （旧英文回执的 `main:{sk}` 变形键顺带修正）。内部通道不发（无徽标
    /// 渲染面）；其余通道按普通文本送达（IM 用户照旧看到压缩进展）。
    /// `occupies`：帧占行真相（行号锚漂移根修）——完成注记（落盘
    /// `append_compaction_note` system 行）传 `Some(true)`；开始/弃用/失败
    /// 徽标仅实时不落盘传 `None`（system 角色旧规则本就不占行，零/零对齐）。
    pub(crate) async fn send_note_badge_frame(
        &self,
        channel: &str,
        chat_id: &str,
        session_key: &str,
        note_kind: &str,
        content: &str,
        occupies: Option<bool>,
    ) {
        if is_internal_channel(channel) {
            return;
        }
        if let Some(ref tx) = self.outbound_tx {
            let outbound = nemesis_types::channel::OutboundMessage {
                channel: channel.to_string(),
                chat_id: chat_id.to_string(),
                content: content.to_string(),
                message_type: String::new(),
                meta: nemesis_types::channel::OutboundMeta {
                    model: None,
                    session_key: Some(session_key.to_string()),
                    source_node: None,
                    task_id: None,
                    sync_via: None,
                    note_kind: Some(note_kind.to_string()),
                    // 压缩过程注记 = 系统进度回执，非回合产物。
                    receipt: true,
                    occupies,
                },
            };
            let _ = tx.send(outbound).await;
        }
    }

    /// `agents.defaults.compact_keep_recent_tokens`
    /// （默认 20000，对齐 pi keepRecentTokens；**0 = 回退旧按条数
    /// K_TARGET 路径**）。fresh-read（同 `current_summarizer_prefix_reuse`
    /// 模式——config.json 唯一依据，运行中改键下一轮生效）；standalone
    /// （无 config_path）→ 默认值。键路径与缺省值的统一定义在
    /// `nemesis_config::resolve_compact_keep_recent_tokens`（typed
    /// `AgentDefaults` 字段同源）。
    pub(crate) fn current_compact_keep_recent_tokens(&self) -> usize {
        // read_config_string 剥 BOM（裸读时记事本 BOM → parse 失败 → 静默
        // 落缺省值，BUG-20261103-334 同族）。
        let cfg = self
            .config_path
            .read()
            .clone()
            .and_then(|p| nemesis_utils::fsutil::read_config_string(&p).ok())
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        nemesis_config::resolve_compact_keep_recent_tokens(cfg.as_ref())
    }

    /// `agents.defaults.compact_boundary`（任务边界压缩，默认 off）。
    /// fresh-read（同 [`Self::current_compact_keep_recent_tokens`] 模式——
    /// config.json 唯一依据，运行中改键下一轮生效）；键路径与缺省值的
    /// 统一定义在 `nemesis_config::resolve_compact_boundary`（typed
    /// `AgentDefaults` 字段同源）。
    pub(crate) fn current_compact_boundary(&self) -> bool {
        let cfg = self
            .config_path
            .read()
            .clone()
            .and_then(|p| nemesis_utils::fsutil::read_config_string(&p).ok())
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        nemesis_config::resolve_compact_boundary(cfg.as_ref())
    }

    /// Force-compress by aggressively advancing the summary cache.
    ///
    /// Last-resort path used when the LLM reports a context error and the
    /// caller retries. Does NOT mutate history (history is append-only); it
    /// shrinks what `build_messages` emits by advancing `covers_up_to` and
    /// recomputing the summary over the larger covered prefix.
    ///
    /// Progressive: each call shrinks the verbatim tail further. The first call
    /// reduces the tail to [`SMALL_K_FORCE`] messages; if that still isn't
    /// enough (the caller will retry), the next call folds everything into the
    /// summary (tail → 0). Bounded by the caller's retry limit.
    pub async fn force_compression(&self, instance: &AgentInstance, session_key: &str) {
        self.force_compression_opts(instance, false, session_key)
            .await;
    }

    /// B3 压缩工件化：把本次采纳新覆盖段 `history[from..to]` 的工具结果
    /// 原文存档（per-call 文件 + index.md 追加索引），返回待追加到摘要
    /// 尾部的「目录指针 + 回查约定」节。
    ///
    /// Best-effort 语义：archive root 未注入（测试/裸装配）、session_key
    /// 为空、段内无工具结果、盘写全败——任一命中都返回 `None`，摘要原样
    /// 采纳（与 B3 之前行为逐字节一致）；存档从不阻塞压缩采纳本身。
    fn archive_newly_covered(
        &self,
        history: &[crate::types::ConversationTurn],
        from: usize,
        to: usize,
        session_key: &str,
    ) -> Option<String> {
        if session_key.is_empty() {
            return None;
        }
        let root = self.compaction_archive_root_path()?;
        let from = from.min(history.len());
        let to = to.min(history.len()).max(from);
        let segment: Vec<&crate::types::ConversationTurn> = history[from..to].iter().collect();
        // 无工具结果的段没有可搬家的原文——不出节（user/assistant 原文
        // 已在 chat_log 无损落盘，档案只补工具结果这块结构化缺口）。
        if segment.iter().all(|t| t.role != "tool") {
            return None;
        }
        let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S%3f").to_string();
        let outcome =
            crate::compaction_archive::archive_segment(&root, session_key, &stamp, &segment, from);
        crate::compaction_archive::render_archive_section(&outcome)
    }

    /// `force_compression` 的参数化形态——`prefer_small=true` 时手动
    /// 入口（`/compact`）优先用 `agents.small_model` 跑摘要；自动压缩
    /// 路径维持 `false`（主模型，质量敏感不降档）。
    ///
    /// `session_key`：会话统计的压缩成功计数归属（成功采用时 bump）。
    ///
    /// 返回 `true` = 已发起摘要生成尝试；`false` = 无可推进内容（未触达 LLM）。
    pub async fn force_compression_opts(
        &self,
        instance: &AgentInstance,
        prefer_small: bool,
        session_key: &str,
    ) -> bool {
        let history = instance.get_history();
        let cache = instance.get_summary_cache();
        let current_c = cache
            .as_ref()
            .map(|c| c.covers_up_to)
            .filter(|&c| c >= 1)
            .unwrap_or(0)
            .min(history.len());
        let existing_summary = cache.as_ref().map(|c| c.text.as_str()).unwrap_or("");

        // Shrink the verbatim tail: to SMALL_K_FORCE if it's still large,
        // otherwise cover everything (tail → 0) as the final resort.
        let current_tail_len = history.len().saturating_sub(current_c);
        let raw_c = if current_tail_len > SMALL_K_FORCE {
            history.len() - SMALL_K_FORCE
        } else {
            history.len()
        };
        // Keep tool_call/result pairs intact in the tail (don't let the boundary
        // drop an orphan result that the summary can't capture).
        let new_c = tool_safe_boundary(&history, raw_c);
        // user-first 约束已上移到投影层（2026-12-11 层解耦重构，与
        // maybe_update_summary 同批）：摘要独立 user turn 保证应急链重试
        // 请求同样 user 开头，折叠边界无需回退到最近 user 轮——此处曾有
        // 的钳制（含空尾豁免）是死区几何的另一臂（BUG-20261211-023），
        // 已删除。tool_safe_boundary 保留。
        // Must advance and have a non-empty prefix to summarize.
        // 返回值区分两臂（真模型验证发现）：false = 无可推进内容
        // （tail 已到 SMALL_K_FORCE 或 tool_safe_boundary 无法再前移），
        // true = 已进入摘要生成尝试。调用方（compact_session）据此把
        // 「无需压缩」与「摘要失败」分开上报，不再统一误报 LLM 失败。
        if new_c <= current_c || new_c == 0 {
            return false;
        }
        // BUG-20261213-048：全量路径前缀无可摘要轮（边界只推到 system
        // turn）= 未触达 LLM，按「未尝试」上报，不再误报摘要生成失败。
        let takes_full_path = existing_summary.is_empty() || {
            self.compact_state
                .lock()
                .get(session_key)
                .is_some_and(|st| st.since_grounding >= COMPACT_GROUNDING_EVERY_ADOPTIONS)
        };
        if takes_full_path
            && !prefix_has_summarizable_turn(
                &history,
                new_c,
                self.current_context_window()
                    .unwrap_or_else(|| instance.context_window()),
            )
        {
            return false;
        }

        let (provider, model) = self.resolve_summary_provider(prefer_small);
        let observer_mgr = self.observer_manager.clone();

        // F3 grounding 节奏（与 maybe_update_summary 同源语义）：达阈值
        // 强制全前缀校准；existing 为空 = 首次折叠，天然全前缀。
        let grounding_now = self
            .compact_state
            .lock()
            .get(session_key)
            .is_some_and(|st| st.since_grounding >= COMPACT_GROUNDING_EVERY_ADOPTIONS);

        // Fold the prefix history[..new_c] into the summary, merged with the
        // existing summary (which covers history[..current_c]).
        // /：同自动路径——UPDATE 迭代指令。
        // 先估后发 + 逐级降级（同 auto 路径，见 `summarize_prefix_owned`）；
        // 链级墙钟 deadline 已退役。
        let prefix_refs: Vec<&crate::types::ConversationTurn> = history[..new_c].iter().collect();
        let summary = summarize_prefix_owned(
            &prefix_refs,
            existing_summary,
            new_c.saturating_sub(current_c),
            // per-model context_window when declared (same preference
            // order as the threshold computation above).
            self.current_context_window()
                .unwrap_or_else(|| instance.context_window()),
            // per-model prefix-reuse switch (false → old bare shape).
            self.current_summarizer_prefix_reuse(),
            grounding_now,
            provider.as_ref(),
            &model,
            session_key,
            observer_mgr,
        )
        .await;

        if let Ok(Some(out)) = summary {
            // ① 消费边界统一复核（同 maybe_update_summary——全量路径
            // consumed = new_c 原值，幂等行为不变）。
            let grounded = out.grounded;
            let new_c_eff = tool_safe_boundary(&history, out.consumed);
            // B3 压缩工件化：被覆盖段 [current_c..new_c_eff] 的工具结果
            // 原文存档（best-effort），摘要尾部追加「目录指针 + 回查约定」
            // 节——压缩从「丢失」改「搬家」。存档失败/段内无工具结果 =
            // 节缺席，摘要文本原样采纳（行为与 B3 之前逐字节一致）。
            let archive_section =
                self.archive_newly_covered(&history, current_c, new_c_eff, session_key);
            let adopted_text = match archive_section {
                Some(section) => format!("{}\n\n{section}", out.summary),
                None => out.summary,
            };
            instance.set_summary_cache(Some(crate::instance::SummaryCache {
                covers_up_to: new_c_eff,
                text: adopted_text,
            }));
            // F3 采纳计数：全前缀重摘归零，增量 +1（与 auto 路径同源语义，
            // 产物自报 `grounded`——校准轮降级成增量照常 +1；组件摘要不在
            // force 路径射程内）。
            {
                let mut states = self.compact_state.lock();
                if let Some(st) = states.get_mut(session_key) {
                    st.since_grounding = if grounded {
                        0
                    } else {
                        st.since_grounding.saturating_add(1)
                    };
                }
            }
            // 压缩成功采用计入会话统计（force 路径 = 手动 /compact +
            // 上下文错误环内压缩；auto 路径的成功采用在 maybe_update_summary）。
            self.bump_session_stats(session_key, crate::session_stats::StatCounter::Compactions);
            // 修复⑤：作废 provider 实报信号——与 auto 路径同款（实报描述
            // 压缩前整请求，压缩后对新状态失真；置 None 回落纯估算）。
            self.invalidate_provider_anchor(session_key);
            // ③（2026-12-23 减法手术）：force 成功后清自动压缩的失败退避。
            // 手动 /compact 成功兑现「手动可解」——退避作废，下一轮信号触发
            // 即恢复自动压缩。溢出应急链（context_length_exceeded →
            // force_compression）同样受益：应急成功后 auto 不再被陈旧退避
            // 压住。无条目 = 无退避可清（get_mut 自然跳过）。
            {
                let mut states = self.compact_state.lock();
                if let Some(st) = states.get_mut(session_key) {
                    st.backoff_until = None;
                }
            }
            info!(
                "[AgentLoop] Force-compressed: covers_up_to {} -> {} (verbatim tail {} -> {} messages)",
                current_c,
                new_c_eff,
                current_tail_len,
                history.len() - new_c_eff
            );
        } else {
            // 摘要静默失败修复：force 路径同样绝不推进 covers。
            // 调用方的有界重试会放弃并向上报错（响亮失败优于静默失忆）。
            // 失败原因带进日志（内层重试已跑过——不是首发失败）。
            let reason_text = summary
                .as_ref()
                .err()
                .map(|r| truncate_reason_for_note(r))
                .unwrap_or_else(|| "no valid content".to_string());
            warn!(
                "[AgentLoop] force-compression failed (after in-call retry: {reason_text}); covers_up_to stays {}, the caller's bounded retry will surface the error",
                current_c
            );
        }
        true
    }

    // -----------------------------------------------------------------------
    // manual session maintenance (/compact /clear)
    // -----------------------------------------------------------------------

    /// 压缩进行中登记（2026-11-09 刷新恢复方案 A）：与 compaction_start
    /// 徽标帧发射点同位调用（自动路径 maybe_update_summary / 手动路径
    /// compact_session_noticed 两处）。返回 RAII guard，Drop 摘除。
    /// `started_at` = 本地时区 RFC3339 墙钟（与 web 协议帧时间戳同形）——
    /// 前端计时起点跨刷新连续（刷新时已压 40s → 恢复后显示 40 秒，不归零）。
    fn register_compaction_in_flight(
        &self,
        session_key: &str,
        label: &str,
    ) -> CompactionInFlightGuard {
        let entry = CompactionInFlight {
            label: label.to_string(),
            started_at: chrono::Local::now().to_rfc3339(),
        };
        self.compaction_in_flight
            .lock()
            .insert(session_key.to_string(), entry);
        CompactionInFlightGuard {
            registry: self.compaction_in_flight.clone(),
            session_key: session_key.to_string(),
        }
    }

    /// 手动压缩入口（带进行中徽标，2026-11-09 徽标化的手动路径对称面）：
    /// 先发 `compaction_start` 实时徽标帧（不落盘），再走 [`Self::compact_session`]。
    /// 手动 /compact 要走摘要 LLM（先估后发分带：估算可行走全量单请求，
    /// 装不下走级联/降级梯——见 summarize_prefix_owned 规则 R）可达分钟级——此前手动路径零进行中反馈，是
    /// 「busy 挂死」体感的根因（自动路径在 summarizing 槽后已有同款发射，
    /// 见 maybe_update_summary）。完成清扫由 finish_message 的 ✓/⚠ 回执
    /// （role=assistant）到场承担，与自动路径共用前端谓词。
    /// `channel`/`chat_id` = 发起方回执路由（slash 路径取 InboundMessage、
    /// WSAPI 路径取连接房间 id；测试传空串——出站槽缺席时静默跳过）。
    pub async fn compact_session_noticed(
        &self,
        session_key: &str,
        channel: &str,
        chat_id: &str,
    ) -> Result<String, String> {
        // 刷新恢复登记（2026-11-09 方案 A）：与徽标帧同位；compact_session
        // 全出口（成功/Err/panic）由 guard Drop 覆盖。✓ 回执由调用方
        // （finish_message / WSAPI handler）在本函数返回后发送——届时登记
        // 已清，30s 轮询不会在 ✓ 后复活徽标（与自动路径同 race-free 语义）。
        let _in_flight =
            self.register_compaction_in_flight(session_key, COMPACT_IN_PROGRESS_NOTE_MANUAL);
        self.send_note_badge_frame(
            channel,
            chat_id,
            session_key,
            "compaction_start",
            COMPACT_IN_PROGRESS_NOTE_MANUAL,
            None,
        )
        .await;
        let result = self.compact_session(session_key).await;
        drop(_in_flight);
        result
    }

    /// 手动 compaction 入口。取（从 store 重建的）instance，调
    /// `force_compression` 推进摘要覆盖，再把新摘要持久化回 store（顺序同
    /// 回合末：先 summary+covers 后 history，见回合末块注释）。
    ///
    /// 成功回执带覆盖数（摘要覆盖前 N 条，保留近 M 条）；摘要 LLM 失败时返回
    /// Err（covers 不推进—— 静默失忆修复的同一契约），历史保持不变。
    /// 无可推进内容（tail 已最简 / 边界无法前移）返回 Ok 诚实回执——
    /// 真模型验证发现此前该情形误报「LLM 调用失败」（根本没发起调用）。
    pub async fn compact_session(&self, session_key: &str) -> Result<String, String> {
        // 计时起点 = 入口（用户感知的压缩时长：/compact 到 ✓ 回执的真实间隔）；
        // 成功臂写进回执文本（2026-11-09 用户需求：耗时落盘永久可查）。
        let started = std::time::Instant::now();
        let instance = self.get_or_create_instance(session_key);
        let history_len = instance.get_history().len();
        if history_len == 0 {
            return Err("会话为空，无需压缩".to_string());
        }
        let before = instance
            .get_summary_cache()
            .map(|c| c.covers_up_to)
            .unwrap_or(0);

        // 方言 PreCompact（观察型）：手动压缩尝试开始。
        let bridge_pre = self.cc_bridge.read().as_ref().cloned();
        if let Some(bridge) = bridge_pre {
            bridge
                .run_compact_hooks(CompactReason::Manual.hook_kind(), "pre", session_key)
                .await;
        }

        // 手动 /compact 是 `agents.small_model` 的唯一消费点——摘要用小
        // 省钱；自动压缩路径（context_length_exceeded 等）维持主模型。
        let attempted = self
            .force_compression_opts(&instance, true, session_key)
            .await;

        // 方言 PostCompact（观察型）：压缩尝试结束（成败皆触发），与 auto 路径对称。
        let bridge_post = self.cc_bridge.read().as_ref().cloned();
        if let Some(bridge) = bridge_post {
            bridge
                .run_compact_hooks(CompactReason::Manual.hook_kind(), "post", session_key)
                .await;
        }

        let Some(cache) = instance
            .get_summary_cache()
            .filter(|c| c.covers_up_to > before && !c.text.is_empty())
        else {
            if !attempted {
                // 无可推进内容 = 健康态（tail 已最简），不是失败——诚实告知，
                // 不冒充「LLM 调用失败」（真模型验证发现的误报臂）。
                return Ok("✓ 无需压缩：会话历史已处于最简状态".to_string());
            }
            return Err("摘要生成失败（LLM 调用失败或无有效内容），历史保持不变".to_string());
        };

        // Persist: summary + covers BEFORE history（set_history 的
        // trim_to_limit 依赖 covers 判定哪些最旧消息可落盘丢弃，顺序错了会
        // 相互踩——同回合末持久化块的既有纪律）。
        if let Some(ref store) = self.session_store {
            store.get_or_create(session_key);
            store.set_summary(session_key, &cache.text);
            store.set_summary_covers_up_to(session_key, Some(cache.covers_up_to));
            let stored: Vec<crate::session::StoredMessage> = instance
                .get_history()
                .iter()
                .map(crate::session::StoredMessage::from)
                .collect();
            store.set_history(session_key, stored);
            if let Err(e) = store.save(session_key) {
                warn!(
                    "[AgentLoop] Failed to persist compacted session {}: {}",
                    session_key, e
                );
            }
        }

        let kept = history_len - cache.covers_up_to;
        info!(
            "[AgentLoop] Manual compact for {}: summary covers {} msgs, verbatim tail {} msgs",
            session_key, cache.covers_up_to, kept
        );
        Ok(format!(
            "✓ 已压缩：摘要覆盖前 {} 条，保留近 {} 条（耗时 {}）",
            cache.covers_up_to,
            kept,
            fmt_compact_elapsed(started.elapsed())
        ))
    }

    /// （devtool-upgrade）：会话级 context 占用快照（只读）。
    ///
    /// 口径与 `maybe_update_summary` 的压缩压力测量**同一公式**（B2 实报
    /// 锚定后同为 [`compact_signal_components`] 单一真相源）：`used` =
    /// 锚点在 ? 实报 + 锚后增量 : 尾部投影估算（legacy 无 at_len 保守
    /// max）。token 实报化动机：CJK 载荷纯估算低估 1.88 倍实测（58,179
    /// vs 实报 109,209），pct 会长期失真。`window` = 三级解析链（config
    /// `context_window` → 价目表 → 实例默认）给出的窗口。
    /// `trigger`/`trigger_source`/`pct_trigger`
    /// = 有效压缩点及其来源（`compact_context_tokens` 到点
    /// 即压 / 窗口×75%）。这样 Dashboard 显示的百分比就是「下一轮真实
    /// 占用」而不是另一套口径的近似值。
    ///
    /// 实例按回合从 store 重建（同 [`Self::compact_session`] 的读路径），
    /// 无驻留状态；store 未挂（standalone 简测）时按空历史计。
    pub fn session_context_status(&self, session_key: &str) -> serde_json::Value {
        let instance = self.get_or_create_instance(session_key);
        let history = instance.get_history();
        // 触发点/来源/压缩点百分比一并上报（加法式——既有 pct
        // 对窗口语义不变；前端徽标优先 pct_trigger =「距压缩还有多远」）。
        let trig = self.current_compact_trigger(instance.context_window());
        let window = trig.window;
        let cache = instance.get_summary_cache();
        let covers = cache
            .as_ref()
            .map(|c| c.covers_up_to)
            .filter(|&c| c >= 1)
            .unwrap_or(0)
            .min(history.len());
        // token 实报锚定：与判定面（maybe_update_summary signal）
        // 同公式单一真相源（compact_signal_components）——锚点在 = 实报 +
        // 锚后增量（anchor_tokens/delta_tokens 分量上报，anchor_state 三态
        // fresh/stale/absent 供前端叙事）；legacy (Some, None) 保守 max；
        // 无 usage lane / 新会话 / fork 新键自然回落纯估算。
        let estimated = estimate_tokens_for_turns_projected(&history[covers..]);
        let (used, anchor_tokens, delta_tokens, anchor_state) = {
            let states = self.compact_state.lock();
            let st = states.get(session_key);
            let (used, anchor_tokens, delta_tokens) =
                compact_signal_components(st, &history, estimated);
            // fresh = 锚点时刻 == 当前历史长度（自上轮实报后无新增轮次）；
            // stale = 有锚但存在未重锚的增量/缩短（含 legacy 无 at_len）；
            // absent = 无锚点（纯估算回落态）。
            let anchor_state = match st.map(|s| {
                (
                    s.last_provider_prompt_tokens.is_some(),
                    s.last_provider_prompt_at_len,
                )
            }) {
                Some((true, Some(at))) if at == history.len() => "fresh",
                Some((true, _)) => "stale",
                _ => "absent",
            };
            (used, anchor_tokens, delta_tokens, anchor_state)
        };
        // 兼容字段：裸存储实报值（锚点 tokens；None → 0）。
        let provider_reported = anchor_tokens.unwrap_or(0);
        // 展示轴与触发轴同源（effective）——边界压缩开启时徽标的
        // 「距压缩还有多远」按提前后的触发点算（off 时二者相同，值零变化；
        // trigger_source 继续描述触发点推导来源，语义不变）。
        let effective = turn_end_effective_trigger(self.current_compact_boundary(), trig.trigger);
        let pct_trigger = (used.saturating_mul(100))
            .checked_div(effective)
            .unwrap_or(0)
            .min(100);
        // （B4.5 构成分解 7 段化，2026-11-09 用户拍板：严格按注入机制拆分。
        // SKILL = 启动冻结 skills 段 + 每轮 merged snapshot 的技能目录 digest
        // （都是注入面；对话中按需读取的 SKILL.md 全文是普通历史消息，归
        // 对话段，不做归因近似）；MEMORY = 冻结 memory 段 + 用户画像段；
        // MCP = 工具 defs 按 `mcp_` 前缀单独计量（插件工具 `plugin.` 归工具
        // 段统一统计）。动态段在计量点稳态重渲染——与 build_messages_inner
        // 消费同一底层渲染函数（单一真相源），不复制实现。）
        // 锚点在（fresh/stale/legacy）= 比例投影：est 分量只定配比，绝对值
        // 全部按 used 实报切分——历史段有消息时恒 > 0，合计恒 == used
        // （history 段兜尾吸收整除舍入残差，逐项向下取整投影之和 ≤ used，
        // 减法不下溢）。absent = 各段原值估算回落（used 口径本就不含
        // tools 段，前端分开标注口径）。段值全部是估算（○）；used 本身
        // 锚点在时为实报（●）——前端 tooltip 分开标注口径。
        let est_system_full = history
            .first()
            .filter(|t| t.role == "system")
            .map(|t| crate::session::estimate_tokens(&t.content))
            .unwrap_or(0);
        // 冻结面：启动装配经 AgentConfig 注入的分段原文（agent_factory
        // build_system_prompt_with_sections 产出）。
        let (est_skills_frozen, est_memory_frozen) = self
            .config
            .system_prompt_split
            .as_ref()
            .map(|s| {
                (
                    crate::session::estimate_tokens(&s.skills),
                    crate::session::estimate_tokens(&s.memory),
                )
            })
            .unwrap_or((0, 0));
        // 系统提示词段 = system turn 全文 − 已单列的两个注入段（saturating：
        // 分段估算之和与全文存在分隔符级微小偏差，钳 0 无害——est 只定配比；
        // split 缺席（未接线构建路径）= 全文归系统提示词段）。
        let est_system = est_system_full.saturating_sub(est_skills_frozen + est_memory_frozen);
        // 动态面 1：每轮 merged snapshot 的技能目录 digest（loader + 技能
        // 在场才有；空 = 0）。
        let est_skills_digest = {
            let loader = self.skills_loader.read().clone();
            match loader {
                Some(l) => {
                    let infos = l.list_skills();
                    if infos.is_empty() {
                        0
                    } else {
                        let catalog = crate::skills_digest::catalog_from_skills_infos(&infos);
                        crate::session::estimate_tokens(&crate::skills_digest::digest_message(
                            &crate::skills_digest::render_skills_digest(&catalog),
                        ))
                    }
                }
                None => 0,
            }
        };
        // 动态面 2：用户画像段（mtime 门控缓存渲染，同一方法单一真相源；
        // 空 = 0）。
        let est_user_profile = {
            let section = self.user_profile_section_now();
            if section.is_empty() {
                0
            } else {
                crate::session::estimate_tokens(&section)
            }
        };
        let est_skill_total = est_skills_frozen + est_skills_digest;
        let est_memory = est_memory_frozen + est_user_profile;
        // 工具段拆 MCP：`mcp_` 前缀单独一组（惰性供给形态下 `mcp_call` 也带
        // 前缀，归属正确）。
        let (est_tools, est_mcp) = {
            let defs = self.build_tool_defs();
            let (mcp_defs, builtin_defs): (Vec<_>, Vec<_>) = defs
                .into_iter()
                .partition(|d| d.function.name.starts_with("mcp_"));
            let est_of = |ds: &[crate::types::ToolDefinition]| {
                crate::session::estimate_tokens(&serde_json::to_string(ds).unwrap_or_default())
            };
            (est_of(&builtin_defs), est_of(&mcp_defs))
        };
        let est_summary = cache
            .as_ref()
            .map(|c| crate::session::estimate_tokens(&c.text))
            .unwrap_or(0);
        // 尾部估算在 covers==0 时混入种子 system turn（切片含 history[0]），
        // 剔除避免 est 总量重复计 system（按全文剔除——拆分发生在全文之内）；
        // covers ≥ 1 时切片不含 system turn，原值即纯历史尾部。
        let est_history = if covers == 0 {
            estimated.saturating_sub(est_system_full)
        } else {
            estimated
        };
        let (system_seg, skill_seg, memory_seg, tools_seg, mcp_seg, summary_seg, history_seg) =
            if anchor_tokens.is_some() {
                let est_sum = est_system
                    + est_skill_total
                    + est_memory
                    + est_tools
                    + est_mcp
                    + est_summary
                    + est_history;
                if est_sum > 0 {
                    // est_sum > 0 已守卫（闭包捕获，规避 manual_checked_ops 误报）。
                    // saturating_mul：used 可达 provider 实报钳负饱和后的 u64
                    // 大量级，裸乘 debug panic（BUG-20261119-175）；饱和只把
                    // 比例压到理想值以下（钳制分子 ≤ 理想），七段合计仍 ≤ used，
                    // 尾段 used - Σratio 不会下溢。
                    let ratio = |part: usize| used.saturating_mul(part) / est_sum;
                    let sys = ratio(est_system);
                    let skl = ratio(est_skill_total);
                    let mem = ratio(est_memory);
                    let tls = ratio(est_tools);
                    let mcp = ratio(est_mcp);
                    let smr = ratio(est_summary);
                    (
                        sys,
                        skl,
                        mem,
                        tls,
                        mcp,
                        smr,
                        used - sys - skl - mem - tls - mcp - smr,
                    )
                } else {
                    (0, 0, 0, 0, 0, 0, used)
                }
            } else {
                (
                    est_system,
                    est_skill_total,
                    est_memory,
                    est_tools,
                    est_mcp,
                    est_summary,
                    // （BUG 修 2026-11-13，prompt_segment 同源锁暴露）：此处
                    // 必须用 est_history——内联 `estimated - est_system_full`
                    // 在 covers≥1 时对本就不含 system turn 的切片二次扣减
                    // system（摘要在场 + 无锚点形态下 history 段值少算一个
                    // system prompt 的量）。est_history 已按 covers 分臂正确
                    // 处理（锚点臂同款消费）。
                    est_history,
                )
            };
        // （2026-11-09 展示口径统一）absent 态的 used（信号口径）= 纯历史尾部
        // 估算，不含工具 defs——构成条却显示全部七段（工具 defs 每轮都占窗口），
        // free/pct 若仍按 used 推，标签与条互相矛盾（条 ~3% vs 标签 0%——
        // 2026-11-09 用户实测「明显有内容却是 0%」）且条加总超窗。展示面
        // （pct/free）统一按全段合计：锚点态合计恒 == used（值零变化），absent
        // 态合计 = est 各段原值和。used_tokens 字段保持信号口径不动（观测透明）。
        let display_used = if anchor_tokens.is_some() {
            used
        } else {
            system_seg + skill_seg + memory_seg + tools_seg + mcp_seg + summary_seg + history_seg
        };
        // ceil：有任何占用至少显示 1%——整数地板会把 8.4k/922k=0.9% 显示成 0%。
        let pct = if display_used == 0 {
            0
        } else {
            (display_used.saturating_mul(100)).div_ceil(window).min(100)
        };
        let free_seg = window.saturating_sub(display_used);
        // 压缩进行中登记投影（2026-11-09 刷新恢复方案 A）：前端 refreshUsage
        // 同步——running 且本地无徽标 → 按服务端原钟物化徽标（计时跨刷新
        // 连续）；not running 且本地有 → 摘除（完成回执可能在断连窗口错过，
        // 30s 轮询兜底）。
        let in_flight = self.compaction_in_flight.lock().get(session_key).cloned();
        let json = serde_json::json!({
            "session_key": session_key,
            "used_tokens": used,
            // 观测透明：实报混合后的两个分量（前端可暂不消费，调试/口径
            // 回查用）。
            "estimated_tokens": estimated,
            "provider_reported_tokens": provider_reported,
            // （实报锚定）：锚点分量 + 三态——anchor_tokens= 实报锚点
            // 值（null=无锚）、delta_tokens= 锚后新增轮次的当前估算、
            // anchor_state: fresh（锚点新鲜，at_len==len）/ stale（有锚但
            // 有未重锚增量）/ absent（纯估算回落）。前端叙事：●实报锚定 /
            // ◐增量在途 / ○估算。
            "anchor_tokens": anchor_tokens,
            "delta_tokens": delta_tokens,
            "anchor_state": anchor_state,
            "window": window,
            "pct": pct,
            "trigger": effective,
            "trigger_source": trig.source,
            // 窗口来源（config/catalog/instance/fallback-128k）——前端
            // 徽标可据此标注窗口口径。
            "window_source": trig.window_source,
            "pct_trigger": pct_trigger,
            "history_len": history.len(),
            "covers_up_to": covers,
            "summarized": cache.is_some(),
            // （B4.5 构成分解，设计定稿 §7.2 + 7 段化拍板）：七段构成（tok）。
            // 锚点在时比例投影、合计 = used（history 段兜尾舍入残差，有消息
            // 恒 > 0）；free = 窗口剩余。前端构成条按段宽度细分窗口刻度，
            // tooltip 逐段展示绝对值（~ 估算口径标注）。
            "breakdown": {
                "system": system_seg,
                "tools": tools_seg,
                "mcp": mcp_seg,
                "skill": skill_seg,
                "memory": memory_seg,
                "summary": summary_seg,
                "history": history_seg,
                "free": free_seg,
            },
            // （集群无人值守硬化；口径补全）：会话累计
            // token（口径 = 完整输入（prompt + cache_creation + cache_read）
            // + output，与 session_token_budget 同源）。预算关闭时也可观测
            // ——账目缺失路径从底账种入，与预算闸独立。
            "session_tokens_used": self.session_tokens_used(session_key),
            // 压缩进行中（2026-11-09 刷新恢复方案 A）：running=false 时
            // 后两字段为 null——前端三字段同读。
            "compaction_running": in_flight.is_some(),
            "compaction_started_at": in_flight.as_ref().map(|e| e.started_at.clone()),
            "compaction_label": in_flight.map(|e| e.label),
        });
        json
    }

    // （提示词内容可视化 2026-11-13）：七段之一的**全文分解**。与
    // session_context_status 共享同一底层取数/渲染路径（单一真相源）——
    // 本函数只是那些渲染函数返回值的原文回传，不复刻渲染逻辑。段
    // tokens 为估算口径，公式与 meter 估算分量逐段一致（tools/mcp 取
    // 紧凑序列化、history 取 model_facing 投影、其余取原文估算）——
    // 唯 system 段有意口径分离：meter 的 system 值 = 全文 − 冻结
    // SKILL/MEMORY（两段单列计量），查看器回传全文并注记归属。
    // parts 是通用分解槽：skill/memory 天然两截（冻结+动态）、history
    // 每轮一条（模型实际看到的 model_facing 原文 + tool_calls/图片
    // 引用旁注）、tools/mcp 恒一条（空表也回传 "[]"——tokens 与 meter
    // 的空注册基线对齐）、其余单条。
    pub fn session_prompt_segment(
        &self,
        session_key: &str,
        segment_key: &str,
    ) -> Result<serde_json::Value, String> {
        const SEGMENTS: [&str; 7] = [
            "system", "skill", "memory", "tools", "mcp", "summary", "history",
        ];
        if !SEGMENTS.contains(&segment_key) {
            return Err(format!(
                "unknown segment {segment_key:?} (expected one of: {})",
                SEGMENTS.join("/")
            ));
        }
        let est = |s: &str| crate::session::estimate_tokens(s);
        let seg_part =
            |label: &str, kind: &str, content: &str, tokens: usize| -> serde_json::Value {
                serde_json::json!({
                    "label": label,
                    "kind": kind,
                    "tokens": tokens,
                    "content": content,
                })
            };
        let instance = self.get_or_create_instance(session_key);
        let history = instance.get_history();
        let cache = instance.get_summary_cache();
        let split = self.config.system_prompt_split.as_ref();
        let (title, parts) = match segment_key {
            "system" => {
                // system turn 全文（meter 单列计量的冻结 SKILL/MEMORY 注入面
                // 仍在其内——label 注记口径，配比归属看另外两段）。
                let content = history
                    .first()
                    .filter(|t| t.role == "system")
                    .map(|t| t.content.clone())
                    .unwrap_or_default();
                let parts = if content.is_empty() {
                    Vec::new()
                } else {
                    vec![seg_part(
                        "全文（meter 单列的 SKILL/MEMORY 冻结注入面包含在内）",
                        "markdown",
                        &content,
                        est(&content),
                    )]
                };
                ("系统提示词", parts)
            }
            "skill" => {
                let mut parts = Vec::new();
                if let Some(s) = split.filter(|s| !s.skills.is_empty()) {
                    parts.push(seg_part(
                        "启动冻结 skills 段",
                        "markdown",
                        &s.skills,
                        est(&s.skills),
                    ));
                }
                let loader = self.skills_loader.read().clone();
                if let Some(l) = loader {
                    let infos = l.list_skills();
                    if !infos.is_empty() {
                        let catalog = crate::skills_digest::catalog_from_skills_infos(&infos);
                        let text = crate::skills_digest::digest_message(
                            &crate::skills_digest::render_skills_digest(&catalog),
                        );
                        parts.push(seg_part(
                            "技能目录 digest（每轮注入）",
                            "markdown",
                            &text,
                            est(&text),
                        ));
                    }
                }
                ("SKILL", parts)
            }
            "memory" => {
                let mut parts = Vec::new();
                if let Some(s) = split.filter(|s| !s.memory.is_empty()) {
                    parts.push(seg_part(
                        "启动冻结 memory 段",
                        "markdown",
                        &s.memory,
                        est(&s.memory),
                    ));
                }
                let profile = self.user_profile_section_now();
                if !profile.is_empty() {
                    parts.push(seg_part(
                        "用户画像（每轮渲染）",
                        "markdown",
                        &profile,
                        est(&profile),
                    ));
                }
                ("MEMORY", parts)
            }
            "tools" | "mcp" => {
                let want_mcp = segment_key == "mcp";
                let title = if want_mcp {
                    "MCP 工具定义"
                } else {
                    "工具定义"
                };
                let defs: Vec<_> = self
                    .build_tool_defs()
                    .into_iter()
                    .filter(|d| d.function.name.starts_with("mcp_") == want_mcp)
                    .collect();
                // tokens 与 meter 同公式（紧凑序列化估算）；content 用
                // pretty 形态便于阅读。空表也回传（"[]"）——与 meter 的
                // 空注册基线（2 tok）对齐，不造「meter 有值查看器为空」。
                let tokens = est(&serde_json::to_string(&defs).unwrap_or_default());
                let content = serde_json::to_string_pretty(&defs).unwrap_or_default();
                (
                    title,
                    vec![seg_part(
                        "工具 defs JSON（openai wire 形态，每请求注入）",
                        "json",
                        &content,
                        tokens,
                    )],
                )
            }
            "summary" => {
                let parts = cache
                    .as_ref()
                    .filter(|c| !c.text.is_empty())
                    .map(|c| vec![seg_part("压缩摘要全文", "markdown", &c.text, est(&c.text))])
                    .unwrap_or_default();
                ("历史摘要", parts)
            }
            _ => {
                // history：模型实际看到的逐字尾部（covers 之后；covers==0
                // 时剔除首部 system turn——meter 的 history 段值同样做了
                // est_system_full 剔除）。content = model_facing 原文
                // （tool 轮为投影后的模型视角，与计量字节一致）；
                // tool_calls/图片引用走旁注字段，不混入被估算的文本。
                let covers = cache
                    .as_ref()
                    .map(|c| c.covers_up_to)
                    .filter(|&c| c >= 1)
                    .unwrap_or(0)
                    .min(history.len());
                let start = if covers == 0
                    && history.first().map(|t| t.role == "system").unwrap_or(false)
                {
                    1
                } else {
                    covers
                };
                let parts: Vec<serde_json::Value> = history[start..]
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let facing = t.model_facing_content();
                        let role_label = t
                            .tool_name
                            .as_deref()
                            .map(|n| format!("tool({n})"))
                            .unwrap_or_else(|| t.role.clone());
                        let mut p = seg_part(
                            &format!("{role_label} #{}", start + i + 1),
                            "markdown",
                            facing.as_ref(),
                            est(facing.as_ref()),
                        );
                        if !t.tool_calls.is_empty() {
                            let calls: Vec<serde_json::Value> = t
                                .tool_calls
                                .iter()
                                .map(|c| {
                                    serde_json::json!({"name": c.name, "arguments": c.arguments})
                                })
                                .collect();
                            p["tool_calls"] = serde_json::Value::Array(calls);
                        }
                        if !t.image_refs.is_empty() {
                            p["image_refs_count"] = serde_json::json!(t.image_refs.len());
                        }
                        p
                    })
                    .collect();
                ("会话历史", parts)
            }
        };
        let total: u64 = parts.iter().filter_map(|p| p["tokens"].as_u64()).sum();
        Ok(serde_json::json!({
            "segment": segment_key,
            "title": title,
            "parts": parts,
            "total_tokens": total,
            "generated_at": chrono::Local::now().to_rfc3339(),
        }))
    }

    // -----------------------------------------------------------------------
    // Internal agent loop execution
    // -----------------------------------------------------------------------
}

// ---------------------------------------------------------------------------
// 自由函数归位（c 自 loop.rs 根搬迁；仅增 pub(crate) 可见性标注）
// ---------------------------------------------------------------------------

// / 文本真相已上收 nemesis-prompts（aux 模块，真源归一）：
// 七节 schema 与两类台账标题在此 re-export——本 crate 内既有 `super:*`
// 消费方（branch_summary、ws2 测试）路径不变。
pub(crate) use crate::prompt::{
    COMPACTION_ARCHIVE_HEADING, EXEC_LEDGER_HEADING, FILE_LEDGER_HEADING, SUMMARY_SCHEMA_SECTIONS,
};

/// 台账条目上限。长会话的文件操作无界膨胀会反噬摘要本身；超限保
/// 首次出现顺序截断，并聚合一行诚实注记。
pub(crate) const FILE_LEDGER_MAX_ENTRIES: usize = 50;

/// 命令台账条目上限（B51）。命令比文件操作更容易高频重复（构建/测试循环），
/// 上限更紧；超限保首现顺序截断 + 诚实注记（与文件台账同款语义）。
pub(crate) const EXEC_LEDGER_MAX_ENTRIES: usize = 20;

/// 文件操作台账条目（宿主从覆盖段 assistant tool_calls 聚合，见
/// [`collect_file_ops_ledger`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileOp {
    pub path: String,
    /// "write" | "edit" | "delete"（按工具名映射；目录工具不进账）。
    pub kind: &'static str,
}

/// 一次摘要请求的迭代上下文。
///
/// - `existing` 为空 = 首次全量摘要；非空 = UPDATE 迭代修订（指令层告知
///   模型「在旧摘要基础上修订」而非全量重生成）。注意：请求消息体保持
///   前缀形状不变（system + 原样覆盖段 + 尾部指令），UPDATE 只改尾部
///   指令文本——指令是最后一条消息、不在 warm 前缀内，前缀字节不变
///   纪律不破（前缀字节不变的硬约束）。
/// - `new_segment_turns`：旧摘要覆盖点之后的新增消息轮数（new_c - c），
///   UPDATE 指令据此告知模型「前缀末尾约 N 条是新增内容」。
/// - 台账（文件/命令）不在此处：2026-12-23 减法手术移除指令内嵌——
///   无上限台账行曾把 UPDATE 指令顶爆内部预算闸（6000 闸结构性不可满足
///   连续失败事故）；台账由 [`finalize_summary_text`] 在摘要产物侧确定性
///   追加（单一宿主路径，不依赖模型自觉）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct SummaryUpdate<'a> {
    pub existing: &'a str,
    pub new_segment_turns: usize,
}

/// 构建摘要请求的尾部指令（batch / bare-concat / multipart 合并共用
/// 的统一定义——三种请求形态的摘要语义必须一致）。
pub(crate) fn build_summary_instruction(update: &SummaryUpdate<'_>) -> String {
    crate::prompt::render_summary_instruction(
        if update.existing.is_empty() {
            None
        } else {
            Some(update.existing)
        },
        update.new_segment_turns,
    )
}

/// schema 解析。七节标题齐 → `Some(归一化文本)`（从首个 schema 节
/// 标题行起截，剥掉模型客套前导）；任一缺失 → `None`（调用方回退自由
/// 文本原样使用——解析失败绝不允许丢摘要或报错）。
pub(crate) fn parse_structured_summary(reply: &str) -> Option<String> {
    let headings: Vec<&str> = reply.lines().filter_map(line_heading).collect();
    let all_present = SUMMARY_SCHEMA_SECTIONS
        .iter()
        .all(|s| headings.iter().any(|h| h == s));
    if !all_present {
        return None;
    }
    let start = reply
        .lines()
        .position(|l| line_heading(l).is_some_and(|h| SUMMARY_SCHEMA_SECTIONS.contains(&h)))
        .unwrap_or(0);
    let cut = reply.lines().skip(start).collect::<Vec<_>>().join("\n");
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| cut.to_string())
}

/// 单行 Markdown 标题词（`#`/`##`/`###` 前缀，剥后去空白；空标题 → None）。
fn line_heading(line: &str) -> Option<&str> {
    let t = line.trim();
    let rest = t
        .strip_prefix("###")
        .or_else(|| t.strip_prefix("##"))
        .or_else(|| t.strip_prefix("#"))?;
    let rest = rest.trim();
    (!rest.is_empty()).then_some(rest)
}

/// 从覆盖段 assistant tool_calls 聚合文件操作台账。
///
/// 纯历史驱动：turn_file_changes 收集桶在 assistant 回复落盘时已
/// drain（写 chat_log jsonl），压缩时不可用；这里从 assistant 轮的
/// tool_calls args 直接解析——与 preview_all 同信息源（声明式文件
/// 工具的 path 参数），但无需工具注册表/文件系统，compact 域内自洽可单测。
/// exec 等非声明式写盘不在账（诚实边界：与消息级映射同口径）。
///
/// 累积性：每次压缩都对完整前缀 history[..new_c] 重算，旧摘要已覆盖段
/// 的操作天然包含 → 台账随迭代更新单调累积。同 path 后声明 kind 覆盖、
/// 首次出现顺序保留（镜像 `chat_log::dedup_file_changes` 投影语义）。
pub(crate) fn collect_file_ops_ledger(messages: &[&crate::types::ConversationTurn]) -> Vec<FileOp> {
    fn push(
        out: &mut Vec<FileOp>,
        index: &mut std::collections::HashMap<String, usize>,
        path: String,
        kind: &'static str,
    ) {
        if path.is_empty() {
            return;
        }
        match index.get(&path) {
            Some(&i) => out[i].kind = kind,
            None => {
                index.insert(path.clone(), out.len());
                out.push(FileOp { path, kind });
            }
        }
    }
    fn arg_path(args: &serde_json::Value) -> Option<String> {
        args.get("path").and_then(|v| v.as_str()).map(String::from)
    }

    let mut out: Vec<FileOp> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for m in messages {
        if m.role != "assistant" {
            continue;
        }
        for tc in &m.tool_calls {
            let Ok(args) = serde_json::from_str::<serde_json::Value>(&tc.arguments) else {
                continue;
            };
            match tc.name.as_str() {
                "write_file" => {
                    if let Some(p) = arg_path(&args) {
                        push(&mut out, &mut index, p, "write");
                    }
                }
                // 2026-11-06：append_file 并入 edit_file（action=append），
                // 账本按 edit 记（追加路径基准重写由 edit_file 臂一并承载）。
                "edit_file" => {
                    if let Some(p) = arg_path(&args) {
                        push(&mut out, &mut index, p, "edit");
                    }
                }
                "delete_file" => {
                    if let Some(p) = arg_path(&args) {
                        push(&mut out, &mut index, p, "delete");
                    }
                }
                "multiedit" => {
                    if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                        for e in edits {
                            if let Some(p) = arg_path(e) {
                                push(&mut out, &mut index, p, "edit");
                            }
                        }
                    }
                }
                // 其余工具（read/exec/git/...）不进台账。
                _ => {}
            }
        }
    }
    out
}

/// 台账节渲染。空台账 → None；超 [`FILE_LEDGER_MAX_ENTRIES`] 截断 +
/// 注记。
pub(crate) fn format_file_ledger_section(ledger: &[FileOp]) -> Option<String> {
    if ledger.is_empty() {
        return None;
    }
    let mut out = String::from(FILE_LEDGER_HEADING);
    out.push('\n');
    let shown = ledger.len().min(FILE_LEDGER_MAX_ENTRIES);
    for op in &ledger[..shown] {
        out.push_str(&format!("- [{}] {}\n", op.kind, op.path));
    }
    if ledger.len() > FILE_LEDGER_MAX_ENTRIES {
        out.push_str(&format!(
            "- （另有 {} 个文件操作未逐一列出）\n",
            ledger.len() - FILE_LEDGER_MAX_ENTRIES
        ));
    }
    Some(out.trim_end().to_string())
}

/// 从覆盖段 assistant tool_calls 聚合已执行命令台账（B51）。
///
/// 命令提取复用 [`crate::checks_capture::extract_cmd`]（单一真相源——
/// `exec` 取 `command` 字段原文、`run_checks` 渲染 `scope/filter` 摘要，
/// 与交付证据 checks 块同源同形），名单复用
/// [`crate::checks_capture::CHECKS_CLASS_TOOLS`]。与 checks 捕获的口径差
/// （诚实边界）：这里只看 history 里的 tool_calls，无法区分「执行成功/
/// 被闸拒绝」——被拒调用的 args 同样在 history 里。可接受：台账声明的是
/// 「模型发起过这些命令」，Key Results 的结果证据仍以模型摘要 + checks
/// 交付块为准；拒绝调用占比极小，个别噪声条目换取纯历史自洽（与
/// collect_file_ops_ledger 同口径）。
///
/// 去重：完全相同的命令串只保留首次出现（构建/测试循环高频重复，不去重
/// 会把 20 条预算烧光在同一个命令上）；首次出现顺序保留。累积性同文件
/// 台账：每次压缩对完整前缀重算，旧摘要覆盖段的命令天然包含。
pub(crate) fn collect_exec_ledger(messages: &[&crate::types::ConversationTurn]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in messages {
        if m.role != "assistant" {
            continue;
        }
        for tc in &m.tool_calls {
            if !crate::checks_capture::is_checks_class(&tc.name) {
                continue;
            }
            if let Some(cmd) = crate::checks_capture::extract_cmd(&tc.name, &tc.arguments)
                && !out.contains(&cmd)
            {
                out.push(cmd);
            }
        }
    }
    out
}

/// 命令台账节渲染。空台账 → None；超 [`EXEC_LEDGER_MAX_ENTRIES`] 截断 +
/// 注记（文件台账同款语义）。
pub(crate) fn format_exec_ledger_section(exec: &[String]) -> Option<String> {
    if exec.is_empty() {
        return None;
    }
    let mut out = String::from(EXEC_LEDGER_HEADING);
    out.push('\n');
    let shown = exec.len().min(EXEC_LEDGER_MAX_ENTRIES);
    for cmd in &exec[..shown] {
        out.push_str(&format!("- {cmd}\n"));
    }
    if exec.len() > EXEC_LEDGER_MAX_ENTRIES {
        out.push_str(&format!(
            "- （另有 {} 条已执行命令未逐一列出）\n",
            exec.len() - EXEC_LEDGER_MAX_ENTRIES
        ));
    }
    Some(out.trim_end().to_string())
}

/// 剥离模型产出里照抄的台账节（BUG-20261223-034）。
///
/// UPDATE 请求把上一版摘要原文嵌进指令（2026-12-23 减法手术后指令不再
/// 携带当前台账块），上一版摘要尾部的旧台账节随 prev 进入模型视野；
/// 模型照抄旧节时，旧的「摘要已含标题则不追加」守卫会挡掉宿主追加的
/// 当前台账 → 持久化台账系统性陈旧（缺最新覆盖段的文件/命令操作，且
/// 每次迭代都重复缺）。宿主侧对模型产出的台账节一律不信任：先剥离，
/// 再无条件追加宿主对完整前缀重算的当前台账。
///
/// 节边界：起始行 = 行首 Markdown 标题词等于文件/命令台账标题词（`#`
/// 前缀层数与首尾空白不敏感）；终止 = 下一个任意标题行或文本结尾。标题
/// 词从 [`FILE_LEDGER_HEADING`]/[`EXEC_LEDGER_HEADING`] 派生，不另立
/// 字面量（单一真相源）。
fn strip_ledger_sections(text: &str) -> String {
    let file_word = FILE_LEDGER_HEADING.trim_start_matches('#').trim();
    let exec_word = EXEC_LEDGER_HEADING.trim_start_matches('#').trim();
    let archive_word = COMPACTION_ARCHIVE_HEADING.trim_start_matches('#').trim();
    let is_ledger_heading = |l: &str| matches!(line_heading(l), Some(h) if h == file_word || h == exec_word || h == archive_word);
    let mut kept: Vec<&str> = Vec::new();
    let mut in_ledger = false;
    for line in text.lines() {
        if is_ledger_heading(line) {
            in_ledger = true;
            continue;
        }
        if in_ledger {
            if line_heading(line).is_some() {
                in_ledger = false; // 下一节开始，本行保留
            } else {
                continue; // 台账节内部行，剥掉
            }
        }
        kept.push(line);
    }
    kept.join("\n").trim_end().to_string()
}

/// 收尾：schema 解析（失败回退自由文本原样，绝不炸）、超宽消息省略注记、
/// 降级裁剪舍弃最旧轮的注记、模型照抄的台账节剥离（BUG-20261223-034）+
/// 两类台账节宿主确定性追加（「压缩后摘要含当前台账节」不依赖模型自觉；
/// 台账对完整前缀重算，恒为最新；文件台账在前、命令台账在后；空台账节
/// 自然缺席）。空回复原样返回空——调用方的
/// `filter(|s| !s.is_empty())` 仍把它折叠回 None（契约不变）。
///
/// `dropped_oldest`：降级裁剪因预算不足整条舍弃的最旧轮数（0 = 无）。
/// 这些轮不在摘要请求里，摘要没有覆盖它们，但消费边界仍越过它们（否则
/// 它们落在「摘要没盖、逐字区也不发」的缝里）——必须在产物里说清楚，
/// 不能让读者以为摘要覆盖了整段前缀。
pub(crate) fn finalize_summary_text(
    reply: &str,
    ledger: &[FileOp],
    exec: &[String],
    omitted: bool,
    dropped_oldest: usize,
) -> String {
    let parsed = parse_structured_summary(reply).unwrap_or_else(|| reply.trim().to_string());
    let mut text = strip_ledger_sections(&parsed);
    if omitted && !text.is_empty() {
        text.push_str(
            "\n[Note: Some oversized messages were omitted from this summary for efficiency.]",
        );
    }
    if dropped_oldest > 0 && !text.is_empty() {
        text.push_str(&format!(
            "\n[Note: The oldest {dropped_oldest} messages were left out of this summary to fit the context window; this summary does not cover them. The full transcript is still in the session history.]"
        ));
    }
    if let Some(section) = format_file_ledger_section(ledger) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&section);
    }
    if let Some(section) = format_exec_ledger_section(exec) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&section);
    }
    text
}

/// pre summary shape, restored as the per-model fallback
/// (`summarizer_prefix_reuse: false`).
///
/// This is the OLD request form the refactor replaced: a single bare user
/// message whose content is the covered messages flattened as
/// `role: content` text lines, plus the instruction (and any existing-summary
/// context). It shares NO prefix with real requests and destroys structure
/// (tool_calls flatten to text) — which is exactly why it is NOT the default.
/// It remains useful for cheap summarizer models whose warm-KV-prefix
/// assumption relies on does not hold (different tokenizer, no prompt
/// caching): a shape-neutral single message is the lowest-common-denominator
/// request those models handle reliably. The prefix-reuse path
/// (summarize_batch_owned) stays the default for the main model; this
/// function is invoked ONLY when the per-model switch opts out.
/// Returns `Err(reason)` on LLM failure or empty reply, `Ok(content)` on a
/// non-empty reply (failure must propagate — never fold history behind a
/// failed summary; see the fix note on `summarize_prefix_owned`).
///
/// `label` rides into the observer/request-log pipeline (`emit_observer_events_around_llm`)
/// so the incremental chain (`summarize-increment`) stays distinguishable from
/// the legacy bare shape (`summarize-bare-concat`) in `llm/` request dirs.
pub(crate) async fn summarize_bare_concat_owned(
    label: &str,
    messages: &[&crate::types::ConversationTurn],
    update: &SummaryUpdate<'_>,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<String, String> {
    let mut content = String::new();
    for m in messages {
        content.push_str(&format!("{}: {}\n", m.role, m.content));
    }
    // 结构化 schema 指令（UPDATE 语义/旧摘要都在指令里——旧摘要不再
    // 前置拼接，单源 [`build_summary_instruction`]；台账不进指令，只在
    // [`finalize_summary_text`] 摘要产物侧追加）。
    content.push_str(&build_summary_instruction(update));

    let llm_messages = vec![LlmMessage {
        role: "user".to_string(),
        content,
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }];

    let response = emit_observer_events_around_llm(
        observer_manager.as_ref(),
        label,
        session_key,
        model,
        &llm_messages,
        |max_tokens| {
            let llm_messages = llm_messages.clone();
            async move {
                provider
                    .chat(
                        model,
                        llm_messages,
                        Some(aux_chat_options(max_tokens)),
                        vec![],
                    )
                    .await
            }
        },
    )
    .await;

    match response {
        Some(Ok(resp)) if !resp.content.is_empty() => Ok(resp.content),
        Some(Ok(_)) => {
            let reason = "summarize_bare_concat_owned: LLM returned empty content".to_string();
            warn!("[AgentLoop] {reason} (summary NOT produced, history stays unfolded)");
            Err(reason)
        }
        Some(Err(e)) => {
            warn!(
                "[AgentLoop] summarize_bare_concat_owned LLM call failed (summary NOT produced, history stays unfolded): {e}"
            );
            Err(e)
        }
        None => Err("summarize_bare_concat_owned: no LLM response produced".to_string()),
    }
}

/// Cascading two-call summarization（级联二次摘要，分批降级形态）.
///
/// **触发条件（调用方把关）**：全量单请求按估算超窗（窗口 < est ≤ 2×窗口，
/// 不发单请求直接级联）或已发且错误被
/// [`nemesis_utils::llm_error_class::is_context_overflow`] 判为「确定性装
/// 不下」——只有体积装不下才进这里（设置线 ≠ LLM 真实窗口，估算 ≤ 窗口时
/// 全量永远先试，见 [`summarize_prefix_owned`]）。
///
/// 形态：第一次调用摘要前半（fresh，不带旧摘要）；第二次调用把「前半
/// 摘要文本 + 后半原文」一起送摘要（旧摘要 UPDATE 语义挂第二次），产出
/// **单一连贯最终摘要**。共 2 次 LLM 调用，无第三次合并调用（旧
/// multipart「两批+merge=3 调用」形态退役：恒思考模型 3×46-90s 撞死
/// 链级 deadline 的生产病灶根除，且级联产物无拼接接缝）。
///
/// 级联是串行依赖：第一次失败 = 级联失败（第二次需要第一次的产出，无法
/// 进行），错误文本原样透传；第二次失败同样透传。两段各约为全量一半体
/// 积——全量超限而一半装得下的场景正常收敛；一半仍超限 = 模型真实窗口
/// 支撑不了此对话。**调用方对级联的任何失败（不限超限文案）都转入降级
/// 梯**（2026-12-23：grounding 轮降级为增量折叠 / 首次折叠裁到预算逐档
/// 收缩，不再把「装不下」当失败，也不按错误文案判死）。
///
/// 切分点 = **token 质量对半**（[`cascade_split_index`]：累计 token 过半处，
/// 非消息条数对半——一条工具密集长轮顶几十条短轮时按条数切会把体积
/// 全压给后半）；悬空 tool_calls 剥离/tool 输出过滤等 wire 形态由
/// [`summarize_batch_owned`] 单源保证。
pub(crate) async fn summarize_cascade_owned(
    system_msg: Option<&LlmMessage>,
    messages: &[&crate::types::ConversationTurn],
    update: &SummaryUpdate<'_>,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<String, String> {
    let mid = cascade_split_index(messages);
    let part1 = &messages[..mid];
    let part2 = &messages[mid..];

    // UPDATE 语义挂在第二次调用（较新的一半——新增段尾部必在其中，指令里
    // 的「末尾约 N 条」按 part2 长度钳位）；第一次保持 fresh 常规摘要。
    let part1_update = SummaryUpdate {
        existing: "",
        new_segment_turns: 0,
    };
    let part2_update = SummaryUpdate {
        existing: update.existing,
        new_segment_turns: update.new_segment_turns.min(part2.len()),
    };

    // 第一次：前半摘要。失败即级联失败（Err 透传——含超限文案时调用方
    // 不再重试级联：一半都装不下说明窗口真实不够）。
    let part1_summary = summarize_batch_owned(
        system_msg,
        part1,
        &part1_update,
        provider,
        model,
        session_key,
        observer_manager.clone(),
    )
    .await?;

    // 第二次：前半摘要 + 后半原文一起送摘要。
    summarize_batch_with_preamble_owned(
        system_msg,
        Some(&part1_summary),
        part2,
        &part2_update,
        provider,
        model,
        session_key,
        observer_manager,
    )
    .await
}

/// Single-batch summarization (standalone, works in spawned task).
///
/// the request is `[system?, preamble?, ...covered messages (original
/// structure), instruction]` — a genuine prefix of the conversation plus the
/// trailing instruction, replacing the old single bare user message with
/// `role: content` text concatenation. `preamble`（级联二次摘要形态）:
/// 分批降级时第一次调用产出的前半摘要文本，作为一条 user 消息插在 system
/// 之后、原文之前——第二次调用把「前半摘要+后半原文」一起送摘要，产出
/// 单一连贯最终摘要（全量优先被上下文超限打断时的降级形态，见
/// [`summarize_prefix_owned`]）。
///
/// Returns `Ok` on a non-empty LLM reply; `Err(最后错误文本)` on LLM failure
/// or empty reply（错误文本透传调用方——全量优先路径据此用
/// `is_context_overflow` 判别「确定性装不下」触发级联降级；空输出在
/// [`emit_observer_events_around_llm`] 内已归一为 Err）。
pub(crate) async fn summarize_batch_owned(
    system_msg: Option<&LlmMessage>,
    batch: &[&crate::types::ConversationTurn],
    update: &SummaryUpdate<'_>,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<String, String> {
    summarize_batch_with_preamble_owned(
        system_msg,
        None,
        batch,
        update,
        provider,
        model,
        session_key,
        observer_manager,
    )
    .await
}

/// [`summarize_batch_owned`] 的 preamble 泛化形态（级联二次摘要专用入口）。
pub(crate) async fn summarize_batch_with_preamble_owned(
    system_msg: Option<&LlmMessage>,
    preamble: Option<&str>,
    batch: &[&crate::types::ConversationTurn],
    update: &SummaryUpdate<'_>,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<String, String> {
    let mut messages: Vec<LlmMessage> = Vec::with_capacity(batch.len() + 3);
    if let Some(sys) = system_msg {
        messages.push(sys.clone());
    }
    if let Some(pre) = preamble {
        messages.push(LlmMessage {
            role: "user".to_string(),
            content: pre.to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        });
    }
    for m in batch {
        let mut msg = conversation_turn_to_llm_message(m);
        // 悬空 tool_calls 剥离（三供应商实测根修）：调用方
        // summarize_prefix_owned 的过滤已丢全部 tool 输出轮，assistant 轮
        // 原样保留 tool_calls 会以悬空形态上行——严格上游（codex
        // /responses）校验 tool_calls↔tool 输出配对直接 400（宽容上游放行
        // 是侥幸不是正确）。摘要请求本就不摘要工具结构（见
        // summarize_prefix_owned doc「tool_calls and tool results are not
        // summarized」），剥字段保文本。字节等价前提在此轮形态上已被
        // tool 输出过滤打破，剥离使其重新成为合法请求。
        msg.tool_calls = None;
        messages.push(msg);
    }
    // Trailing instruction（结构化 schema + UPDATE 上下文，单源
    // build_summary_instruction——台账不进指令，只在 finalize_summary_text
    // 摘要产物侧追加；prefix 字节不变纪律只覆盖前面的覆盖段，尾部指令
    // 文本可随迭代语义演进）。
    messages.push(LlmMessage {
        role: "user".to_string(),
        content: build_summary_instruction(update),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    });

    let response = emit_observer_events_around_llm(
        observer_manager.as_ref(),
        "summarize-batch",
        session_key,
        model,
        &messages,
        |max_tokens| {
            let messages = messages.clone();
            async move {
                provider
                    .chat(model, messages, Some(aux_chat_options(max_tokens)), vec![])
                    .await
            }
        },
    )
    .await;

    match response {
        Some(Ok(resp)) if !resp.content.is_empty() => Ok(resp.content),
        Some(Ok(_)) => {
            // 真模型验证：此臂原为静默 None——thinking 系模型把
            // AUX_SUMMARY_MAX_TOKENS 烧在思考上 → text 空 → 摘要失败不可见，
            // 只剩 multipart abort 的一句间接 warn。响亮失败优于静默失忆。
            // （emit 层已把空输出归一为 Err，此臂为防御保留——同样以 Err
            // 透传，错误文本不含 overflow 词表词汇 → 不会误触发级联降级。）
            let reason =
                "summarize_batch_owned: LLM returned empty content (thinking-token exhaustion or refusal?)"
                    .to_string();
            warn!(
                "[AgentLoop] {reason} (budget={} tokens); summary NOT produced, history stays unfolded",
                AUX_SUMMARY_MAX_TOKENS
            );
            Err(reason)
        }
        Some(Err(e)) => {
            warn!(
                "[AgentLoop] summarize_batch_owned LLM call failed (summary NOT produced, history stays unfolded): {e}"
            );
            Err(e)
        }
        None => Err("summarize_batch_owned: no LLM response produced".to_string()),
    }
}

/// Emit observer events (ConversationStart, LlmRequest, LlmResponse, ConversationEnd)
/// around a synchronous LLM call closure. Used by standalone summarization functions.
///
/// `messages` 是本次调用实际发出的请求消息（供 LlmRequest 观测事件记录
/// 「摘了什么」——此前硬编码 `vec![]`，aux_ 日志请求侧永远空壳，无法事后
/// 定性压缩在摘哪段历史）。
///
/// `make_call` 是工厂闭包（**入参 max_tokens**，每次调用产出一个新请求
/// future）：空输出/瞬态失败由 [`with_one_retry`] 在同一超时窗口内同预算
/// 重试一次（采样抖动兜底）；默认预算两连空再以 4× 预算升档重试一次
/// （thinking 系模型默认 effort 烧穿输出预算的根因兜底，——
/// 根修在 codex lane 的 reasoning_effort 翻译，此处是无根修前的旧模型/
/// 旧 lane 兜底）。总墙钟预算不随重试翻倍（外层 AUX_SUMMARY_TIMEOUT
/// 统一约束）。
pub(crate) async fn emit_observer_events_around_llm<F, Fut>(
    observer_manager: Option<&Arc<nemesis_observer::Manager>>,
    label: &str,
    session_key: &str,
    model: &str,
    messages: &[LlmMessage],
    make_call: F,
) -> Option<Result<LlmResponse, String>>
where
    F: Fn(u32) -> Fut,
    Fut: std::future::Future<Output = Result<LlmResponse, String>>,
{
    use crate::loop_executor::ObserverEvent;

    let trace_id = format!(
        "{}-{}",
        label,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );

    // Emit ConversationStart + LlmRequest before the call (await, no block_in_place).
    if let Some(mgr) = observer_manager {
        // 00.request.md 的 Message 段此前恒空——aux 流没有「用户消息」概念，
        // 真实请求全量在 LlmRequest 事件（raw envelope）。封面带元信息头
        // （label/条数/对话体字符量）+ 摘要指令全文（末条 user 消息=本次
        // 调用真实请求）+ 被压缩对话首条 user 消息全文——**一律不截断**
        // （本地记录不能少；此前「首条 user 消息前 200 字」的硬编码预览
        // 两种失败形态：长会话首条寒暄=零信息、大指令=明晃晃截断）。
        // 对话体全量仍在 LlmRequest（raw json），封面不重复。
        let body_chars: usize = messages
            .iter()
            .filter(|m| m.role != "system")
            .map(|m| m.content.chars().count())
            .sum();
        let first_user_idx = messages.iter().position(|m| m.role == "user");
        let last_user_idx = messages.iter().rposition(|m| m.role == "user");
        let mut cover = format!(
            "[压缩摘要 · {} · {} 条消息 · 对话体约{}字符]",
            label,
            messages.len(),
            body_chars
        );
        if let Some(idx) = last_user_idx {
            cover.push_str("\n\n## 摘要指令（本次请求全文）\n\n");
            cover.push_str(&messages[idx].content);
        }
        // 首条与指令同一条（单消息合并调用）时不重复贴。
        if let (Some(f), Some(l)) = (first_user_idx, last_user_idx)
            && f != l
        {
            cover.push_str("\n\n## 被压缩对话首条\n\n");
            cover.push_str(&messages[f].content);
        }
        let start_event = ObserverEvent::ConversationStart {
            trace_id: trace_id.clone(),
            // （v3 批次 3） 真实会话键穿线——aux 轮报文落被压缩会话的
            // `llm/{...}_aux/`（此前恒 label，观察者解析不了非会话键形态）。
            session_key: session_key.to_string(),
            channel: String::new(),
            chat_id: String::new(),
            sender_id: "summarizer".to_string(),
            content: cover,
        };
        mgr.emit(start_event.to_conversation_event()).await;

        let request_event = ObserverEvent::LlmRequest {
            trace_id: trace_id.clone(),
            round: 0,
            model: model.to_string(),
            messages_count: messages.len(),
            tools_count: 0,
            messages: observer_msg_values(messages),
            tools: vec![],
            provider_name: String::new(),
            api_key: String::new(),
            api_base: String::new(),
        };
        mgr.emit(request_event.to_conversation_event()).await;
    }

    // Execute the LLM call (async, no block_on). 墙钟上限走杂务旁路护栏
    // （bypass_llm::AUX_SUMMARY_TIMEOUT）——慢模型/挂死连接不拖住压缩任务；
    // 超时折叠为 Err，走既有失败语义（摘要不产出、历史保持不折叠）。
    // 空输出/瞬态失败在同一超时窗口内重试一次。**空→Err 归一必须在重试
    // 内层**：with_one_retry 只对 Err 重试，LlmResponse 携带空 content 是
    // 合法 Ok——归一放外层的话，thinking 系模型烧穿预算的空输出（主要失败
    // 形态）永远不触发重试（复查修正；与 bypass_llm:
    // guarded_llm_call_retrying 同构）。工厂闭包重建请求；总墙钟预算不随
    // 重试翻倍。
    //
    // 升档重试（空摘要根因兜底）：默认预算两连空（with_one_retry
    // 同预算重试一次后仍空）= thinking 占用烧穿输出预算的主要形态 → 以
    // 4× 预算再试一次，给足思考+正文空间。只对「空输出」形态升档（provider
    // 错误/超时不是预算问题，重金再试无益）；归一 Err 文本带
    // EMPTY_OUTPUT_MARK 标记与 reasoning 长度证据。总墙钟预算仍由外层
    // AUX_SUMMARY_TIMEOUT 统一约束。
    const EMPTY_OUTPUT_MARK: &str = "aux-empty-output";
    let start = std::time::Instant::now();
    let attempt = |max_tokens: u32| {
        let r = make_call(max_tokens);
        async move {
            match r.await {
                Ok(resp) if resp.content.trim().is_empty() => {
                    let reasoning_chars =
                        resp.reasoning_content.as_deref().map(str::len).unwrap_or(0);
                    warn!(
                        "[bypass:{label}] 模型返回空输出（budget={max_tokens} reasoning_chars={reasoning_chars}），按失败处理"
                    );
                    Err(format!(
                        "[bypass:{label}] 空输出，按失败处理 ({EMPTY_OUTPUT_MARK} budget={max_tokens} reasoning_chars={reasoning_chars})"
                    ))
                }
                other => other,
            }
        }
    };
    let inner = async {
        let first = with_one_retry(label, || attempt(AUX_SUMMARY_MAX_TOKENS)).await;
        if !matches!(&first, Err(m) if m.contains(EMPTY_OUTPUT_MARK)) {
            return first;
        }
        warn!(
            "[AgentLoop] summarize 预算 {} 两连空输出（thinking 烧穿形态），升档 {} tokens 重试一次",
            AUX_SUMMARY_MAX_TOKENS,
            AUX_SUMMARY_MAX_TOKENS * 4
        );
        let escalated = attempt(AUX_SUMMARY_MAX_TOKENS * 4).await;
        if escalated.is_ok() {
            info!(
                "[AgentLoop] summarize 升档重试成功（budget {}）",
                AUX_SUMMARY_MAX_TOKENS * 4
            );
        }
        escalated
    };
    let mut response = tokio::time::timeout(AUX_SUMMARY_TIMEOUT, inner)
        .await
        .unwrap_or_else(|_| {
            Err(format!(
                "[summarize] 摘要 LLM 调用超时（上限 {}s）",
                AUX_SUMMARY_TIMEOUT.as_secs()
            ))
        });
    let duration_ms = start.elapsed().as_millis() as u64;

    // 事件载荷按 Ok/Err 分态：失败不再伪装
    // 成功——content 带 Error 前缀文本、finish_reason 如实标 error（对齐
    // 主链路 recovery.rs 失败事件惯例），Err 文本进 request_log 留失败现场。
    // Ok 路径内容必然非空（空输出已被 attempt() 归一为 Err）。
    let (response_content, finish_reason, raw_req, raw_resp) = match &mut response {
        Ok(r) => {
            let content = r.content.clone();
            let req = r.raw_request_body.take();
            let resp = r.raw_response_body.take();
            (content, Some("stop".to_string()), req, resp)
        }
        Err(e) => (format!("Error: {e}"), Some("error".to_string()), None, None),
    };

    // Emit LlmResponse + ConversationEnd after the call (await, sequential —
    // LlmResponse fully processed before ConversationEnd, as the old emit_sync intended).
    if let Some(mgr) = observer_manager {
        let response_event = ObserverEvent::LlmResponse {
            trace_id: trace_id.clone(),
            round: 0,
            duration_ms,
            has_tool_calls: false,
            content: response_content.clone(),
            tool_calls: vec![],
            tool_calls_count: 0,
            finish_reason,
            usage: None,
            raw_request_body: raw_req,
            raw_response_body: raw_resp,
        };
        mgr.emit(response_event.to_conversation_event()).await;

        let end_event = ObserverEvent::ConversationEnd {
            trace_id,
            session_key: label.to_string(),
            total_rounds: 1,
            duration_ms,
            content: response_content,
            channel: String::new(),
            chat_id: String::new(),
        };
        mgr.emit(end_event.to_conversation_event()).await;
    }

    Some(response)
}

// ---------------------------------------------------------------------------
// Cluster integration helpers
// ---------------------------------------------------------------------------

/// Adjust a summarize boundary so the verbatim tail `history[new_c..]` doesn't
/// START in the middle of a tool_call/result pair.
///
/// `summarize_prefix_owned` only folds user/assistant `content` into the
/// summary — tool_calls and tool results are not summarized. If the boundary
/// landed between an assistant tool_call (covered by the summary only as text
/// content, which is often empty for a pure tool-call turn) and its tool
/// result, `repair_tool_message_pairs` would drop the orphan result from the
/// tail and the whole interaction would vanish from the LLM's view. Backing
/// `new_c` up past any leading tool messages moves the parent assistant (and
/// sibling results) into the verbatim tail, keeping the pair intact. (The old
/// `truncate_with_tool_pairs` did the equivalent by prepending the parent.)
///
/// The summary still covers `history[..returned_new_c]` and the tail is
/// `history[returned_new_c..]` — the gap-free invariant holds; the tail just
/// grows slightly past the budget boundary when a pair straddles the boundary.
pub(crate) fn tool_safe_boundary(
    history: &[crate::types::ConversationTurn],
    mut new_c: usize,
) -> usize {
    while new_c > 0 && new_c < history.len() && history[new_c].role == "tool" {
        new_c -= 1;
    }
    new_c
}

/// 摘要结果（携带实际消费边界——④ head 落袋的地基）。
///
/// 旧形态返回裸 `Option<String>` 时，调用方只能按「全前缀或全不折」两种
/// 状态推进 covers：链式多段请求一段失败整链丢弃（G1 事故 18 连败期间
/// head 反复成功反复白烧的直接根因）。携带 `consumed` 后，调用方按实际
/// 折叠覆盖面推进边界：增量路径 = 最后一个 valid 轮 + 1（尾随超限单轮
/// 留在逐字尾巴观察）；切片因此**永不单调增长**。
///
/// `consumed` 是 `messages`（=`history[..new_c]`）坐标上的切片末端
/// （半开上界）：全量路径恒 `messages.len()`（全部消费，行为与旧形态
/// 等价）；增量路径 ∈ `(切片起点, messages.len()]`。
///
/// `grounded`：产物是否为**全前缀重摘**（grounding 语义）——全量单请求 /
/// 级联 / 裁到预算全量 = true；增量折叠（含 grounding 轮降级成增量）=
/// false。调用方据此推进 `since_grounding`（true 归零 / false +1）：产物
/// 自报，调用方不按「请求想走哪条路」推导（校准轮可能降级）。
#[derive(Debug)]
pub(crate) struct SummarizeOutcome {
    pub summary: String,
    pub consumed: usize,
    pub grounded: bool,
}

/// ③ 降级形态单轮内容截断（纯函数）：头尾各留 `clip_chars` 字符，中间以
/// 注记标明截断量。短于 2×clip 的内容原样返回（字节不变）。字符按 chars
/// 计（CJK 安全）。`clip_chars = 0` → 非空内容只剩截断注记（纯函数语义；
/// 裁剪路径 [`clip_turns_to_budget`] 的 clip 有下限，实际不会取到 0）。
fn degraded_turn_content(content: &str, clip_chars: usize) -> String {
    let total = content.chars().count();
    if total <= clip_chars.saturating_mul(2) {
        return content.to_string();
    }
    let head: String = content.chars().take(clip_chars).collect();
    let tail: String = content
        .chars()
        .skip(total.saturating_sub(clip_chars))
        .collect();
    format!(
        "{head}\n[…中间已截断 {} 字符（降级摘要形态）…]\n{tail}",
        total - clip_chars * 2
    )
}

/// 「裁到预算」的目标 token（纯函数，与触发侧同轴估算）：窗口扣除摘要
/// 输出预算、旧摘要（UPDATE 指令内嵌一份）与指令骨架余量后，剩余空间的
/// **一半**——另一半留给估算误差（估算偏低 ≤2× 时裁后请求仍装得下）与
/// 上游侧的窗口余量。
///
/// 输出预算 = `min(8192, 窗口/2)`（[`AUX_SUMMARY_MAX_TOKENS`] 与半窗取
/// 小）：窗口 ≥ 16K 时就是固定的 8192；更小的窗口按半窗计（对窗口连续，
/// 16K 处两式同为 3584）——固定 8192 在 8K/4K 窗口（本地小模型）下会把
/// 预算压到 0，裁到预算退化成「只留最新 1 轮」（2026-12-23 二次加固）。
/// 窗口极小时仍饱和到 0（预算是宿主侧启发值，不是上游硬限：裁剪退到
/// 「下限裁剪 + 只留最新轮」，装不装得下由上游裁决，失败诚实上抛）。
fn degrade_target_tokens(context_window: usize, existing_summary: &str) -> usize {
    let output_reserve = (AUX_SUMMARY_MAX_TOKENS as usize).min(context_window / 2);
    context_window
        .saturating_sub(output_reserve)
        .saturating_sub(crate::session::estimate_tokens(existing_summary))
        .saturating_sub(SUMMARY_INSTRUCTION_RESERVE_TOKENS)
        / 2
}

/// bare-concat wire 单轮的估算 token（纯函数）：content 估算 + 行框架开销
/// （`role: ` 前缀 + 换行，[`BARE_LINE_OVERHEAD_TOKENS`]）。bare wire 只
/// 上行 content、不上行思维链——与 batch wire 口径（[`wire_tokens_of`]）
/// 不同，两套估算不可混用。
fn bare_turn_tokens(turn: &crate::types::ConversationTurn) -> usize {
    crate::session::estimate_tokens(&turn.content).saturating_add(BARE_LINE_OVERHEAD_TOKENS)
}

/// bare-concat wire 的体积估算（纯函数）：各轮 [`bare_turn_tokens`] 之和
/// （条数上千时框架开销与内容同量级）。
fn estimate_bare_wire_tokens(turns: &[crate::types::ConversationTurn]) -> usize {
    turns
        .iter()
        .fold(0usize, |acc, t| acc.saturating_add(bare_turn_tokens(t)))
}

/// bare-concat 请求的体积估算（纯函数，先估后发用）：对话体
/// （[`estimate_bare_wire_tokens`]）+ 摘要指令（UPDATE 措辞逐字内嵌旧摘要，
/// 旧摘要体积经指令计入——增量链上旧摘要随会话增长，不能漏）。
fn estimate_bare_request_tokens(
    turns: &[&crate::types::ConversationTurn],
    update: &SummaryUpdate<'_>,
) -> usize {
    turns
        .iter()
        .fold(0usize, |acc, t| acc.saturating_add(bare_turn_tokens(t)))
        .saturating_add(crate::session::estimate_tokens(&build_summary_instruction(
            update,
        )))
}

/// 裁到预算的结果（[`clip_turns_to_budget`]）：保留下来的轮（保持原顺
/// 序，内容按需裁过）+ 因预算不足**整条舍弃的最旧轮数**（0 = 全部保留）。
struct ClippedTurns {
    turns: Vec<crate::types::ConversationTurn>,
    dropped_oldest: usize,
}

/// 把切片裁到估算 ≤ `target_tokens`（纯函数，零 LLM 调用），两段式：
///
/// 1. **全体均裁**：每轮头尾各留 `clip` 字符（[`degraded_turn_content`]），
///    `clip` 自 [`COMPACT_DEGRADE_CLIP_CHARS`] 起逐次减半，直到裁后切片
///    的估算达标或降到 [`COMPACT_DEGRADE_CLIP_FLOOR_CHARS`]。
/// 2. **下限仍超预算 → 舍弃最旧**：保持下限裁剪，从最旧一侧整条舍弃直到
///    装下，**至少保留最新 1 条**（哪怕仍超预算——预算是宿主侧启发值，
///    装不装得下由上游裁决；「最新 1 条 + 指令」是体积最小且仍有实内容
///    的请求）。
///
/// **裁后请求体积有界是构造保证**：固定 clip 对一堆短轮原样保留（每轮都
/// 短于 2×clip），N 轮总量无上界——旧「固定 2000 截断重试一次」在全是
/// 短轮的切片上等于原样重发，超限 → 失败退避 → 下次照旧 = 永久失败。
///
/// **有下限、不发零信息请求**：旧形态一路减半到 clip=0，条数多/窗口小时
/// 每轮只剩一行截断注记——请求里零对话内容，模型产出的「摘要」却被采纳
/// 并把 covers 推过整段前缀（有损摘要换存活的前提是有内容可损）。现在
/// 保留的每轮恒有头尾各 ≥ 下限字符的实内容（或本就更短的原文），代价是
/// 轮数很多时最旧的轮不进摘要——由调用方经
/// [`finalize_summary_text`] 如实注记。
///
/// 预算是宿主侧启发值：裁后请求是否真装得下由上游裁决。裁后仍失败的
/// 收缩（目标逐档 ÷ 4）归 [`summarize_clipped_ladder_owned`]——目标越小
/// 均裁越薄 / 舍弃最旧轮越多，裁后体积单调不增。
fn clip_turns_to_budget(
    valid: &[&crate::types::ConversationTurn],
    target_tokens: usize,
) -> ClippedTurns {
    let clip_all = |clip: usize| -> Vec<crate::types::ConversationTurn> {
        valid
            .iter()
            .map(|t| crate::types::ConversationTurn {
                content: degraded_turn_content(&t.content, clip),
                ..(**t).clone()
            })
            .collect()
    };
    let mut clip = COMPACT_DEGRADE_CLIP_CHARS;
    loop {
        let mut clipped = clip_all(clip);
        if estimate_bare_wire_tokens(&clipped) <= target_tokens {
            return ClippedTurns {
                turns: clipped,
                dropped_oldest: 0,
            };
        }
        if clip <= COMPACT_DEGRADE_CLIP_FLOOR_CHARS {
            // 下限仍超预算：从最旧一侧整条舍弃（单轮体积只与内容有关，
            // 逐轮累减即后缀体积——O(N)，不重复裁剪/估算）。
            let per_turn: Vec<usize> = clipped.iter().map(bare_turn_tokens).collect();
            let mut total: usize = per_turn.iter().copied().fold(0usize, usize::saturating_add);
            let mut start = 0;
            while total > target_tokens && start + 1 < clipped.len() {
                total = total.saturating_sub(per_turn[start]);
                start += 1;
            }
            return ClippedTurns {
                turns: clipped.split_off(start),
                dropped_oldest: start,
            };
        }
        clip /= 2;
    }
}

/// 单轮在 batch wire 上的估算 token：`content` **+ `reasoning_content`**。
/// HttpCompat lane 的思考模型要求历史 assistant 轮回传思维链（缺失 =
/// HTTP 400），摘要请求原样携带——只算 content 会系统性低估思考模型会话
/// （思维链动辄数倍于正文），「先估后发」的分带随之失真。bare wire 只
/// 上行 content，不走这个口径（见 `estimate_bare_wire_tokens`）。
fn wire_tokens_of(turn: &crate::types::ConversationTurn) -> usize {
    crate::session::estimate_tokens(&turn.content).saturating_add(
        turn.reasoning_content
            .as_deref()
            .map_or(0, crate::session::estimate_tokens),
    )
}

/// 级联切分点（纯函数）：按 **token 质量对半**——返回 `1..len-1` 中累计
/// 估算 token 首次 ≥ 总量一半的下标（两半体积相当 → 各半装得下的概率
/// 一致）；条数 < 2 退化为 `len/2`。口径 = batch wire（content +
/// reasoning_content）。
/// 旧按条数对半在「几条巨轮 + 一堆短轮」的切片上会把巨轮全压进同一半
/// （那一半照样超限，级联白烧）。
fn cascade_split_index(messages: &[&crate::types::ConversationTurn]) -> usize {
    if messages.len() < 2 {
        return messages.len() / 2;
    }
    let total: usize = messages.iter().map(|m| wire_tokens_of(m)).sum();
    let mut acc = 0usize;
    for (i, m) in messages.iter().enumerate().take(messages.len() - 1) {
        acc += wire_tokens_of(m);
        if acc.saturating_mul(2) >= total {
            return i + 1;
        }
    }
    messages.len() / 2
}

/// Summarize a contiguous prefix of the conversation, merging any existing
/// summary.
///
/// Summarizes **all** of `messages` (no internal "keep last N" step) — the
/// caller has already chosen the verbatim tail boundary (token budget,
/// legacy K_TARGET count fallback), so every
/// message passed in is meant to be folded into the summary. Keeping a "last N"
/// here would leave a gap between the summary and the verbatim tail. Merges
/// `existing_summary` (which covers messages before this prefix) into the
/// result.
///
/// prefix-reuse: the summary request is built as
/// `[system,...original covered messages..., instruction]` — the same leading
/// messages the main loop sends (byte-equal per message), so the provider's
/// warm KV prefix from the last routed request is REUSED rather than
/// invalidated ("genuine prefix" principle). The old
/// form (single bare user message with `role: content` text concatenation)
/// shared no prefix with real requests and destroys structure (tool_calls
/// flattened to text).
///
/// Returns `Ok(Some(outcome))` if a non-empty summary was produced,
/// `Ok(None)` if nothing worth folding（无可摘要内容），`Err(reason)` on
/// LLM failure。**Ok(None)/Err 都不允许调用方推进 covers_up_to**：
/// （a）前缀里没有可摘要的 user/assistant 内容 → Ok(None)；
/// （b）摘要 LLM 调用失败 → Err（原因文本原样上抛，调用方用于失败注记
/// 与失败退避——摘要静默失败修复：失败必须一路传播，调用方保持原
/// history 不折叠并 warn）。
///
/// per-model switch: `prefix_reuse == false` falls back to the
/// pre shape (`summarize_bare_concat_owned`) — per-model config
/// `summarizer_prefix_reuse: false`, for cheap summarizer models that break
/// the assumed warm KV prefix. Default (true) keeps the prefix-reuse shape.
///
/// 路径由 `grounding` 与上下文决定，产物以 [`SummarizeOutcome::grounded`]
/// 自报**实际走成**的那条：
///
/// - **增量折叠**（`grounding == false` 且 existing 非空且确有新增切片
///   `new_segment_turns > 0`）：只摘 `messages` 末 `new_segment_turns` 条，
///   执行体 [`fold_incremental_owned`]。
/// - **全量重摘**（其余情形；`grounding == true` = F3 定期校准轮，见
///   [`COMPACT_GROUNDING_EVERY_ADOPTIONS`]）：**先估后发 + 逐级降级**
///   （2026-12-23 减法手术终态）——每一级请求体积都有构造上界，全量走
///   不通时降级而不是失败，「内部闸结构性不可满足」这类死法不可能再
///   发生：
///
///   1. **先估后发**：`est` = 请求自身 wire 的估算，逐项计全——system +
///      覆盖段（content + reasoning_content，见 [`wire_tokens_of`]）+ 指令
///      （UPDATE 措辞逐字内嵌旧摘要，见
///      [`estimate_bare_request_tokens`]）。est ≤ 窗口 → 单请求全量
///      （prefix_reuse → 结构化 batch / 否则 bare-concat）；窗口 < est ≤
///      2×窗口 → 单请求注定超限，**不发**（省一发注定失败的调用，也避开
///      巨型请求被中转站回成非超限类错误的形态），直接级联；est > 2×窗口
///      → 级联也装不下，一次都不发。
///   2. **级联**（[`summarize_cascade_owned`]，2 次调用）：按 token 质量
///      对半，前半 fresh 摘要 + 后半带前半摘要再摘。
///   3. **全量不可行 / 级联失败 → 降级梯**（体积有界是构造保证；三次
///      加固）：
///      - **grounding 轮**（existing 非空且确有新增切片）→ 降级为增量
///        折叠（只摘新增段；增量折叠内部自带同款先估后发 + 降级梯）。
///        全前缀随会话长度无界增长，定期校准因此是尽力而为——旧形态在
///        这里 Err → 失败退避 → 计数不动 → 每次触发都重走同一条必败路径
///        = 永久失败（6000 闸事故同构的下一个必现死法）。
///      - **首次折叠** → 降级梯 [`summarize_clipped_ladder_owned`]（label
///        `summarize-clipped`：bare 原样请求按估算装得下、且没以 bare 形态
///        发过时先发原样；之后裁到预算 [`clip_turns_to_budget`] 重发，失败
///        逐档收缩）：会话恢复丢了摘要缓存/切到
///        小窗口模型后的活性兜底（有损摘要换会话存活）。裁剪有下限、
///        轮数太多时舍弃最旧轮（至少留最新 1 条），被舍弃轮数在摘要
///        产物侧如实注记——不发零对话内容的请求。
///
/// **失败语义（规则 R，按请求自身估算分带，2026-12-23 三次加固）**：
/// - 估算 ≤ 窗口的请求：只有「上下文超限」类错误
///   （[`nemesis_utils::llm_error_class::is_context_overflow`] 判定）才降级；
///   其余失败（超时/网络/空输出）内层 with_one_retry/升档已重试过，原文
///   本上抛本轮放弃（调用方置失败退避，600s 自释放）——服务器忙/网络断
///   时换形态重发照样失败，还多烧调用。包含性论证：这条请求的覆盖段 ⊂
///   刚成功的主请求（字节等价前缀），体积不是首要嫌疑，错误文案可信。
/// - 按估算装不下（估算 > 窗口）或上游实判超限之后，**任何失败都不上
///   抛**（含级联前半/后半的非超限类错误），一路降级到梯——中转站会把
///   超限改写成 413/400/500/524/超时/TPM-429 等非超限文案，按文案判死
///   = 体积性失败被当成环境失败 → 退避 → 计数不动 → 每次触发重走同一
///   条必败路径。只有降级梯各档全部失败（或墙钟预算耗尽）才 `Err`。
pub(crate) async fn summarize_prefix_owned(
    messages: &[&crate::types::ConversationTurn],
    existing_summary: &str,
    new_segment_turns: usize,
    context_window: usize,
    prefix_reuse: bool,
    grounding: bool,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<Option<SummarizeOutcome>, String> {
    // 文件/命令台账——对传入的完整前缀聚合（调用方传的是
    // history[..new_c]，旧摘要已覆盖段天然在内 → 台账随迭代累积）。
    // 2026-12-23 减法手术：台账不再进指令（无上限台账行曾把 UPDATE 指令
    // 顶爆内部预算闸——6000 闸结构性不可满足事故）；只在
    // [`finalize_summary_text`] 于摘要产物侧确定性追加。
    let ledger = collect_file_ops_ledger(messages);
    let exec = collect_exec_ledger(messages);
    let max_msg_tokens = summarizer_max_msg_tokens(context_window);

    // 增量路径（F3）：existing 非空 + 非 grounding 轮 + 确有新增切片。
    if !grounding && !existing_summary.is_empty() && new_segment_turns > 0 {
        return fold_incremental_owned(
            messages,
            existing_summary,
            new_segment_turns,
            max_msg_tokens,
            context_window,
            &ledger,
            &exec,
            provider,
            model,
            session_key,
            observer_manager,
        )
        .await;
    }

    // Oversized message guard.
    let mut valid_messages: Vec<&crate::types::ConversationTurn> = Vec::new();
    let mut omitted = false;

    for m in messages {
        if m.role != "user" && m.role != "assistant" {
            continue;
        }
        let msg_tokens = crate::session::estimate_tokens(&m.content);
        if msg_tokens > max_msg_tokens {
            omitted = true;
            continue;
        }
        valid_messages.push(m);
    }

    if valid_messages.is_empty() {
        return Ok(None);
    }

    let update = SummaryUpdate {
        existing: existing_summary,
        new_segment_turns,
    };

    // the system prompt anchoring the prefix. `messages` is
    // history[..new_c]; history[0] is the system turn — include it verbatim
    // (WITHOUT the summary block the main loop appends: that would leak the
    // old summary into the prefix and change it between rounds)。全量/
    // 级联两形态共用。
    let system_msg: Option<LlmMessage> = messages
        .first()
        .filter(|m| m.role == "system")
        .map(|m| conversation_turn_to_llm_message(m));

    // ① 先估后发（2026-12-23）：全量/级联的可行域按**请求自身 wire** 的
    // 估算分带——估算 > 2×窗口 = 级联的每一半也可能装不下，一次都不发
    // （下面直接进降级梯）；窗口 < 估算 ≤ 2×窗口 = 单请求注定超限，跳过
    // 单请求直接级联。与旧「>10 条前置分批」的设置线语义不同：这里判的
    // 是「按估算就装不下」，估算 ≤ 窗口时仍然恒先单请求（全量能不能行
    // 由上游裁决）。
    // 估算口径 = 实际发出的那条 wire，逐项计全（三次加固：旧估算只数
    // 覆盖段，system 提示与指令——UPDATE 措辞逐字内嵌旧摘要——不计，
    // 大 system / 长旧摘要的会话分带整体偏低）：
    // - batch wire（全量单请求 / 级联）= system + 覆盖段（content +
    //   reasoning_content，见 wire_tokens_of）+ 指令；
    // - bare-concat wire（prefix_reuse=false 的全量单请求）= 覆盖段
    //   content + 行框架 + 指令（见 estimate_bare_request_tokens）。
    // 超大轮闸（max_msg_tokens）仍只看 content——bare wire 只上行 content，
    // 思维链巨大的轮在降级梯里照常可摘要，不该被闸掉。
    let est_system = system_msg
        .as_ref()
        .map_or(0, |m| crate::session::estimate_tokens(&m.content));
    let est_instruction = crate::session::estimate_tokens(&build_summary_instruction(&update));
    let est_batch: usize = valid_messages.iter().map(|m| wire_tokens_of(m)).fold(
        est_instruction.saturating_add(est_system),
        usize::saturating_add,
    );
    let est_single = if prefix_reuse {
        est_batch
    } else {
        estimate_bare_request_tokens(&valid_messages, &update)
    };
    let mut final_summary: Option<String> = None;
    // 降级前是否已有调用成本（全量/级联真发过并失败 → 降级日志用 warn；
    // 纯按估算判定 = 零调用的预期稳态 → info，长会话每次压缩不刷屏）。
    let mut calls_spent = false;
    // 最近一次全量/级联请求的失败原因（降级梯一发未发而终止时的上抛
    // 文本——不吞进梯前的失败现场）。
    let mut last_failure: Option<String> = None;
    // 降级裁剪因预算不足整条舍弃的最旧轮数（只有降级梯会置位；收尾注记
    // 用）。
    let mut dropped_oldest = 0usize;
    // 全量单请求：按估算装得下才发。级联可行性按 batch wire 估算（级联
    // 恒 batch 形态）：请求 > 2×窗口 = 每一半也可能装不下，一次都不发。
    let cascade_feasible = est_batch <= context_window.saturating_mul(2);
    let first = if est_single > context_window {
        if cascade_feasible {
            warn!(
                "[AgentLoop] full summary over the window by estimate (~{est_single} tokens > window {context_window}); skipping the single request, cascading directly (2 calls) for {session_key}"
            );
        } else {
            info!(
                "[AgentLoop] 全前缀重摘按估算不可行（请求约 {est_batch} tokens > 2×窗口 {context_window}，零调用）for {session_key}"
            );
        }
        None
    } else if !prefix_reuse {
        // old shape — single bare user message, no structure.
        Some(
            summarize_bare_concat_owned(
                "summarize-bare-concat",
                &valid_messages,
                &update,
                provider,
                model,
                session_key,
                observer_manager.clone(),
            )
            .await,
        )
    } else {
        Some(
            summarize_batch_owned(
                system_msg.as_ref(),
                &valid_messages,
                &update,
                provider,
                model,
                session_key,
                observer_manager.clone(),
            )
            .await,
        )
    };
    // 失败分类（规则 R，按**请求自身估算**分带）：
    // - 估算 ≤ 窗口（按估算装得下）：只有「上下文超限」类错误
    //   （is_context_overflow 单一真相源词表）才降级级联二次摘要；超时/
    //   网络/空输出等先在内层 with_one_retry/升档重试过，仍失败则原文本
    //   上抛（不降级——服务器忙/网络断时拆两半发照样失败，还多烧调用）。
    //   包含性论证：这条请求的覆盖段 ⊂ 刚成功的主请求（字节等价前缀），
    //   体积不是首要嫌疑，错误文案可信。
    // - 估算 > 窗口 / 上游实判超限 → 级联；**级联任何失败都转降级梯**
    //   （不信任上游文案——中转站会把超限改写成 413/400/500/524/超时/
    //   TPM-429，词表认不出；按文案上抛 = 体积性失败被当成环境失败 →
    //   退避 → 计数不动 → 每次触发重走同一条必败路径）。
    let overflowed = match first {
        Some(Ok(text)) => {
            final_summary = Some(text);
            false
        }
        Some(Err(reason)) => {
            if !nemesis_utils::llm_error_class::is_context_overflow(&reason) {
                return Err(reason);
            }
            warn!(
                "[AgentLoop] 全量摘要上下文超限（{}）；降级级联二次摘要（前半摘要 + 后半原文，2 次调用）for {}",
                truncate_reason_for_note(&reason),
                session_key
            );
            calls_spent = true;
            last_failure = Some(reason);
            true
        }
        None => true,
    };
    if overflowed && cascade_feasible {
        match summarize_cascade_owned(
            system_msg.as_ref(),
            &valid_messages,
            &update,
            provider,
            model,
            session_key,
            observer_manager.clone(),
        )
        .await
        {
            Ok(text) => final_summary = Some(text),
            Err(reason) => {
                // 级联任何失败（不限超限文案）都转降级梯——见上方规则 R。
                warn!(
                    "[AgentLoop] 级联二次摘要失败（{}）；转入降级梯 for {}",
                    truncate_reason_for_note(&reason),
                    session_key
                );
                calls_spent = true;
                last_failure = Some(reason);
            }
        }
    }

    let final_summary = match final_summary {
        Some(text) => text,
        None => {
            // ② 降级梯（全量按估算不可行 / 级联失败——都是「体积装不下」
            // 类：换一条体积有界的路，不是失败）。
            if !existing_summary.is_empty() && new_segment_turns > 0 {
                // grounding 轮：全前缀摘不动就只摘新增段（增量折叠自带
                // 先估后发 + 降级梯，体积同样有界）。
                if calls_spent {
                    warn!(
                        "[AgentLoop] grounding 轮全前缀重摘不可行（全量/级联请求失败；请求约 {est_batch} tokens，窗口 {context_window}）；降级为增量折叠（只摘新增段）for {session_key}"
                    );
                } else {
                    info!(
                        "[AgentLoop] grounding 轮全前缀重摘按估算不可行（请求约 {est_batch} tokens > 2×窗口 {context_window}，零调用）；降级为增量折叠（只摘新增段）for {session_key}"
                    );
                }
                return fold_incremental_owned(
                    messages,
                    existing_summary,
                    new_segment_turns,
                    max_msg_tokens,
                    context_window,
                    &ledger,
                    &exec,
                    provider,
                    model,
                    session_key,
                    observer_manager,
                )
                .await;
            }
            // 首次折叠（无旧摘要可增量修订）：降级梯——裁到预算后
            // bare-concat 重发，失败逐档收缩（有损摘要换会话存活：不裁 =
            // 摘要缓存丢失的长会话永远压不下来，应急链每轮重呼同上下文
            // 同败）。
            let why = if calls_spent {
                format!("全量/级联请求失败；请求约 {est_batch} tokens，窗口 {context_window}")
            } else {
                format!("请求约 {est_batch} tokens > 2×窗口 {context_window}，零调用")
            };
            warn!(
                "[AgentLoop] 全前缀重摘不可行（{why}）且无旧摘要可增量折叠；转入降级梯 for {session_key}"
            );
            // 梯子走 bare-concat wire（不带 system / 思维链，比 batch wire
            // 小）：原样 bare 请求按估算装得下、且没以这个形态发过（上面
            // 全量/级联发的是 batch wire，它的失败 ≠ bare 形态失败）→ 原样
            // 一发；否则（bare 原样刚发过并超限，或按估算装不下）不发原样，
            // 每一轮都是裁剪请求。`strict` 恒 false：走到这里说明这条会话
            // 的估算已经不可信（估得装得下的请求实判超限 / 级联失败），任何
            // 失败都继续缩档。
            let est_bare_full = estimate_bare_request_tokens(&valid_messages, &update);
            let entry = if prefix_reuse && est_bare_full <= context_window {
                LadderEntry::Full { strict: false }
            } else {
                LadderEntry::Clipped {
                    reason: last_failure
                        .unwrap_or_else(|| format!("全前缀重摘按估算不可行：{why}")),
                }
            };
            let (reply, dropped) = summarize_clipped_ladder_owned(
                "summarize-clipped",
                &valid_messages,
                existing_summary,
                context_window,
                entry,
                provider,
                model,
                session_key,
                observer_manager,
            )
            .await?;
            dropped_oldest = dropped;
            reply
        }
    };

    // 收尾：schema 解析/回退 + 省略/舍弃注记 + 台账节（单点，全量/级联/
    // 裁到预算三条路径共用同一收尾，不会漂移）。全量路径的消费边界 =
    // 整个 messages（covers 推进到 new_c 原值；tool_safe 幂等复核在调用
    // 方）。
    let folded = finalize_summary_text(&final_summary, &ledger, &exec, omitted, dropped_oldest);
    if folded.is_empty() {
        return Ok(None);
    }
    Ok(Some(SummarizeOutcome {
        summary: folded,
        consumed: messages.len(),
        grounded: true,
    }))
}

/// 增量折叠（F3 增量 UPDATE 链的执行体；grounding 轮全前缀重摘不可行时的
/// 降级出口共用同一条链）：只摘 `messages` 末 `new_segment_turns` 条新增
/// 切片——整段一次 bare-concat UPDATE 单调用，无预算打包、无内部闸
/// （2026-12-23 减法手术：「6000 闸 + 段打包 + 旧摘要自压」三件套整体
/// 退役）。
///
/// **先估后发 + 失败降级梯**（2026-12-23 三次加固）。包含性论证保证
/// 常规情形必装得下：增量请求内容 ⊂ 刚成功的主请求内容（新增段原文
/// 就在主请求里）+ 指令——主请求能装下则增量请求必能装下，与估算偏差
/// 无关，所以**估算 ≤ 窗口时非超限类失败原文本上抛**（体积不是首要
/// 嫌疑，错误文案可信；退避由调用方处置）。真实装不下只出现在 force
/// 路径（主请求本身已溢出）/会话恢复/切到小窗口模型等场景——整条链
/// 是 [`summarize_clipped_ladder_owned`]（原样首发 → 裁到预算逐档收缩
/// 的最后防线）：估算 > 2×窗口原样首发不发、直接进裁剪档；估算 >
/// 窗口、或上游实判超限之后的**任何失败**都逐档收缩重试，不按错误
/// 文案判死（规则 R，见 [`summarize_prefix_owned`]）。裁后体积有界；
/// 舍弃轮数经 [`finalize_summary_text`] 在产物侧注记。
///
/// wire 用单条 user 消息对话体数据化形态（复用 bare-concat 串接）——切片
/// 可能以 assistant 开头，结构化多消息 wire 会 assistant-first 400。
///
/// `consumed` = 最后一个 valid 轮切片坐标 + 1（尾随超限轮留观；消费范围
/// 内的超限轮以注记诚实省略）；切片全是 tool 往返（零 valid 轮）时携带
/// 旧摘要原样前进到 `messages.len()`（零调用诚实折叠）。`grounded` 恒
/// false。`Ok(None)` = 无可摘要内容；`Err(reason)` = LLM 失败（内层重试
/// 后仍失败，或降级梯各档全部失败 / 墙钟预算耗尽）。
async fn fold_incremental_owned(
    messages: &[&crate::types::ConversationTurn],
    existing_summary: &str,
    new_segment_turns: usize,
    max_msg_tokens: usize,
    context_window: usize,
    ledger: &[FileOp],
    exec: &[String],
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<Option<SummarizeOutcome>, String> {
    let slice_start = messages.len().saturating_sub(new_segment_turns);
    let slice = &messages[slice_start..];
    // valid 顺序收集 + 记录最后一个 valid 轮的切片坐标（consumed 边界
    // 用：只有实际消费的范围才可能注记省略，尾随超限轮未折叠不该被当作
    // 「已省略」，留在逐字尾巴里观察）。
    let mut valid: Vec<&crate::types::ConversationTurn> = Vec::new();
    let mut last_valid_idx: Option<usize> = None;
    let mut oversized_idx: Vec<usize> = Vec::new();
    for (i, m) in slice.iter().enumerate() {
        if m.role != "user" && m.role != "assistant" {
            continue;
        }
        if crate::session::estimate_tokens(&m.content) > max_msg_tokens {
            oversized_idx.push(i);
            continue;
        }
        valid.push(m);
        last_valid_idx = Some(i);
    }
    if valid.is_empty() {
        // auto 路径的空转前缀闸（[`summarize_advance_worthwhile`]，同谓词）
        // 保证增量切片必有 valid 消息——到这里只可能是 force 路径撞上全
        // tool 切片。tool 往返本就不进摘要窗口（batch 路径同款过滤），
        // 携带旧摘要原样前进 covers = 零调用诚实折叠。
        return Ok(Some(SummarizeOutcome {
            summary: existing_summary.to_string(),
            consumed: messages.len(),
            grounded: false,
        }));
    }

    let update = SummaryUpdate {
        existing: existing_summary,
        new_segment_turns: valid.len(),
    };
    // ① 先估后发（三次加固；口径 = bare-concat 请求自身 wire：新增段 +
    // 指令，旧摘要体积经 UPDATE 指令计入）：估算 > 2×窗口 = 原样首发不发
    // （省一发注定失败的调用，也避开巨型请求被中转站回成非超限类错误的
    // 形态），直接进降级梯；估算 ≤ 2×窗口仍发一次争取无损增量——估算
    // 略超窗时可能是估算偏高，增量请求内容 ⊂ 刚成功的主请求，值得一试。
    let est_increment = estimate_bare_request_tokens(&valid, &update);
    let entry = if est_increment > context_window.saturating_mul(2) {
        info!(
            target: "compact",
            "[AgentLoop] 增量摘要新增段按估算 > 2×窗口（请求约 {est_increment} tokens，窗口 {context_window}）；原样首发不发，直接进降级梯 for {session_key}"
        );
        LadderEntry::Clipped {
            reason: format!(
                "summarize-increment skipped by estimate: about {est_increment} tokens > 2x context window {context_window}"
            ),
        }
    } else {
        LadderEntry::Full {
            strict: est_increment <= context_window,
        }
    };
    // ② 失败分类在梯内（规则 R，按请求自身估算分带）：
    // - 估算 ≤ 窗口（`strict`）：只有「上下文超限」类错误才继续缩档，其余
    //   原文本上抛（包含性论证：新增段原文就在刚成功的主请求里，体积不是
    //   首要嫌疑，错误文案可信；服务器忙/网络断时换形态重发照样失败）。
    // - 估算 > 窗口：**任何失败都缩档重试**（不信任上游文案，见
    //   [`summarize_prefix_owned`] 规则 R）。旧形态在此处「非超限文案即
    //   上抛」——体积性失败被中转站改写文案后当成环境失败 → 退避 →
    //   计数不动 → 每次触发重走同一条必败路径。
    // 返回 `(摘要文本, 降级梯内被舍弃的最旧轮数)`（0 = 原样一发成功或未
    // 舍弃；收尾注记用）。
    let (running, dropped_oldest) = summarize_clipped_ladder_owned(
        "summarize-increment",
        &valid,
        existing_summary,
        context_window,
        entry,
        provider,
        model,
        session_key,
        observer_manager,
    )
    .await?;
    // consumed = 最后一个 valid 轮切片坐标 + 1（尾随超限轮留观；消费范围
    // 内的超限轮以注记诚实省略）。降级重试被舍弃的最旧轮同样落在消费边界
    // 之内（否则边界卡在新增段中间的缝里）——舍弃轮数由产物侧注记交代。
    let consumed_idx = last_valid_idx.map_or(0, |i| i + 1);
    let omitted = oversized_idx.iter().any(|&i| i < consumed_idx);
    let folded = finalize_summary_text(&running, ledger, exec, omitted, dropped_oldest);
    if folded.is_empty() {
        return Ok(None);
    }
    Ok(Some(SummarizeOutcome {
        summary: folded,
        consumed: slice_start + consumed_idx,
        grounded: false,
    }))
}

/// 降级梯（最后防线，2026-12-23 三次加固）：请求失败就缩档重发——裁到
/// 预算（[`clip_turns_to_budget`]）后 bare-concat 重发，再失败则目标逐档
/// ÷ [`COMPACT_CLIP_LADDER_SHRINK`]，直到成功 / 裁剪产物已到最小形态 /
/// 档数用尽 / 墙钟预算耗尽。返回 `(摘要文本, 因预算不足整条舍弃的最旧
/// 轮数)`。
///
/// **梯内任何失败都缩档重试，不按错误文案判死**：走到这里说明「按估算
/// 装不下」或「上游实判超限」的请求已经失败，「估算 ≤ 窗口带」的包含性
/// 论证（请求内容 ⊂ 刚成功的主请求）不成立，体积是首要嫌疑；而中转站
/// 会把上下文超限改写成 413 / 400 / 500 / 524 / 超时 / TPM-429 等非超限
/// 文案（[`nemesis_utils::llm_error_class::is_context_overflow`] 词表认不
/// 出），按文案上抛 = 真实 token 密度偏离估算的会话在首次折叠/摘要缓存
/// 丢失后永久失败（单发单档的旧形态）。梯子是最后一条路——持久失败就是
/// 会话永久失败，所以宁可多烧几发**体积有界**的调用；单发单档只兜估算
/// 偏低 ≤2×，逐档收缩兜到 16×。
///
/// **入口**（[`LadderEntry`]）：
/// - `Full`：原样 bare 请求还没发过——第 0 轮发**不裁剪的原样请求**（增量
///   折叠的常规路径就是「原样一发成功」，常态下梯子只有这一轮），之后才
///   是裁剪档 T → T/4 → T/16。`strict` 为真（原样请求按估算 ≤ 窗口）时
///   第 0 轮的非「上下文超限」类失败原文本上抛。
/// - `Clipped`：原样 bare 请求不可发（已在别处发过并失败，或按估算装不
///   下）——每一轮都是裁剪请求，与原样相同的产物不重发；梯内一发未发
///   就终止时上抛带入的 `reason`（不吞进梯前的失败现场）。
///
/// **终止条件**（除成功外都返回 `Err(最后失败原因)`）：
/// - 成功即返回；
/// - **同一请求不重发**：目标收缩后的裁剪产物与已发过的某个请求相同
///   （全是短轮的切片，或已到「只剩最新 1 条 + 下限裁剪」的最小形态）
///   ——这一档不发、继续缩档（更小的目标会经「舍弃最旧轮」让请求继续
///   变小）；到最小形态仍是已发过的请求即终止；
/// - **档数**：至多发出 [`COMPACT_CLIP_LADDER_MAX_ROUNDS`] 个裁剪请求
///   （原样请求不计）；
/// - **墙钟预算 = 一个 [`AUX_SUMMARY_TIMEOUT`]**（入梯起算）：首个请求
///   之后，只在预算内才起新一发。单发内层最多 3 次调用同受一个
///   AUX_SUMMARY_TIMEOUT 包住，所以整梯墙钟 ≤ 一个预算 + 在途一发
///   （≈ 2×），不随档数放大——挂死的上游不会把会话拖住更久。
///
/// `valid` 必须非空（调用方已保证；[`clip_turns_to_budget`] 至少保留最新
/// 1 条，不会产出空请求）。
#[derive(Clone)]
enum LadderEntry {
    /// 原样 bare 请求还没发过：第 0 轮 = 不裁剪的原样请求，之后才是裁剪档。
    /// `strict` = 原样请求按估算装得下（≤ 窗口）且内容 ⊂ 刚成功的主请求：
    /// 这一轮的非「上下文超限」类失败原文本上抛（规则 R 的包含性论证带，
    /// 见 [`summarize_prefix_owned`]）。
    Full { strict: bool },
    /// 原样 bare 请求不可发（已在别处发过并失败，或按估算装不下）：每一轮
    /// 都是裁剪请求，与原样相同的产物不重发。`reason` = 带入梯前的失败
    /// 原因 / 不可行描述——梯内一发未发就终止时原样上抛。
    Clipped { reason: String },
}
async fn summarize_clipped_ladder_owned(
    label: &str,
    valid: &[&crate::types::ConversationTurn],
    existing_summary: &str,
    context_window: usize,
    entry: LadderEntry,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<(String, usize), String> {
    let deadline = tokio::time::Instant::now() + AUX_SUMMARY_TIMEOUT;
    let mut target = degrade_target_tokens(context_window, existing_summary);
    // 已发出请求的轮内容（同一请求不重发）与已发出的裁剪请求数。
    let mut sent: Vec<Vec<String>> = Vec::new();
    let mut clipped_sends = 0usize;
    let mut unclipped_pending = matches!(entry, LadderEntry::Full { .. });
    // 原样请求按估算装得下（规则 R 的包含性论证带）：它的非超限类失败上抛。
    let strict = matches!(entry, LadderEntry::Full { strict: true });
    let mut last_reason = match entry {
        LadderEntry::Clipped { reason } => {
            // 原样形态视同已发：裁剪产物与它相同（全是短轮 / 单条短轮的
            // 切片）= 重发刚失败或按估算不可行的请求，不发。
            sent.push(valid.iter().map(|t| t.content.clone()).collect());
            reason
        }
        LadderEntry::Full { .. } => {
            format!("summarize_clipped_ladder_owned: no request sent ({label})")
        }
    };
    loop {
        // 入梯首发恒在预算内（预算自入梯起算）；之后每一发都受这道闸。
        if !sent.is_empty() && tokio::time::Instant::now() >= deadline {
            warn!(
                target: "compact",
                "[AgentLoop] 降级梯墙钟预算耗尽（上限 {}s；{label}）；不再起新一发 for {session_key}",
                AUX_SUMMARY_TIMEOUT.as_secs()
            );
            break;
        }
        let is_unclipped = unclipped_pending;
        let clipped = if is_unclipped {
            unclipped_pending = false;
            ClippedTurns {
                turns: valid.iter().map(|t| (*t).clone()).collect(),
                dropped_oldest: 0,
            }
        } else {
            clip_turns_to_budget(valid, target)
        };
        let contents: Vec<String> = clipped.turns.iter().map(|t| t.content.clone()).collect();
        if sent.iter().any(|s| s == &contents) {
            // 目标收缩后请求与已发过的某个请求相同：重发 = 原样再败一次，
            // 不发；继续缩档。到最小形态（目标 0）仍是已发过的请求 = 没有
            // 更小的请求可发，终止。
            if target == 0 {
                warn!(
                    target: "compact",
                    "[AgentLoop] 降级梯已到最小形态（{label}：{} 轮）且该请求已发过；不再重发 for {session_key}",
                    clipped.turns.len()
                );
                break;
            }
            target /= COMPACT_CLIP_LADDER_SHRINK;
            continue;
        }
        sent.push(contents);
        if !is_unclipped {
            clipped_sends += 1;
        }
        // 指令里的「末尾约 N 条新增」按本轮请求的实际轮数（舍弃最旧轮后
        // 与请求内容一致）。
        let update = SummaryUpdate {
            existing: existing_summary,
            new_segment_turns: clipped.turns.len(),
        };
        let clipped_refs: Vec<&crate::types::ConversationTurn> = clipped.turns.iter().collect();
        match summarize_bare_concat_owned(
            label,
            &clipped_refs,
            &update,
            provider,
            model,
            session_key,
            observer_manager.clone(),
        )
        .await
        {
            Ok(reply) => {
                if !is_unclipped {
                    info!(
                        target: "compact",
                        "[AgentLoop] 降级梯第 {clipped_sends} 档成功（{label}：目标约 {target} tokens，保留 {} 轮，最旧 {} 轮未纳入）for {session_key}",
                        clipped.turns.len(),
                        clipped.dropped_oldest
                    );
                }
                return Ok((reply, clipped.dropped_oldest));
            }
            Err(reason) => {
                if is_unclipped
                    && strict
                    && !nemesis_utils::llm_error_class::is_context_overflow(&reason)
                {
                    // 估算 ≤ 窗口带：体积不是首要嫌疑，错误文案可信。
                    return Err(reason);
                }
                let round_desc = if is_unclipped {
                    format!("原样请求，保留 {} 轮", clipped.turns.len())
                } else {
                    format!(
                        "第 {clipped_sends} 档，目标约 {target} tokens，保留 {} 轮",
                        clipped.turns.len()
                    )
                };
                warn!(
                    target: "compact",
                    "[AgentLoop] 摘要请求失败（{label}：{round_desc}；{}）；降级梯按体积性失败处理 for {session_key}",
                    truncate_reason_for_note(&reason)
                );
                last_reason = reason;
            }
        }
        if is_unclipped {
            // 原样请求不计档数、也不占目标：下一档从满目标 T 开始（T 档
            // 产物若与原样相同，由上方「不重发」跳过）。
            continue;
        }
        if clipped_sends >= COMPACT_CLIP_LADDER_MAX_ROUNDS {
            break;
        }
        target /= COMPACT_CLIP_LADDER_SHRINK;
    }
    warn!(
        target: "compact",
        "[AgentLoop] 降级梯终止（{label}；{} 个裁剪请求）：{}",
        clipped_sends,
        truncate_reason_for_note(&last_reason)
    );
    Err(last_reason)
}

/// 失败原因注记截断（用户面文案安全阀）：超限/provider 错误原文可能带
/// 长尾（请求体片段、URL 等），注记与 warn 里钳到 200 字符。
pub(crate) fn truncate_reason_for_note(reason: &str) -> String {
    const NOTE_REASON_CAP: usize = 200;
    if reason.chars().count() <= NOTE_REASON_CAP {
        reason.to_string()
    } else {
        let clipped: String = reason.chars().take(NOTE_REASON_CAP).collect();
        format!("{clipped}…")
    }
}

// ---------------------------------------------------------------------------
// 测试共享夹具常量（机制类用例统一可行窗口 + 钉住触发点；理由见文件内注）。
// ---------------------------------------------------------------------------
#[cfg(test)]
pub(crate) mod test_support;

// ---------------------------------------------------------------------------
// token 预算尾巴 / 结构化摘要 schema / 文件操作
// 台账测试。独立测试文件（生产文件只保留声明行，仓库纪律）。
// ---------------------------------------------------------------------------
#[cfg(test)]
mod ws2_compact_tests;

// ---------------------------------------------------------------------------
// +：混合触发信号 + 压缩无进展守卫测试。
// ---------------------------------------------------------------------------
#[cfg(test)]
mod compact_signal_tests;

// ---------------------------------------------------------------------------
// （加固）压缩原因注记（档位/限频/落盘）+ 压缩点解析窗口
// 来源各臂测试（fallback 窗口照常压缩回归锁，旧停用已废）。
// ---------------------------------------------------------------------------
#[cfg(test)]
mod w1_w2_note_tests;
