//! 上下文压缩：CompactState、三级 context_window 解析链、summarize 失效判定、maybe_update_summary、force_compression(_opts)、compact_session、session_context_status、请求历史投影。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// ⑩ Per-session compaction tracking for graded tiers + stuck self-check.
/// Keyed by session; lives on `AgentLoop`.
#[derive(Default)]
pub(crate) struct CompactState {
    /// Whether the soft-tier (50%) notice has already been emitted this session
    /// (one-shot; do not nag).
    soft_noticed: bool,
    /// Token estimate at the time of the last summarization. The next
    /// summarization-triggered call compares against this to detect whether
    /// summarization is keeping up.
    pub(crate) last_summary_tokens: usize,
    /// Consecutive summarizations that failed to meaningfully reduce the
    /// prompt. At [`COMPACT_STUCK_LIMIT`] we pause auto-summarization.
    pub(crate) consecutive_failures: u32,
    /// Auto-summarization paused (stuck). Re-checked each call; cleared once
    /// the prompt drops back below the summarize threshold.
    stuck: bool,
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
    /// 连续「压缩无进展」次数（摘要被守卫弃用
    /// = 无进展；成功采用即清零；达 [`COMPACT_NO_PROGRESS_LIMIT`] 与
    /// stuck 闩共用暂停语义）。手动 /compact（force_compression 路径）不
    /// 经此守卫，不受限。
    pub(crate) no_progress: u32,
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
    /// ④ 死人开关救援记账：最近一次「stuck 闩置位下的放行摘要尝试」时刻。
    /// 高危水位（信号 ≥ 窗口 [`COMPACT_RESCUE_DEADMAN_PERCENT`]%）且冷却
    /// （[`COMPACT_RESCUE_COOLDOWN_SECS`]）已过时放行一次——闩防的是
    /// 「无实效摘要反复烧 token」，不是判会话死刑；真实长会话涨破窗口 =
    /// 死亡，比冷却限速的偶尔一次摘要尝试代价高。None = 尚无救援。
    last_rescue: Option<std::time::Instant>,
    /// ④ 救援熔断计数：stuck 期内救援尝试的连续失败数（成功/清闩即清零）。
    /// 达 [`COMPACT_RESCUE_FAILURE_LIMIT`] 后进入
    /// [`COMPACT_RESCUE_FUSE_COOLDOWN_SECS`] 静默期（fuse_until）并一次性
    /// 注记——救援本身有 [`COMPACT_RESCUE_COOLDOWN_SECS`] 限速，熔断再加
    /// 「连败后歇更久 + 用户显式知晓」：上游持续 hang 时尝试频率从
    /// 「每 10 分钟一次直到永远」降为「3 次失败歇 20 分钟」的脉冲节奏。
    rescue_failures: u32,
    /// 放行的救援尝试尚未结账：失败臂（摘要 None）据此 +1，成功臂清零。
    /// 放行时置位、结账即复位，防把常规（非救援）失败记到救援头上。
    rescue_pending: bool,
    /// 救援熔断静默截止时刻（`Instant::now() + 静默期`）；None = 不在熔断。
    /// 到期后清 None，恢复正常救援放行判定（计数已清零重新累计）。激活
    /// 一次性注记在熔断触发臂发（激活前置 = 3 连败 × 10 分钟冷却 ≥ 半
    /// 小时，天然防刷屏，无需额外闸位）。
    rescue_fuse_until: Option<std::time::Instant>,
    /// 增量摘要链自上次全前缀 grounding（校准）以来的采纳计数（纯内存，
    /// 重启归零）。每采纳 +1；达 [`COMPACT_GROUNDING_EVERY_ADOPTIONS`]
    /// 时下一次摘要强制走全前缀 grounding 路径，采纳后归零——增量
    /// UPDATE 链的漂移随次数累积，定期校准兜底摘要质量。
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
/// ⑩ Stuck: a summarization counts as ineffective when the prompt afterwards
/// is still at least this fraction of its pre-summarization size.
const COMPACT_STUCK_PLATEAU_RATIO: usize = 90; // %

/// 压缩无进展守卫阈值——摘要采用前用同一信号源
/// 比较压缩前后，省幅不足信号的 5% 视为无进展 → 弃用（用有损摘要换零空间
/// 是纯亏损）。纯相对阈值：计划原案 max(5%, 500 tokens) 中的 500 绝对地板
/// 只在 <10k token 的微型窗口生效（生产触发规模 = 75% × ≥128k 窗口，5% 恒
/// 为数千 token，地板无增益），为不误伤小窗口会话与既有测试取纯相对。
const COMPACT_NO_PROGRESS_RATIO: usize = 5; // %

/// 连续无进展达此次数 → 暂停自动压缩（与 stuck 闩共用暂停语义）。
const COMPACT_NO_PROGRESS_LIMIT: u32 = 2;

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
/// 形态，括号档位区别「自动/手动」——手动压缩三段 LLM 可达分钟级，是
/// 「busy 挂死」体感的主要来源，徽标让用户一眼看出是在压缩而非卡死。
pub(crate) const COMPACT_IN_PROGRESS_NOTE_MANUAL: &str = "[手动压缩] 正在折叠会话历史为摘要…";

/// 无进展弃用回执文本（仅实时不落盘；历史零痕迹——弃用轮 covers 不推进，
/// 重载后世界状态与压缩前一致）。
pub(crate) const COMPACT_DISCARDED_NOTE: &str =
    "[自动压缩] 摘要未取得有效进展，已弃用，稍后自动重试。";

/// 摘要生成失败回执文本（仅实时不落盘，同 [`COMPACT_DISCARDED_NOTE`]）。
pub(crate) const COMPACT_FAILED_NOTE: &str = "[自动压缩] 摘要未能生成，稍后自动重试。";

/// 失败注记组装（带原因链）：用户要求放弃必须说清「为什么」——正文点明
/// 「失败 → 已自动重试仍失败 → 本轮放弃」，原因截断钳位（防上游错误文本
/// 千字刷屏，见 [`truncate_reason_for_note`]）。
pub(crate) fn compaction_failed_note_with_reason(reason: &str) -> String {
    format!(
        "{} 已自动重试仍失败：{}；本轮放弃。",
        COMPACT_FAILED_NOTE.trim_end_matches('。'),
        truncate_reason_for_note(reason)
    )
}

/// 空转前缀一次性注记（小窗口实测根修）：触发点已过但边界
/// 无可摘要内容（逐字尾巴预算覆盖全部对话轮，前缀只剩 system/超限轮）时
/// 发。此前该状态静默——触发侧把空转当失败记账，两轮烧掉 stuck 闩暂停
/// 自动压缩，且日志只有一条误导性 WARN（「LLM failure」——实际零 LLM 调用）。
pub(crate) const COMPACT_NOOP_PREFIX_NOTE: &str = "[自动摘要无事可做] 上下文已过压缩触发点，但逐字保留尾巴已覆盖全部对话内容，没有可折叠的前缀（system 提示与超限单消息不可摘要）。本次跳过摘要且不计失败；若 context 百分比长期偏高，多为 system/工具常量超出窗口配置——调大 context_window 或调小 compact_keep_recent_tokens 可缓解。";

/// ⑩ Stuck limit: after this many consecutive ineffective summarizations,
/// pause auto-summarization and warn.
const COMPACT_STUCK_LIMIT: u32 = 2;

/// 增量摘要链的 grounding（全前缀校准）节奏：每这么多次采纳后，下一次
/// 摘要强制走全前缀 grounding 路径（现行 batch/multipart/merge 形态，
/// 字节不变），采纳后归零。增量 UPDATE 链（F3，层解耦重构）只在两次
/// grounding 之间累积漂移，摘要质量有界。
const COMPACT_GROUNDING_EVERY_ADOPTIONS: u32 = 8;

/// 折叠增量短路阈值（F5，防御性封底）：折叠切片
/// 折叠增量短路一次性注记（与 [`COMPACT_NOOP_PREFIX_NOTE`] 同款单发闸
/// `noop_noticed`，不同文案——触发条件不同：有事可折但增量太小）。
const COMPACT_NO_INCREMENT_NOTE: &str = "[自动摘要跳过] 上下文已过压缩触发点，但本次可折叠的增量太小（省不回无进展守卫的 5% 门槛），单独跑一次摘要链不成比例。本次跳过且不计失败；增量累积到下一次触发时会正常压缩。";

/// ④ 死人开关高危水位线（窗口百分比）：stuck 闩置位但信号 ≥ 窗口的此比例
/// 时，放行一次救援摘要尝试——上下文涨破窗口 = 会话死亡，比一次有冷却限速
/// 的摘要尝试代价高。取 95%：触发点默认 75%、溢出在 100%，95% 是
/// 「压缩没跑但马上要溢出」的明确危险带。
const COMPACT_RESCUE_DEADMAN_PERCENT: usize = 95;

/// ④ 死人开关救援冷却（秒）：两次救援尝试的最小间隔——成本上界
/// （每会话每 10 分钟至多一次摘要尝试），防「无实效摘要每轮重试」把闩的
/// 省 token 语义架空。救援失败（摘要仍无实效）闩保持，冷却到期再试。
const COMPACT_RESCUE_COOLDOWN_SECS: u64 = 600;

/// ④ 救援熔断阈值：stuck 期内救援连续失败达此次数 → 进入静默期
/// （[`COMPACT_RESCUE_FUSE_COOLDOWN_SECS`]）+ 一次性注记，计数清零重新
/// 累计。3 = 与 [`COMPACT_STUCK_LIMIT`] 同量级的「确认失败模式」门槛——
/// 救援已带降级形态（stuck 期摘要恒走截断转录），连败 3 次说明失败面
/// 不在请求形态（上游持续不可用），继续每冷却期硬试只是烧 token。
const COMPACT_RESCUE_FAILURE_LIMIT: u32 = 3;

/// ④ 救援熔断静默期（秒）：连败 3 次后救援暂停的时长，到期恢复正常
/// 放行判定。2 × [`COMPACT_RESCUE_COOLDOWN_SECS`] = 脉冲节奏（约
/// 30 分钟 3 次尝试 → 歇 20 分钟），比无限每 10 分钟一次省约一半
/// 长尾开销，同时保留「闩不是判死刑」的救援语义。
const COMPACT_RESCUE_FUSE_COOLDOWN_SECS: u64 = 1200;

/// ④ 救援熔断一次性注记（false→true 转变沿发一次）。用户显式知晓：
/// 停用态注记（[`COMPACT_STUCK_LIMIT`] 臂）只说「每 10 分钟救援一次」，
/// 熔断后节奏变了，不说用户面对的还是无限增长的黑箱。
const COMPACT_RESCUE_FUSE_NOTE: &str = "[自动压缩救援受限] 救援压缩已连续多次失败（常见原因：上游对大请求长时间无响应，或摘要模型异常），救援将暂停 20 分钟后再试。上下文在此期间仍会增长；建议手动执行 /compact，或检查摘要模型与网络配置。";

/// 增量摘要单次请求的内容段预算（tokens，estimate_tokens 口径）。
///
/// 取值依据（2026-12-15 事故实测）：中转上游对增量摘要请求存在体积相关
/// 的 hang 触发面——同形态 bare-concat 请求，69K 字符段（≈17K tokens）
/// 恒成功（86-96s），88.6K 字符段（≈22K tokens）恒死（180s 内零字节、
/// provider 600s 超时从未到达）。12000 tokens ≈ 48K 字符，落在实证可靠
/// 区间内并留约 30% 余量；同时足够大让常规增量段一次装下（事故 head
/// 69K 字符即一段装的形态）。注意这不是窗口比例而是**绝对预算**——
/// 窗口 153K 时 window/2 = 76K tokens（≈300K 字符）根本拦不住事故段；
/// 挂在中转站后面的部署，可靠线由上游行为决定，不随本端窗口缩放。
///
/// 装不下的新增轮次留观（留在逐字尾巴里），下一轮压缩从旧侧继续接力——
/// 切片永不单调增长（G1 事故 20K→44K→66K→74K→88.6K→89K 滚雪球的根断）。
const COMPACT_INCREMENT_SEG_MAX_TOKENS: usize = 12000;

/// ③ 降级形态单轮内容保留字符数（头尾各留此量，中间注记截断量）。
/// opencode TRANSCRIPT_CLIP 同量级：降级摘要请求每条 user/assistant 轮
/// 只保留头尾各 2000 字符，模型据此仍能概括轮次主旨，请求体积有界。
const COMPACT_DEGRADE_CLIP_CHARS: usize = 2000;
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
/// 会被当失败记账（瞬时 None + WARN），两轮烧掉 stuck 闩暂停自动压缩，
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

/// ⑩ Pure predicate: did a summarization fail to meaningfully reduce the
/// prompt? True when there was a prior summarization (`last_summary_tokens > 0`)
/// AND the current prompt is still at least [`COMPACT_STUCK_PLATEAU_RATIO`]% of
/// the pre-summarization size. Extracted so the threshold logic is unit-testable.
pub(crate) fn summarize_was_ineffective(last_summary_tokens: usize, current_tokens: usize) -> bool {
    // saturating_mul：last_summary_tokens 记账自压缩信号（provider 实报钳负
    // 饱和后可达 u64 大量级），usize 裸乘 90 debug panic（BUG-20261119-175）。
    last_summary_tokens > 0
        && current_tokens >= last_summary_tokens.saturating_mul(COMPACT_STUCK_PLATEAU_RATIO) / 100
}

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
        // effective 只喂内置触发判定与 stuck 清闩轴（下方 will_summarize /
        // 清闩臂两处）；policy 槽 input 的 threshold 保持 trig.trigger 原语义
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
        // Builtin = 保留内置式；Compact/Skip = 组件覆盖。stuck 闩 / soft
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
        // None。闸门拦截发生在失败记账（⑩ 块）之前，空转不再烧 stuck 闩；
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

        // ⑩ Graded tiers (soft / summarize) + stuck self-check on the tail.
        // Soft is info-log-only. The stuck counter only ticks when summarize
        // will ACTUALLY run — otherwise a chronically-over-threshold tail that
        // is too short to summarize (e.g. a big system prompt with few turns)
        // would tick the counter without ever attempting a summarize and pause
        // summarization before it gets the chance.
        let mut paused_stuck = false;
        // soft 预警注记待发旗（emit 内部要再取 compact_state 锁——
        // parking_lot 不可重入，必须在下方锁作用域外发）。
        let mut soft_note_fired = false;
        // BUG 可见性修复：stuck 闩置位时的一次性聊天注记
        // （此前只落 warn 日志，用户侧「98% 永不压缩」零解释）。锁内置文本，
        // 锁外 append_chat_log（同 soft_note_fired 纪律）。
        let mut stuck_note: Option<String> = None;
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

            if will_summarize {
                if summarize_was_ineffective(st.last_summary_tokens, signal) {
                    st.consecutive_failures += 1;
                } else {
                    st.consecutive_failures = 0;
                }
                if st.consecutive_failures >= COMPACT_STUCK_LIMIT {
                    if !st.stuck {
                        warn!(
                            "[AgentLoop] compaction stuck: summarization has not reduced the tail {} times in a row; pausing auto-summarization (raise context_window or reduce tool output)",
                            st.consecutive_failures
                        );
                        st.stuck = true;
                        stuck_note = Some(format!(
                            "[自动压缩已暂停] 连续 {} 次摘要未有效缩减上下文（摘要产出为空或无实效），自动压缩已暂停——上下文将继续增长。可手动 /compact 强制压缩；思考型（thinking）模型的摘要输出常被思考 token 烧穿，请检查模型配置。上下文接近窗口上限时系统会每 10 分钟自动尝试一次救援压缩。",
                            st.consecutive_failures
                        ));
                    }
                } else {
                    st.last_summary_tokens = signal;
                }
            } else if signal < effective_threshold {
                // Breathing room — clear the stuck latch (both axes).
                // 清闩轴与触发轴同源（effective）——触发点提前后
                // 「回落到触发点以下」的判定跟着走，两轴不劈叉。
                st.consecutive_failures = 0;
                st.stuck = false;
                st.no_progress = 0;
                // ④ 救援轴同清：信号已回落，救援计数/在途账/熔断全部作废
                // （熔断中途信号回落 = 提前解除，诚实恢复常规调度）。
                st.rescue_failures = 0;
                st.rescue_pending = false;
                st.rescue_fuse_until = None;
            }
            // ⑩+：stuck 闩统一生效——无论由 failures 轴（本块上方）还是
            // no_progress 轴（守卫，摘要弃用时置位）触发，都暂停本轮。
            // ④ 死人开关：闩不再绝对——信号达高危水位（≥ 窗口 95%）且救援
            // 冷却（10 分钟）已过时放行一次摘要尝试（loud WARN 留痕 + 记
            // last_rescue）。放行仍受下方 will_summarize 常规触发闸约束
            // （边界不可前进时不空烧）；救援摘要成功 → 成功臂清失败轴、信号
            // 真回落 → 呼吸臂清闩（自动恢复）；失败 → 闩保持，冷却到期再试。
            if st.stuck {
                // ④ 救援熔断：连续多次救援失败 → 静默一个熔断冷却期再试
                // （防「放行 → 几分钟被砍 → 10 分钟后再放行」的无限脉冲
                // 空转——G1 事故形态）。熔断期内一律暂停；到期自动恢复
                // 放行判定（计数已清零，重新累计）。
                let fused = st
                    .rescue_fuse_until
                    .is_some_and(|until| std::time::Instant::now() < until);
                if fused {
                    paused_stuck = true;
                } else {
                    st.rescue_fuse_until = None;
                    let window_pct = signal.saturating_mul(100) / trig.window.max(1);
                    let cooldown_elapsed = st
                        .last_rescue
                        .map(|t| t.elapsed().as_secs() >= COMPACT_RESCUE_COOLDOWN_SECS)
                        .unwrap_or(true);
                    if will_summarize
                        && window_pct >= COMPACT_RESCUE_DEADMAN_PERCENT
                        && cooldown_elapsed
                    {
                        st.last_rescue = Some(std::time::Instant::now());
                        st.rescue_pending = true;
                        warn!(
                            "[AgentLoop] deadman rescue: context at {}% of window despite stuck latch; allowing one summarize attempt (cooldown {}s)",
                            window_pct, COMPACT_RESCUE_COOLDOWN_SECS
                        );
                    } else {
                        paused_stuck = true;
                    }
                }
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
        // stuck 停用注记（false→true 转变沿一次性；锁外落盘 + 实时徽标帧）。
        if let Some(note) = stuck_note {
            self.persist_and_send_compaction_note(session_key, channel, chat_id, &note)
                .await;
        }
        if paused_stuck {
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
        // Builtin = 内置 provider 摘要链（全量前缀重摘 + UPDATE 迭代修订 +
        // 台账注入，见 `summarize_prefix_owned`）；Summary = 采用组件文本
        // （宿主照跑无进展守卫 / covers 推进 / 通知 / hooks 全套）；
        // Skip = 同内置「无可摘要内容」路径（loud warn + covers 不推进）。
        // F3 grounding 节奏：增量链每 [`COMPACT_GROUNDING_EVERY_ADOPTIONS`]
        // 次采纳后强制一次全前缀校准（现有摘要非空时才有增量/grounding
        // 之分；首次折叠 existing 为空天然是全前缀）。
        let grounding_now = self
            .compact_state
            .lock()
            .get(session_key)
            .is_some_and(|st| st.since_grounding >= COMPACT_GROUNDING_EVERY_ADOPTIONS);
        let (summary, builtin_incremental, fail_reason): (
            Option<SummarizeOutcome>,
            bool,
            Option<String>,
        ) = {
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
                    }),
                    false,
                    None,
                ),
                CompactExecVerdict::Skip => (None, false, None),
                CompactExecVerdict::Builtin => {
                    // Fold the prefix history[..new_c] into the summary, merged with the
                    // existing summary (which already covers history[..c]). summarize the
                    // FULL prefix from source each time (no "keep last N" — that would
                    // leave a gap between the summary and the verbatim tail).
                    // existing_summary 非空时走 UPDATE 迭代修订指令（见
                    // build_summary_instruction）；文件操作台账由 summarize_prefix_owned
                    // 内部从同一前缀聚合注入。
                    let prefix_refs: Vec<&crate::types::ConversationTurn> =
                        history[..new_c].iter().collect();
                    // ③ 降级旗：stuck 闩置位下的尝试（含 ④ 救援放行臂）恒走
                    // 降级形态——段内每轮头尾截断，请求体积有界（G1 事故：
                    // 88K 字符段对上游恒 hang，降级是最后的可达路径）。
                    let degrade = self
                        .compact_state
                        .lock()
                        .get(session_key)
                        .is_some_and(|st| st.stuck);
                    // 全量优先 + 确定性降级：summarize_prefix_owned 内部恒
                    // 先发一次全量单请求，仅「上下文超限」类错误（错误分类
                    // 词表判别）才降级级联二次摘要；超时/网络等其他失败在
                    // 内层重试后原文本上抛。链级墙钟 deadline 已退役（旧
                    // 180s 上界会把恒思考模型的长摘要误杀——per-call 内层
                    // 界 AUX_SUMMARY_TIMEOUT 足够）。
                    let s = summarize_prefix_owned(
                        &prefix_refs,
                        existing_summary,
                        new_c.saturating_sub(c),
                        context_window,
                        self.current_summarizer_prefix_reuse(),
                        grounding_now,
                        degrade,
                        provider.as_ref(),
                        &model,
                        session_key,
                        observer_mgr,
                    )
                    .await;
                    let incremental = !grounding_now && !existing_summary.is_empty();
                    match s {
                        Ok(out) => (out, incremental, None),
                        Err(reason) => {
                            warn!(
                                "[AgentLoop] compaction failed for {}: {} (after in-call retry); keeping full history",
                                session_key,
                                truncate_reason_for_note(&reason)
                            );
                            (None, incremental, Some(reason))
                        }
                    }
                }
            }
        };
        // 采纳计数语义：grounding 臂（含组件摘要/首次折叠）= 归零；增量臂 = +1。
        // 仅成功采纳臂消费（下方 success 分支），失败/弃用不碰计数器。
        let was_grounding = !builtin_incremental;

        // 摘要执行结束（最慢段完成）——登记先摘再进采用/回执快段（race-free
        // 语义，见上方登记处注释）。
        drop(_in_flight);

        if let Some(out) = summary {
            // ① 预算分段：摘要产物自报实际消费边界（增量路径可能只消费
            // 段内装得下的部分——旧侧先装、新侧剩余留观，下轮接力）。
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
            // （偏早触发是安全侧），守卫只认同轴省幅。弃用计数 no_progress
            // 联动 COMPACT_NO_PROGRESS_LIMIT 暂停闩（连续 2 次暂停自动压缩；
            // 手动 /compact 走 force_compression 不受限）。无进展弃用后下轮
            // 同 tail 再次触发 summarize_was_ineffective 轴
            // （last_summary_tokens 已在触发分支记账），双轴同指卡死。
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
                // 锁作用域块化：守卫不得跨 await（生成器 Send 约束——
                // parking_lot MutexGuard 非 Send），转变沿注记锁外发。
                let stuck_note: Option<String> = {
                    let mut states = self.compact_state.lock();
                    let mut note: Option<String> = None;
                    if let Some(st) = states.get_mut(session_key) {
                        st.no_progress += 1;
                        if st.no_progress >= COMPACT_NO_PROGRESS_LIMIT && !st.stuck {
                            st.stuck = true;
                            warn!(
                                "[AgentLoop] compaction paused for {}: {COMPACT_NO_PROGRESS_LIMIT} consecutive no-progress summarizations (manual /compact still available)",
                                session_key
                            );
                            // BUG 可见性修复：同失效轴——停用态发
                            // 一次性聊天注记，不留「98% 永不压缩」无解释态。
                            note = Some(format!(
                                "[自动压缩已暂停] 连续 {} 次摘要无进展（省幅不足阈值被弃用），自动压缩已暂停。可手动 /compact 强制压缩，或检查摘要模型/上下文窗口配置。上下文接近窗口上限时系统会每 10 分钟自动尝试一次救援压缩。",
                                st.no_progress
                            ));
                        }
                    }
                    note
                };
                if let Some(note) = stuck_note {
                    self.persist_and_send_compaction_note(session_key, channel, chat_id, &note)
                        .await;
                }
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
                instance.set_summary_cache(Some(crate::instance::SummaryCache {
                    covers_up_to: new_c_eff,
                    text: out.summary,
                }));
                // 成功采用即清零（连续性只针对「反复无进展」）；同时作废
                // provider 实报信号——它描述的是压缩前整请求（含已折叠前缀），
                // 压缩后即过时：混合触发与 context_status 的 max(估算,实报)
                // 会拿旧实报把 used 顶回压缩前水平（E2E 实测：
                // covers=6/est=181 而徽标 pct=100）。置 None = 纯估算回落
                // （invalidate_provider_anchor 单点语义），下一条
                // 消息的真实请求实报会重新注入。
                if let Some(st) = self.compact_state.lock().get_mut(session_key) {
                    st.no_progress = 0;
                    // ①（2026-11-23 三 BUG 批 1）：成功 = 压缩在干活 → 失败轴
                    // 归零重计。⑩ tick 记账发生在压缩**运行前**（按上一次
                    // summarize 后的基线比较），成功臂不清轴时旧基线被带到
                    // 下一次 tick——「摘要成功」被误记账成 ineffective，
                    // 连续两次即置 stuck 闩、自动压缩静默死亡（16:05 事故
                    // 形态：成功后 78 分钟长轮收尾 tick 撞旧基线 → failures
                    // 2 → 闩 → 310K/204K 不再压缩）。置 0（而非 projected）=
                    // 轴无关干净起点：下一 cross ineffective?(0, ·) 恒 false，
                    // 计数从 0 重新记；真摘要无实效场景不受影响——「压缩跑了
                    // 两轮都没实效」仍由成功后的下一对连续 ineffective 记满
                    // 置闩，stuck 闩设计语义完整保留。
                    st.consecutive_failures = 0;
                    st.last_summary_tokens = 0;
                    // ④ 救援轴同清：压缩成功兑现，救援计数/在途账/熔断作废。
                    st.rescue_failures = 0;
                    st.rescue_pending = false;
                    st.rescue_fuse_until = None;
                    // F3 grounding 节奏：grounding 臂采纳后归零；增量臂 +1
                    //（漂移有界，每 COMPACT_GROUNDING_EVERY_ADOPTIONS 次
                    // 采纳强制一次全前缀校准）。
                    st.since_grounding = if was_grounding {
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
            // ④ 救援结账：本次失败若来自救援放行臂（rescue_pending 在途），
            // 计入救援连续失败；达限额 → 熔断静默 20 分钟 + 一次性注记
            // （锁外发）。常规失败不碰救援计数。
            let fuse_note: Option<&'static str> = {
                let mut states = self.compact_state.lock();
                let mut note = None;
                if let Some(st) = states.get_mut(session_key)
                    && st.rescue_pending
                {
                    st.rescue_pending = false;
                    st.rescue_failures += 1;
                    if st.rescue_failures >= COMPACT_RESCUE_FAILURE_LIMIT {
                        st.rescue_fuse_until = Some(
                            std::time::Instant::now()
                                + std::time::Duration::from_secs(COMPACT_RESCUE_FUSE_COOLDOWN_SECS),
                        );
                        st.rescue_failures = 0;
                        warn!(
                            "[AgentLoop] rescue fuse tripped for {}: {COMPACT_RESCUE_FAILURE_LIMIT} consecutive rescue failures; rescue paused for {COMPACT_RESCUE_FUSE_COOLDOWN_SECS}s",
                            session_key
                        );
                        note = Some(COMPACT_RESCUE_FUSE_NOTE);
                    }
                }
                note
            };
            if let Some(note) = fuse_note {
                self.persist_and_send_compaction_note(session_key, channel, chat_id, note)
                    .await;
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
        // /：同自动路径——UPDATE 迭代指令 + 文件操作台账注入。
        // 全量优先 + 确定性降级（同 auto 路径）；链级墙钟 deadline 已退役。
        let prefix_refs: Vec<&crate::types::ConversationTurn> = history[..new_c].iter().collect();
        // ③ 降级旗（与 auto 路径同源）：stuck 闩置位下手动 /compact 也走
        // 降级形态——用户在自救，降级请求更可能被上游受理（G1 事故形态）。
        let degrade = self
            .compact_state
            .lock()
            .get(session_key)
            .is_some_and(|st| st.stuck);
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
            degrade,
            provider.as_ref(),
            &model,
            session_key,
            observer_mgr,
        )
        .await;

        if let Ok(Some(out)) = summary {
            // ① 预算分段：消费边界统一复核（同 maybe_update_summary——
            // 全量路径 consumed = new_c 原值，幂等行为不变）。
            let new_c_eff = tool_safe_boundary(&history, out.consumed);
            instance.set_summary_cache(Some(crate::instance::SummaryCache {
                covers_up_to: new_c_eff,
                text: out.summary,
            }));
            // F3 采纳计数：grounding 臂归零，增量臂 +1（与 auto 路径同源
            // 语义；组件摘要不在 force 路径射程内）。
            {
                let mut states = self.compact_state.lock();
                if let Some(st) = states.get_mut(session_key) {
                    st.since_grounding = if grounding_now || existing_summary.is_empty() {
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
            // ③（2026-11-23 三 BUG 批 1）：force 成功后清自动压缩的暂停闩。
            // 两条暂停注记（failures 轴 / no_progress 轴）都在承诺「可手动
            // /compact 强制压缩」——force 成功即兑现：stuck/failures/
            // no_progress/last_summary_tokens 一并归零，自动压缩恢复。溢出
            // 应急链（context_length_exceeded → force_compression）同样受益：
            // 应急成功后 auto 不再被陈旧闩压住。无条目 = 无闩可清（get_mut
            // 自然跳过）。
            {
                let mut states = self.compact_state.lock();
                if let Some(st) = states.get_mut(session_key) {
                    st.stuck = false;
                    st.consecutive_failures = 0;
                    st.no_progress = 0;
                    st.last_summary_tokens = 0;
                    // ④ 救援轴同清：force 成功兑现「手动可解」，救援计数/
                    // 在途账/熔断作废。
                    st.rescue_failures = 0;
                    st.rescue_pending = false;
                    st.rescue_fuse_until = None;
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
    /// 手动 /compact 三段 LLM 可达分钟级——此前手动路径零进行中反馈，是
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
pub(crate) use crate::prompt::{EXEC_LEDGER_HEADING, FILE_LEDGER_HEADING, SUMMARY_SCHEMA_SECTIONS};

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
/// - `ledger`：宿主文件操作台账（空 = 覆盖段无文件操作）。
/// - `exec_ledger`：宿主已执行命令台账（B51；空 = 覆盖段无命令执行）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct SummaryUpdate<'a> {
    pub existing: &'a str,
    pub new_segment_turns: usize,
    pub ledger: &'a [FileOp],
    pub exec_ledger: &'a [String],
}

/// 构建摘要请求的尾部指令（batch / bare-concat / multipart 合并共用
/// 的统一定义——三种请求形态的摘要语义必须一致）。
pub(crate) fn build_summary_instruction(update: &SummaryUpdate<'_>) -> String {
    let ledger_lines: Vec<String> = update
        .ledger
        .iter()
        .map(|op| format!("- [{}] {}", op.kind, op.path))
        .collect();
    let exec_lines: Vec<String> = update
        .exec_ledger
        .iter()
        .map(|cmd| format!("- {cmd}"))
        .collect();
    crate::prompt::render_summary_instruction(
        if update.existing.is_empty() {
            None
        } else {
            Some(update.existing)
        },
        update.new_segment_turns,
        &ledger_lines,
        &exec_lines,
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

/// 收尾：schema 解析（失败回退自由文本原样，绝不炸）+ 超宽消息
/// 省略注记 + 两类台账节宿主确定性追加（「压缩后摘要含台账节」不依赖模型
/// 自觉；摘要已含对应标题则不重复；文件台账在前、命令台账在后）。空回复
/// 原样返回空——调用方的 `filter(|s| !s.is_empty())` 仍把它折叠回 None
/// （契约不变）。
pub(crate) fn finalize_summary_text(
    reply: &str,
    ledger: &[FileOp],
    exec: &[String],
    omitted: bool,
) -> String {
    let mut text = parse_structured_summary(reply).unwrap_or_else(|| reply.trim().to_string());
    if omitted && !text.is_empty() {
        text.push_str(
            "\n[Note: Some oversized messages were omitted from this summary for efficiency.]",
        );
    }
    if !ledger.is_empty()
        && !text.contains(FILE_LEDGER_HEADING)
        && let Some(section) = format_file_ledger_section(ledger)
    {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&section);
    }
    if !exec.is_empty()
        && !text.contains(EXEC_LEDGER_HEADING)
        && let Some(section) = format_exec_ledger_section(exec)
    {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&section);
    }
    text
}

/// ② 旧摘要自压（增量段预算兜底，深度 1）：旧摘要自身膨胀到把
/// [`COMPACT_INCREMENT_SEG_MAX_TOKENS`] 段预算挤光时（指令骨架本身就装
/// 不进预算），单独跑一次收缩调用——压缩旧摘要本身（合并重复条目、
/// 剔除失效状态），产出继续当 existing 用（重测指令预算 → 重打包）。
/// 产物不做 schema 结构化解析（UPDATE 指令对 existing 无 schema 要求，
/// 文本原样采信）。失败 → None（本轮增量压缩放弃，covers 不推进）。
async fn compress_existing_summary_owned(
    existing: &str,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Option<String> {
    let content = crate::prompt::render_summary_compress_prompt(existing);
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
        "summarize-existing-compress",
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
        Some(Ok(resp)) if !resp.content.trim().is_empty() => Some(resp.content),
        Some(Ok(_)) => None,
        Some(Err(e)) => {
            warn!(
                "[AgentLoop] 旧摘要自压失败（增量压缩本轮放弃，history 不折叠）: {}",
                e
            );
            None
        }
        None => None,
    }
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
    // 结构化 schema 指令（UPDATE 语义/旧摘要/台账都在指令里——旧摘要
    // 不再前置拼接，单源 [`build_summary_instruction`]）。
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
/// **触发条件（调用方把关）**：全量单请求已失败且错误被
/// [`nemesis_utils::llm_error_class::is_context_overflow`] 判为「确定性装
/// 不下」——只有真实上下文超限才进这里（设置线 ≠ LLM 真实窗口，超线
/// 不代表超窗，因此全量永远先试，见 [`summarize_prefix_owned`]）。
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
/// 支撑不了此对话，诚实失败（调用方按既有失败语义本轮放弃）。
///
/// 切分点 = 对半（与旧 multipart 相同）；悬空 tool_calls 剥离/tool 输出
/// 过滤等 wire 形态由 [`summarize_batch_owned`] 单源保证。
pub(crate) async fn summarize_cascade_owned(
    system_msg: Option<&LlmMessage>,
    messages: &[&crate::types::ConversationTurn],
    update: &SummaryUpdate<'_>,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<String, String> {
    let mid = messages.len() / 2;
    let part1 = &messages[..mid];
    let part2 = &messages[mid..];

    // UPDATE 语义挂在第二次调用（较新的一半——新增段尾部必在其中，指令里
    // 的「末尾约 N 条」按 part2 长度钳位）；第一次保持 fresh 常规摘要。
    // 台账两半都注入：Files/命令台账必须出现在最终摘要里，不依赖
    // 分片运气。
    let part1_update = SummaryUpdate {
        existing: "",
        new_segment_turns: 0,
        ledger: update.ledger,
        exec_ledger: update.exec_ledger,
    };
    let part2_update = SummaryUpdate {
        existing: update.existing,
        new_segment_turns: update.new_segment_turns.min(part2.len()),
        ledger: update.ledger,
        exec_ledger: update.exec_ledger,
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
    // Trailing instruction（结构化 schema + UPDATE/台账上下文，单源
    // build_summary_instruction——prefix 字节不变纪律只覆盖前面的覆盖段，
    // 尾部指令文本可随迭代语义演进）。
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
/// 折叠覆盖面推进边界：增量路径预算段装多少折多少，剩余新增轮次留观
/// （留在逐字尾巴）下一轮接力；切片因此**永不单调增长**。
///
/// `consumed` 是 `messages`（=`history[..new_c]`）坐标上的切片末端
/// （半开上界）：全量路径恒 `messages.len()`（全部消费，行为与旧形态
/// 等价）；增量路径 ∈ `(切片起点, messages.len()]`。
#[derive(Debug)]
pub(crate) struct SummarizeOutcome {
    pub summary: String,
    pub consumed: usize,
}

/// 增量段预算打包（④ 预算分段纯函数）。
///
/// 从**旧侧**（切片头部）向新侧累积打包：每轮把最旧的可装段折掉、边界
/// 推进，装不下的新侧轮次留观——新轮离逐字尾巴最近，留在活上下文里
/// 语义最安全，且留观轮下轮仍在新切片里继续被消费（从旧侧打包保证
/// 先来先折，无饿死）。方向反了（从新侧打包）会饿死旧轮：每轮都先装
/// 最新的，边界推进不动，切片退化回「只涨不折」的旧病。
///
/// 返回 `(段成员, 段末切片索引+1)`。段内首条无条件收——「空段」只可能
/// 来自空 `valid`（非空 valid 恒产出非空段，永不空段是防零折叠卡死的
/// 防线）；旧摘要膨胀的自压兜底判据（骨架占段预算过半）在上层。
fn pack_incremental_segment<'a>(
    valid: &'a [(&'a crate::types::ConversationTurn, usize)],
    instruction_tokens: usize,
    seg_budget: usize,
) -> (Vec<&'a crate::types::ConversationTurn>, Option<usize>) {
    let avail = seg_budget.saturating_sub(instruction_tokens);
    let mut seg: Vec<&crate::types::ConversationTurn> = Vec::new();
    let mut consumed_end: Option<usize> = None;
    let mut acc = 0usize;
    for (turn, slice_idx) in valid {
        let t = crate::session::estimate_tokens(&turn.content);
        // 段内首条无条件收（对应尾巴首条无条件保留语义）：哪怕单条就超
        // avail 也收进段——「空段 + 非空 valid」形状永不出现（零折叠
        // 卡死防线）；单条巨轮的体积由降级形态 clip 兜底，超窗口巨轮由
        // 上层 oversized 守卫在进入打包前筛除。
        if !seg.is_empty() && acc + t > avail {
            break;
        }
        acc += t;
        consumed_end = Some(slice_idx + 1);
        seg.push(turn);
    }
    (seg, consumed_end)
}

/// ③ 降级形态单轮内容截断（纯函数）：头尾各留
/// [`COMPACT_DEGRADE_CLIP_CHARS`] 字符，中间以注记标明截断量。
/// 短于 2×clip 的内容原样返回（字节不变）。字符按 chars 计（CJK 安全）。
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

/// Summarize a contiguous prefix of the conversation, merging any existing
/// summary.
///
/// Summarizes **all** of `messages` (no internal "keep last N" step) — the
/// caller has already chosen the verbatim tail boundary (token budget,
/// legacy K_TARGET count fallback), so every
/// message passed in is meant to be folded into the summary. Keeping a "last N"
/// here would leave a gap between the summary and the verbatim tail. Reuses the
/// batch machinery; merges `existing_summary` (which covers messages
/// before this prefix) into the result.
///
/// prefix-reuse: the summary request is built as
/// `[system,...original covered messages..., instruction]` — the same leading
/// messages the main loop sends (byte-equal per message), so the provider's
/// warm KV prefix from the last routed request is REUSED rather than
/// invalidated ("genuine prefix" principle). The old
/// form (single bare user message with `role: content` text concatenation)
/// shared no prefix with real requests and destroyed structure (tool_calls
/// flattened to text).
///
/// Returns `Ok(Some(outcome))` if a non-empty summary was produced,
/// `Ok(None)` if nothing worth folding (无可摘要内容/增量路径诚实折叠），
/// `Err(reason)` on LLM failure。**Ok(None)/Err 都不允许调用方推进
/// covers_up_to**：（a）前缀里没有可摘要的 user/assistant 内容 →
/// Ok(None)；（b）摘要 LLM 调用失败 → Err（原因文本原样上抛，调用方
/// 用于失败注记——摘要静默失败修复：此前 batch 失败返回空字符串，
/// multipart 拿两段空串去 merge，merge 模型回"你没把摘要贴给我"，这段
/// **失败回复**被当摘要存进 store、covers 照常推进——被折叠的上下文
/// 静默丢失。现在失败一路传播，调用方保持原 history 不折叠并 warn。）
///
/// **全量路径形态（2026-12-18 改造）**：恒先发一次**单请求全量摘要**
/// （prefix_reuse=true → 结构化 batch；false → bare 拼接旧形态）；仅当
/// 错误被 [`nemesis_utils::llm_error_class::is_context_overflow`] 判定为
/// 「上下文超限」（设置线 ≠ LLM 真实窗口，超线不代表装不下——能不能
/// 行只有发一次才知道）才降级[`summarize_cascade_owned`] 级联二次摘要
/// （前半 fresh 摘要 + 前半摘要文本与后半原文合并再摘，2 次调用，单一
/// 连贯产物）。其他失败（超时/网络/空输出）不降级——内层
/// with_one_retry/空输出升档已重试过，仍失败则原文本上抛本轮放弃
/// （服务器忙/网络断时拆两半发照样失败，还多烧调用）。旧「>10 条前置
/// 分批 3 调用」形态删除。
///
/// per-model switch: `prefix_reuse == false` falls back to the
/// pre shape (`summarize_bare_concat_owned`) — per-model config
/// `summarizer_prefix_reuse: false`, for cheap summarizer models that break
/// the assumed warm KV prefix. Default (true) keeps the prefix-reuse shape.
///
/// `grounding = true`（F3，层解耦重构）强制走全前缀路径（现行 batch
/// 形态，字节不变）——增量链每
/// [`COMPACT_GROUNDING_EVERY_ADOPTIONS`] 次采纳后的定期校准轮。
/// `grounding = false` 且 existing 摘要非空且确有新增切片
/// （`new_segment_turns > 0`）时走**增量 UPDATE 链**：只摘新增切片
/// （= `messages` 末 `new_segment_turns` 条），按
/// [`COMPACT_INCREMENT_SEG_MAX_TOKENS`] 预算从旧侧打包成**单段**请求
/// （装不下剩余轮次留观，[`SummarizeOutcome`] 的 `consumed` 如实上报
/// 实际消费边界——G1 事故「切片越滚越大」的根断：预算分段取代旧的
/// 「≤10 条单发 / 否则对半两段顺序链」，对半链的 tail 恒死整链丢弃
/// 不再存在）。wire 用单条 user 消息对话体数据化形态（复用 bare-concat
/// 串接）——切片可能以 assistant 开头，结构化多消息 wire 会
/// assistant-first 400。
///
/// `degrade = true`（③ 降级形态，stuck 闩置位下的尝试/救援恒走）：
/// 段内每条轮次内容头尾各留 [`COMPACT_DEGRADE_CLIP_CHARS`] 字符、中间
/// 注记截断——上游对大请求 hang 的兜底形态（G1 事故：88K 字符段恒死，
/// 降级后请求体积有界）。
///
/// 调用代价：正常采纳 1 次；全量路径常态 1 次（单请求全量），确定性
/// 超限才降级 +2 次（级联二次摘要）；旧摘要膨胀挤压段预算时 +1 次自压
/// （深度 1，见 [`compress_existing_summary_owned`]）。
pub(crate) async fn summarize_prefix_owned(
    messages: &[&crate::types::ConversationTurn],
    existing_summary: &str,
    new_segment_turns: usize,
    context_window: usize,
    prefix_reuse: bool,
    grounding: bool,
    degrade: bool,
    provider: &dyn LlmProvider,
    model: &str,
    session_key: &str,
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
) -> Result<Option<SummarizeOutcome>, String> {
    // 文件操作台账——对传入的完整前缀聚合（调用方传的是
    // history[..new_c]，旧摘要已覆盖段天然在内 → 台账随迭代累积）。
    // 增量路径同样用全前缀台账（指令里带全量，模型把增量并入 Files 节；
    // [`finalize_summary_text`] 按标题去重不重复追加）。
    let ledger = collect_file_ops_ledger(messages);
    // 命令台账（B51）：同前缀聚合语义，与文件台账同流。
    let exec = collect_exec_ledger(messages);
    let max_msg_tokens = summarizer_max_msg_tokens(context_window);

    // 增量路径（F3）：existing 非空 + 非 grounding 轮 + 确有新增切片。
    let use_incremental = !grounding && !existing_summary.is_empty() && new_segment_turns > 0;
    if use_incremental {
        let slice_start = messages.len().saturating_sub(new_segment_turns);
        let slice = &messages[slice_start..];
        // valid 带切片坐标收集（超限轮记坐标不注记——只有实际消费的
        // 范围才可能注记省略，留观轮未折叠不该被当作「已省略」）。
        let mut valid: Vec<(&crate::types::ConversationTurn, usize)> = Vec::new();
        let mut oversized_idx: Vec<usize> = Vec::new();
        for (i, m) in slice.iter().enumerate() {
            if m.role != "user" && m.role != "assistant" {
                continue;
            }
            if crate::session::estimate_tokens(&m.content) > max_msg_tokens {
                oversized_idx.push(i);
                continue;
            }
            valid.push((m, i));
        }
        if valid.is_empty() {
            // auto 路径的空转前缀闸（[`summarize_advance_worthwhile`]，
            // 同谓词）保证增量切片必有 valid 消息——到这里只可能是 force
            // 路径撞上全 tool 切片。tool 往返本就不进摘要窗口（batch 路径
            // 同款过滤），携带旧摘要原样前进 covers = 零调用诚实折叠。
            return Ok(Some(SummarizeOutcome {
                summary: existing_summary.to_string(),
                consumed: slice.len(),
            }));
        }

        // 段预算基线：先按全部 valid 构造一次 UPDATE 指令，测得指令骨架
        // 开销（旧摘要全文 + schema 后缀 + 台账——不随段大小变化的固定
        // 部分近似）。
        let mut instruction = build_summary_instruction(&SummaryUpdate {
            existing: existing_summary,
            new_segment_turns: valid.len(),
            ledger: &ledger,
            exec_ledger: &exec,
        });
        let mut instruction_tokens = crate::session::estimate_tokens(&instruction);

        // ② 旧摘要自压兜底（深度 1）：骨架吃掉段预算过半 = 旧摘要膨胀
        // 病态（正常骨架几百 tok）——不收缩则段内装不下几轮，折叠效率
        // 崩塌且膨胀摘要随每轮 UPDATE 继续滚大。触发判据是骨架占预算
        // 比例而非「段空」：pack 层首条无条件收语义下非空 valid 恒产出
        // 非空段（永不空段是防零折叠卡死的防线），段空只可能来自
        // valid 空（上文已返回）。
        let mut compressed: Option<String> = None;
        if instruction_tokens * 2 > COMPACT_INCREMENT_SEG_MAX_TOKENS {
            warn!(
                target: "compact",
                "增量压缩指令骨架 {} tok 占段预算 {} 过半，旧摘要自压兜底",
                instruction_tokens,
                COMPACT_INCREMENT_SEG_MAX_TOKENS
            );
            let shrunk = match compress_existing_summary_owned(
                existing_summary,
                provider,
                model,
                session_key,
                observer_manager.clone(),
            )
            .await
            {
                Some(s) => s,
                None => {
                    // 自压失败（内部已 warn）——旧 `?` 传播语义保持：本轮
                    // 放弃，无失败原因上抛（调用方按「未产出」处理）。
                    return Ok(None);
                }
            };
            instruction = build_summary_instruction(&SummaryUpdate {
                existing: &shrunk,
                new_segment_turns: valid.len(),
                ledger: &ledger,
                exec_ledger: &exec,
            });
            instruction_tokens = crate::session::estimate_tokens(&instruction);
            if instruction_tokens * 2 > COMPACT_INCREMENT_SEG_MAX_TOKENS {
                // 自压后骨架仍过半（病态：巨型台账/压缩产长文）——诚实
                // 放弃本轮，不硬发超预算请求。
                warn!(target: "compact", "旧摘要自压后骨架仍占段预算过半，增量压缩本轮放弃");
                return Ok(None);
            }
            compressed = Some(shrunk);
        }
        let existing_for_call: &str = compressed.as_deref().unwrap_or(existing_summary);

        // ① 预算打包单段（从旧侧向新侧累积；装不下的新侧轮留观——离
        // 尾巴最近、下轮接力语义最安全）。
        let (seg, consumed_end) =
            pack_incremental_segment(&valid, instruction_tokens, COMPACT_INCREMENT_SEG_MAX_TOKENS);

        // omitted 只对已消费范围成立。
        let consumed_end_idx = consumed_end.unwrap_or(0);
        let omitted = oversized_idx.iter().any(|&i| i < consumed_end_idx);

        // ③ 降级形态：stuck 闩置位下的尝试/救援恒走——段内每轮头尾截断，
        // 请求体积有界（G1 事故 88K 字符段恒死的兜底形态）。
        let degraded_turns: Vec<crate::types::ConversationTurn> = if degrade {
            warn!(
                target: "compact",
                "增量压缩降级形态（{} 轮 × 头尾各 {} 字符）",
                seg.len(),
                COMPACT_DEGRADE_CLIP_CHARS
            );
            seg.iter()
                .map(|t| crate::types::ConversationTurn {
                    content: degraded_turn_content(&t.content, COMPACT_DEGRADE_CLIP_CHARS),
                    ..(**t).clone()
                })
                .collect()
        } else {
            Vec::new()
        };
        let seg_refs: Vec<&crate::types::ConversationTurn> = if degrade {
            degraded_turns.iter().collect()
        } else {
            seg.clone()
        };

        let running = match summarize_bare_concat_owned(
            "summarize-increment",
            &seg_refs,
            &SummaryUpdate {
                existing: existing_for_call,
                new_segment_turns: seg_refs.len(),
                ledger: &ledger,
                exec_ledger: &exec,
            },
            provider,
            model,
            session_key,
            observer_manager,
        )
        .await
        {
            Ok(r) => r,
            Err(reason) => {
                // 增量段 LLM 失败——原因透传（内层 with_one_retry/升档已
                // 重试过；错误文本供调用方失败注记）。
                return Err(reason);
            }
        };
        let folded = finalize_summary_text(&running, &ledger, &exec, omitted);
        if folded.is_empty() {
            return Ok(None);
        }
        return Ok(Some(SummarizeOutcome {
            summary: folded,
            consumed: slice_start + consumed_end_idx,
        }));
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
        ledger: &ledger,
        exec_ledger: &exec,
    };

    // the system prompt anchoring the prefix. `messages` is
    // history[..new_c]; history[0] is the system turn — include it verbatim
    // (WITHOUT the summary block the main loop appends: that would leak the
    // old summary into the prefix and change it between rounds)。全量
    // 优先/级联降级两形态共用。
    let system_msg: Option<LlmMessage> = messages
        .first()
        .filter(|m| m.role == "system")
        .map(|m| conversation_turn_to_llm_message(m));

    // 全量优先：恒先走单请求（prefix_reuse=true → 结构化 batch；false →
    // bare 拼接旧形态）。旧「>10 条前置分批」删除——设置线 ≠ LLM 真实
    // 窗口，超线不代表装不下，全量能不能行只有发一次才知道（三方实现同
    // 款形态：单请求全量，真实超窗才降级）。
    let first_attempt = if !prefix_reuse {
        // old shape — single bare user message, no structure.
        summarize_bare_concat_owned(
            "summarize-bare-concat",
            &valid_messages,
            &update,
            provider,
            model,
            session_key,
            observer_manager.clone(),
        )
        .await
    } else {
        summarize_batch_owned(
            system_msg.as_ref(),
            &valid_messages,
            &update,
            provider,
            model,
            session_key,
            observer_manager.clone(),
        )
        .await
    };

    // 失败分类（确定性降级）：仅「上下文超限」类错误（is_context_overflow
    // 单一真相源词表）才降级级联二次摘要；超时/网络/空输出等先在内层
    // with_one_retry/升档重试过，仍失败则本轮放弃（不降级——服务器忙/
    // 网络断时拆两半发照样失败，还多烧调用）。
    let final_summary = match first_attempt {
        Ok(s) => s,
        Err(reason) => {
            if !nemesis_utils::llm_error_class::is_context_overflow(&reason) {
                return Err(reason);
            }
            warn!(
                "[AgentLoop] 全量摘要上下文超限（{}）；降级级联二次摘要（前半摘要 + 后半原文，2 次调用）for {}",
                truncate_reason_for_note(&reason),
                session_key
            );
            match summarize_cascade_owned(
                system_msg.as_ref(),
                &valid_messages,
                &update,
                provider,
                model,
                session_key,
                observer_manager,
            )
            .await
            {
                Ok(s) => s,
                Err(cascade_reason) => {
                    warn!(
                        "[AgentLoop] 级联二次摘要也失败（{}）；summary NOT produced, history stays unfolded",
                        truncate_reason_for_note(&cascade_reason)
                    );
                    return Err(cascade_reason);
                }
            }
        }
    };

    // 收尾：schema 解析/回退 + 省略注记 + 台账节（单点，全量/级联两条
    // 路径共用同一收尾，不会漂移）。全量路径的消费边界 =
    // 整个 messages（covers 推进到 new_c 原值；tool_safe 幂等复核在调用方）。
    let folded = finalize_summary_text(&final_summary, &ledger, &exec, omitted);
    if folded.is_empty() {
        return Ok(None);
    }
    Ok(Some(SummarizeOutcome {
        summary: folded,
        consumed: messages.len(),
    }))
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
