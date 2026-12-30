//! Model capability tier (small-model-tool-robustness plan, a).
//!
//! A per-model size/capability classification that drives tool-set size,
//! validation-retry budget, and format-repair gating. Stored on each model
//! entry in `config.json` as `model_tier` (default `"auto"`).
//!
//! 2026-11-28 auto 检测退役（用户拍板「不管什么模型默认都是 big」）：名字/
//! 参数量启发式把强模型误判成小档是设计原则点名的不可恢复方向，且事后
//! 无法由模型自救（demo glm-5.3-flash 实证——auto 误判 mini，惰性供给折叠
//! schema 后纯文字解锁指令对 schema 权威模型失效，三轮 validation 烧尽
//! 停轮）。`Auto`（显式 `"auto"` 或字段缺席）统一直落 [`ModelTier::Big`]；
//! 显式 `mini`/`normal`/`big` 照旧采信（用户最大）。[`detect_tier`] 检测链
//! 保留为 pub 纯函数（历史回归测试锚定），解析路径不再消费。

use serde::{Deserialize, Serialize};

/// User-facing tier. `Auto`（显式 `"auto"` 或字段缺席）= 默认 big 档
/// （2026-11-28 检测退役，见模块文档）；`mini`/`normal`/`big` 为显式用户
/// 指定，原样采信（"user knows best"）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    #[default]
    Auto,
    /// Small model (~9B–35B). Restricted core toolset, generous retry budget,
    /// format-repair layer enabled.
    Mini,
    /// Medium model (~70B–120B+). Mid toolset.
    Normal,
    /// Large model (200B+ or cloud flagship). Full toolset, minimal retry.
    Big,
}

impl ModelTier {
    pub fn is_auto(self) -> bool {
        matches!(self, ModelTier::Auto)
    }

    /// Resolve a (possibly `Auto`) tier. Explicit (non-Auto) tiers always
    /// pass through unchanged; `Auto` maps straight to [`ModelTier::Big`]
    /// （2026-11-28 检测退役，见模块文档——不再按名字/参数量猜测）。
    pub fn resolve(self) -> ModelTier {
        match self {
            ModelTier::Auto => ModelTier::Big,
            other => other,
        }
    }

    /// validation-retry budget for this tier — how many consecutive
    /// schema-violating tool calls to tolerate before stopping the loop.
    /// Smaller models get more rope, since they stumble more often.
    ///
    /// Big 1→2（P2C，双端真机根修）：并行工具调用批
    /// （单次 LLM 响应多个 tool_calls）已成常态，批内每个畸形调用各 +1——
    /// budget=1 时首个坏调用即停轮，模型从未见到结构化错误回灌就终结
    /// （glm 单响应 2 个 exec 调用全错，第一发就烧光预算）。2 给
    /// 强模型一次「看到错误 → 下轮自纠」的机会；真正的死循环仍由
    /// turn_guard ⑥ 兜底，不会因放宽预算而空转。停止判定为严格大于：
    /// 第 budget+1 个连续畸形调用才终局，预算内每个畸形调用各换一次
    /// 带回灌的自纠轮（BUG-20261220-003 落实本承诺）。
    pub fn validation_retry_budget(self) -> u32 {
        match self {
            ModelTier::Mini => 3,
            ModelTier::Normal => 2,
            ModelTier::Big => 2,
            ModelTier::Auto => 2, // pre-resolution fallback; resolve() first
        }
    }
}

impl std::fmt::Display for ModelTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            ModelTier::Auto => "auto",
            ModelTier::Mini => "mini",
            ModelTier::Normal => "normal",
            ModelTier::Big => "big",
        };
        write!(f, "{}", s)
    }
}

/// Hints gathered by the auto-detection chain. All optional; detection is
/// best-effort. (b will extend this with backend-metadata and probe
/// results.)
#[derive(Debug, Clone, Default)]
pub struct TierHint {
    /// Full model identifier, e.g. `"vendor/qwen3-30b-a3b"`.
    pub full_model: Option<String>,
    /// User-provided real name, e.g. `"Qwen3-30B-A3B"` (when the alias is
    /// opaque, e.g. `astron-code-latest`).
    pub real_name: Option<String>,
    /// User-provided explicit parameter size in billions.
    pub size_b: Option<u32>,
}

/// Best-effort auto detection. Priority: explicit size → size marker in
/// real_name/full_model → provider/family keywords → default Big.
pub fn detect_tier(hint: &TierHint) -> ModelTier {
    if let Some(b) = hint.size_b {
        return tier_from_size_b(b);
    }
    for name in [hint.real_name.as_deref(), hint.full_model.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(b) = parse_size_marker(name) {
            return tier_from_size_b(b);
        }
    }
    for name in [hint.real_name.as_deref(), hint.full_model.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(t) = detect_tier_from_keywords(name) {
            return t;
        }
    }
    ModelTier::Big
}

/// Size buckets per the user's spec: mini 9–35B, normal 70–120B+, big 200B+.
/// (Values ≤ 8B also count as Mini — the very-small edge of the range.)
pub fn tier_from_size_b(b: u32) -> ModelTier {
    match b {
        0..=39 => ModelTier::Mini,
        40..=199 => ModelTier::Normal,
        _ => ModelTier::Big,
    }
}

/// Parse a parameter-size marker like `"30b"`, `"9b"`, `"120b"` from anywhere in
/// a model name (case-insensitive). Returns size in whole billions (rounded
/// down). Handles fractional values like `"1.5b"`.
pub fn parse_size_marker(s: &str) -> Option<u32> {
    let re = regex::Regex::new(r"(\d+(?:\.\d+)?)\s*b\b").ok()?;
    let lower = s.to_lowercase();
    let c = re.captures(&lower)?;
    let n: f64 = c.get(1)?.as_str().parse().ok()?;
    Some(n as u32)
}

/// `model_list` 条目定位（统一定义）：active 别名对 `model_name`
/// / `model` 字段的匹配。层序（与 nemesis-config `model_ref_eq` doc 家族
/// 口径恒等，改层序必须两端同步）：**精确 name → 精确 model → CI name →
/// CI model → bare-suffix → bare-CI**（每层全数组扫完才进下一层；同层内
/// 按数组序先到先得——两个仅大小写不同的条目是合法配置形态，精确层先行
/// 保住区分能力；同层内 name 字段全数组先于 model 字段，BUG-20261119-210）。
///
/// BUG-20261119-210（层内顺序分叉）：旧实现是**条目优先**——
/// `matches_exact = name==alias || full==alias` 整条数组扫完才进 CI 层，
/// 条目内 name/model 任一命中即返回该条目。nemesis-config 装配族四站点
/// （`resolve_model_config`/`get_model_by_model_name`/`find_model_by_name`/
/// `get_model_by_name`）则全部是 **name-first-across-entries**——model_name
/// 字段在全部条目上先扫完，才轮到 model 字段。交叉别名配置形态（合法：
/// Dashboard 允许 model_name ≠ 裸名）下两面命中**不同条目**：
/// `[{model_name:"fast-alias", model:"glm-4.7"}, {model_name:"glm-4.7",
/// model:"zhipu/glm-4.7"}]` 查 "glm-4.7"——本函数命中条目 0（model 字段
/// 交叉命中）、装配族命中条目 1（name 层精确）→ per-model 九键族
/// （tier/vision/timeout/…）读条目 0、provider 构造读条目 1，用户在
/// "glm-4.7" 条目上的显式配置（model_tier/vision/…）静默错位——
/// BUG-20261119-207 消灭的「同 ref 两族判定分裂」家族的层内顺序残余
/// （207 只同步了 bare-suffix 层的存在性，未同步层内顺序）。
///
/// CI 兜底层（BUG-20261119-192：BUG-20261117-077 修复了 nemesis-config 查找族四站点，漏扫本函数——
/// 活跃别名手打大小写变体（`Zhipu/GLM-4.7`）时解析面
/// （`resolve_model_config`）CI 命中条目全通，而 tier / vision /
/// timeout / max_output_tokens / context_window / compact_context_tokens /
/// reasoning_effort / summarizer_prefix_reuse / display_model 九键全走本
/// 函数 miss → 用户显式 per-model 配置（model_tier=mini、vision=no 等）
/// 静默失效落默认）。
///
/// 为什么需要 bare-suffix：活 gateway 的 active_model 是剥前缀裸名
/// （provider_resolver `resolve_from_model_config` 对含 '/' 的 model 切尾段；
/// CLI `model add --default` 写的 `agents.defaults.llm` 也是裸名，两条路在此
/// 汇合）。自定义别名条目（`model_name` ≠ 裸名，Dashboard 加模型表单允许）
/// 在纯精确匹配下全族失联——per-model 键（tier / vision / context_window /
/// compact_context_tokens / …）静默回落默认。真浏览器 E2E 实证：
/// `context_window: 131072` 被无视、压缩观测落价目表值。bare-suffix 语义与
/// `nemesis_data` 价目表 lookup 的第 3 级对齐；多条目同裸名按数组序先到先得
/// （与精确匹配、价目表一致）。
/// `pub`：nemesis-config 的 `resolve_active_timeout_secs`（recovery 外层
/// 包裹超时跟随 provider 请求超时）复用同款条目查找口径——活跃条目定位
/// 单一真相源，per-model 键解析不各行其是。
pub fn find_model_entry<'a>(
    cfg: &'a serde_json::Value,
    active_alias: &str,
) -> Option<&'a serde_json::Value> {
    let arr = cfg.get("model_list")?.as_array()?;
    let bare = active_alias.rsplit('/').next().unwrap_or(active_alias);
    let matches_name = |m: &serde_json::Value, ci: bool| {
        let name = m.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
        if ci {
            name.eq_ignore_ascii_case(active_alias)
        } else {
            name == active_alias
        }
    };
    let matches_full = |m: &serde_json::Value, ci: bool| {
        let full = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
        if ci {
            full.eq_ignore_ascii_case(active_alias)
        } else {
            full == active_alias
        }
    };
    // BUG-20261119-192：CI 兜底层（BUG-20261117-077 家族口径对齐）。
    let matches_bare = |m: &serde_json::Value| {
        let full = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
        full.rsplit('/').next().unwrap_or(full) == bare
    };
    let matches_bare_ci = |m: &serde_json::Value| {
        let full = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
        full.rsplit('/')
            .next()
            .unwrap_or(full)
            .eq_ignore_ascii_case(bare)
    };
    // 六层顺序 = nemesis-config 装配族四站点的恒等形态（每层全数组扫完
    // 才进下层；同层内条目序先到先得）。
    arr.iter()
        .find(|m| matches_name(m, false))
        .or_else(|| arr.iter().find(|m| matches_full(m, false)))
        .or_else(|| arr.iter().find(|m| matches_name(m, true)))
        .or_else(|| arr.iter().find(|m| matches_full(m, true)))
        .or_else(|| arr.iter().find(|m| matches_bare(m)))
        .or_else(|| arr.iter().find(|m| matches_bare_ci(m)))
}

/// Resolve the capability tier for the active model in a `config.json` Value.
///
/// Looks up `model_list[]` for the entry matching `active_alias` (by
/// `model_name` or `model`, bare-suffix 回落见 [`find_model_entry`]), reads its
/// `model_tier`：显式 `mini`/`normal`/`big` 采信，`auto`/字段缺席 = Big
/// （2026-11-28 检测退役——`model_size_b`/`real_name` 保留为展示元数据，
/// 不再参与解析）。Returns `Big` if the model can't be found.
///
/// 读取端容忍（BUG-20261201-125）：trim + 大小写折叠后再解析——手改
/// config 的 `"Mini"` / `" MINI "` 是用户显式意图，不得在读取端当垃圾
/// 静默丢档（同族先例：[`resolve_reasoning_effort`] 的 BUG-20261113-151、
/// vision 钉死值宽容解析 `parse_vision_pin`、[`is_image_protocol`]——
/// 写入侧恒 canonical（CLI/WSAPI fail-loud 拒非 canonical 输入），读取端
/// 是手改 config 的唯一归一层）。归一后仍非法（`"foo"`）照旧落 Big
/// （检测退役口径：值非法 = Big）；非字符串类型（数字/布尔）同走非法臂。
pub fn resolve_active_tier(cfg: &serde_json::Value, active_alias: &str) -> ModelTier {
    find_model_entry(cfg, active_alias)
        .and_then(|entry| entry.get("model_tier"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .and_then(|s| serde_json::from_value::<ModelTier>(serde_json::Value::String(s)).ok())
        .unwrap_or_default()
        .resolve()
}

/// Resolve the per-model output token cap (`max_output_tokens`) for the active
/// model alias, by looking up `model_list[]` for the matching entry (by
/// `model_name` or `model`) and returning its `max_output_tokens` field. `None`
/// when the entry isn't found, the field is absent, or the value is 0/negative
/// — the caller falls back to a default.
///
/// Lets each model declare its real output ceiling so the agent requests
/// `max_tokens = cap` instead of a one-size-fits-all default: large files that
/// fit within the model's real cap write in one shot instead of truncating.
/// Pure (no IO); `AgentLoop::current_max_tokens` reads config.json fresh and
/// hands the parsed value here. Mirrors [`resolve_active_tier`].
///
/// 0/负值按缺席处理（`.filter(|v| *v > 0)`，与 resolver
/// 家族 `resolve_context_window`/`resolve_agents_default_max_tokens` 等同款）。
/// 缺 filter 时 Some(0) 经 run_loop `unwrap_or(DEFAULT_MAX_TOKENS)` 直达请求体
/// `max_tokens: 0`（provider 400 要求 ≥1，agent 全瘫且伪装成模型故障）；
/// openai_compat bare lane（`model_card_semantics`）更把负数以 Option<i64>
/// 原样透传——消费侧 config_watch 的 `u32::try_from` 只堵负数与超 u32 值域，
/// 0 仍穿透，故在 resolver 层统一收口。
pub fn resolve_max_output_tokens(cfg: &serde_json::Value, active_alias: &str) -> Option<i64> {
    find_model_entry(cfg, active_alias)?
        .get("max_output_tokens")
        .and_then(|v| v.as_i64())
        .filter(|v| *v > 0)
}

/// （机制加固）：resolve `agents.defaults.max_tool_iterations`
/// from config.json. Mirrors the fresh-read resolver family
/// ([`resolve_max_output_tokens`] et al.): None = key absent / config not a
/// JSON object — caller falls back to the startup value. Negative values are
/// passed through unmolested; the consumer (run_loop organ 1) already maps
/// <=0 to "unlimited".
///
/// BUG-20261117-085：上界 `u32::MAX` 闸（消费侧 `n as u32`）——越域值
/// 按「未设」（None）回落启动值，拒绝裸 `as u32`。截断是语义反转：
/// 2^32 → 0 → 消费侧判「不限」（用户设上限反而得到无限轮次），同族
/// 惯例先例：BUG-20261114-055（model_size_b 越域按 None）。
pub fn resolve_max_tool_iterations(cfg: &serde_json::Value) -> Option<i64> {
    cfg.get("agents")
        .and_then(|v| v.get("defaults"))
        .and_then(|v| v.get("max_tool_iterations"))
        .and_then(|v| v.as_i64())
        // 负值（≤0=不限）照透传：负数天然 ≤ u32::MAX，只拦上界越域。
        .filter(|v| *v <= u32::MAX as i64)
}

/// （无人值守）：`agents.defaults.max_output_ceiling` 缺席
/// 时的默认封顶（256K——覆盖主流思考型模型单轮烧穿量级的稳妥上限）。
pub const MAX_OUTPUT_CEILING_DEFAULT: u64 = 262_144;

/// 翻倍阶梯封顶解析（nemesis-agent loop 翻倍阶梯的统一定义）。
/// `agents.defaults.max_output_ceiling`，0 / 缺席 / 非法（负数、非数字）→
/// 默认 [`MAX_OUTPUT_CEILING_DEFAULT`]（0 不表示「不限」——翻倍阶梯没有
/// 不限形态，封顶失守 = 成本无界，惯例与 `max_tool_iterations` 0=不限相反）。
pub fn resolve_max_output_ceiling(cfg: &serde_json::Value) -> u64 {
    cfg.get("agents")
        .and_then(|v| v.get("defaults"))
        .and_then(|v| v.get("max_output_ceiling"))
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)
        .unwrap_or(MAX_OUTPUT_CEILING_DEFAULT)
}

/// 主轮 max_tokens 最终回退值（条目 `max_output_tokens` 与
/// `agents.defaults.max_tokens` 均未声明时）。：旧值 8192 是
/// 小模型时代遗产——思考型模型思考 token 计入 max_tokens + agent 大参数
/// 工具调用必然撞顶（max-tokens-8192截断撞顶复发，
/// 同根因已爆发过一次并预言复发）。64K 起步，条目仍可按
/// per-model `max_output_tokens` 覆盖。
pub const DEFAULT_MAX_TOKENS: i64 = 65_536;

/// `agents.defaults.max_tool_iterations` 迭代闸缺省值。2026-11-23 拍板：
/// 缺省 **0 = 不限**（原缺省 100——长任务撞顶 grace+暂停中断现场，用户
/// 裁决改为不限）。注意与 [`DEFAULT_MAX_TOKENS`] 的 0/负=无效语义相反：
/// 迭代闸的 0 是合法的「不限」形态，无界护栏由 turn_guard 循环检测 +
/// estop + 各预算保险丝承担。单一真相源：`nemesis-config` 的 serde
/// default 与 nemesis-migrate 迁移骨架（fresh-write 路径）均引用本常量，
/// 两条全新安装路径（onboard 模板 / OpenClaw 迁移）不得分叉
/// （BUG-20261120-016 同族——迁移骨架 100 旧值在拍板后漏同步）。
pub const DEFAULT_MAX_TOOL_ITERATIONS: i64 = 0;

/// `agents.defaults.max_tokens` 解析（主轮回退链第二级：条目
/// `max_output_tokens` > 本键 > [`DEFAULT_MAX_TOKENS`]）。缺席 / 0 / 负数
/// = 未声明（None），由调用方继续回退。
pub fn resolve_agents_default_max_tokens(cfg: &serde_json::Value) -> Option<i64> {
    cfg.get("agents")
        .and_then(|v| v.get("defaults"))
        .and_then(|v| v.get("max_tokens"))
        .and_then(|v| v.as_i64())
        .filter(|n| *n > 0)
}

/// `agents.defaults.pre_pause_probe.timeout_secs`
/// 缺席 / 0 / 非法时的默认墙钟（240s——热缓存 cargo check 数秒级，冷启动
/// 大仓留足余量；不设上限内「不限」形态，探针必须中止有界）。
pub const PRE_PAUSE_PROBE_DEFAULT_TIMEOUT_SECS: u64 = 240;

/// 预算暂停前编译探针的解析结果（统一定义
/// [`resolve_pre_pause_probe`] 的返回类型）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrePauseProbeSettings {
    /// 默认开（诚实树状态注记是默认体验）。
    pub enabled: bool,
    /// 单次探针墙钟上限（秒）。0 / 非法 → 默认 240。
    pub timeout_secs: u64,
}

/// `agents.defaults.pre_pause_probe` 解析（nemesis-agent loop 暂停路径
/// 的统一定义）。对象缺席 = 默认开 + 默认墙钟；`enabled` 缺席 = 开
/// （只有显式 `false` 关闭）；`timeout_secs` 0 / 负数 / 非数字 → 默认。
pub fn resolve_pre_pause_probe(cfg: &serde_json::Value) -> PrePauseProbeSettings {
    let node = cfg
        .get("agents")
        .and_then(|v| v.get("defaults"))
        .and_then(|v| v.get("pre_pause_probe"));
    PrePauseProbeSettings {
        enabled: node
            .and_then(|v| v.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        timeout_secs: node
            .and_then(|v| v.get("timeout_secs"))
            .and_then(|v| v.as_u64())
            .filter(|n| *n > 0)
            .unwrap_or(PRE_PAUSE_PROBE_DEFAULT_TIMEOUT_SECS),
    }
}

/// 统一思考强度值域（2026-11-09 值域扩档拍板：7 档，对齐 OpenAI
/// `reasoning_effort` 官方枚举上界；`none` 不单列——`off` 即「关」语义 =
/// 不发键）。**单一真相源**：WSAPI `chat.set_effort` 校验、`models
/// update_field` 校验、`Effort::parse`（nemesis-providers）全部对齐本清单，
/// 加档只改这里 + 各方言映射行。
pub const EFFORT_TIERS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// 统一值域校验（大小写不敏感，trim 容忍前后空白）。
pub fn valid_effort(s: &str) -> bool {
    EFFORT_TIERS.contains(&s.trim().to_ascii_lowercase().as_str())
}

/// (half): resolve the per-model `reasoning_effort` tier for the
/// active model alias. Mirrors [`resolve_max_output_tokens`]: finds the
/// matching `model_list[]` entry and returns its `reasoning_effort` string
/// (one of [`EFFORT_TIERS`]); None/empty/"off" → None (send nothing);
/// unknown values → None (defensive: garbage config never injects keys).
///
/// 归一与 [`valid_effort`] 同一容忍语义（trim + 大小写不敏感，
/// BUG-20261113-151）：保存入口（WSAPI/CLI）只 lowercase 不 trim，
/// 手改 config 亦无归一层——`"High"` / `" high "` 是 [`valid_effort`]
/// 认可的合法变体，不能在读取端被当垃圾静默丢档（effort 无声失效，
/// 用户以为开档实际未生效）。返回值恒为 canonical 小写。
pub fn resolve_reasoning_effort(cfg: &serde_json::Value, active_alias: &str) -> Option<String> {
    let e = find_model_entry(cfg, active_alias)
        .and_then(|m| m.get("reasoning_effort"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match e.as_str() {
        "" | "off" => None,
        tier if EFFORT_TIERS.contains(&tier) => Some(tier.to_string()),
        _ => None,
    }
}

/// (sixth batch): resolve the per-model `context_window` (input token
/// capacity) for the active model alias. Mirrors
/// [`resolve_max_output_tokens`]. `None` → caller keeps its default (the
/// historical 32000 hardcoded in `AgentInstance`). Written by `model add`
/// when the models.dev catalog hit fills it, or manually via config.json.
pub fn resolve_context_window(cfg: &serde_json::Value, active_alias: &str) -> Option<i64> {
    find_model_entry(cfg, active_alias)?
        .get("context_window")
        .and_then(|v| v.as_i64())
        .filter(|w| *w > 0)
}

/// Per-model 绝对压缩点（压缩点一等公民化）：`compact_context_tokens`
/// 键——设了就「到点即压」（不乘窗口比例），解决「模型支持 1M 但要在 200K 压
/// 一次」的表达缺口。镜像 [`resolve_context_window`] 的形态；`None` = 未设
/// （调用方回落窗口×75% 既有行为）。钳制（min(值, 真实窗口)）在组合层
/// （nemesis-agent `resolve_compact_trigger`）做——本函数只读原始键。
pub fn resolve_compact_context_tokens(cfg: &serde_json::Value, active_alias: &str) -> Option<i64> {
    find_model_entry(cfg, active_alias)?
        .get("compact_context_tokens")
        .and_then(|v| v.as_i64())
        .filter(|w| *w > 0)
}

/// resolve the per-model `summarizer_prefix_reuse` flag for the
/// active model alias. Mirrors [`resolve_max_output_tokens`]. `None` when
/// unset/entry missing (caller's default applies = keep the prefix-reuse
/// shape); `Some(false)` opts this model's summarizer out of prefix reuse —
/// cheap summarizer models can break the assumed warm KV prefix (different
/// tokenizer, no prompt caching), for which the fallback is the old
/// shape-neutral single-message summary request. Explicit `true` is
/// equivalent to the default but records intent in config.
pub fn resolve_summarizer_prefix_reuse(
    cfg: &serde_json::Value,
    active_alias: &str,
) -> Option<bool> {
    find_model_entry(cfg, active_alias)?
        .get("summarizer_prefix_reuse")
        .and_then(|v| v.as_bool())
}

// ============================================================================
// Vision capability（多模态 goal）
// ============================================================================

/// （多模态 goal）：vision 能力解析结果——`supported` 决定图片是否进
/// 请求，`source` 记录判定来源（诊断/展示用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisionResolution {
    /// 该模型当前是否按"支持图像输入"处理。
    pub supported: bool,
    /// 判定来源。
    pub source: VisionSource,
}

/// vision 判定来源。解析序（钉死）：`User > Probe > Name > DefaultAllow`，
/// 之后经 lane 折入（折入点在 nemesis-agent `current_vision_override`——
/// types 不依赖 providers，通道维度在那边消费 `ProviderType::carries_images`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionSource {
    /// config.json 条目 `vision`——用户钉死，最大权威（宽容解析，
    /// 接受 "yes"/"no"/"true"/"false" 任意大小写及 JSON 布尔）。
    User,
    /// `model probe` 第 8 题实测（条目 `vision_probe` bool）。
    Probe,
    /// 名字关键词命中（关键词只判"支持"，永不判"不支持"）。
    Name,
    /// 认不出的名字默认放行——避免把用户的 VL 模型误判成纯文本；真不支持
    /// 由 provider 4xx 兜底 + 错误文案提示可跑 `model probe` 实测或钉
    /// `vision: "no"`。
    DefaultAllow,
    /// 通道级判否：模型层面说支持，但当前接入形态的 wire 载不了图
    /// （CLI 型三 lane——模型在用户本机 CLI 里跑，图片字节没有上行
    /// 通路）。只在模型级放行 + 通道判否时出现；模型级判否保留自己的
    /// source（原因归因不换手）。
    Lane,
}

impl VisionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            VisionSource::User => "user",
            VisionSource::Probe => "probe",
            VisionSource::Name => "name",
            VisionSource::DefaultAllow => "default_allow",
            VisionSource::Lane => "lane",
        }
    }
}

/// 默认放行（standalone / 条目缺失 / 名字认不出共用的同一语义）。
pub fn vision_default_allow() -> VisionResolution {
    VisionResolution {
        supported: true,
        source: VisionSource::DefaultAllow,
    }
}

/// （四轮盲审）：`vision` 钉死值的宽容解析（`None` = 非钉死值，
/// 走后续解析层）。接受：`"yes"/"no"`（任意大小写/首尾空白）、JSON 布尔
/// `true/false`、`"true"/"false"`；其余（空串/垃圾值）返回 None。
fn parse_vision_pin(v: &serde_json::Value) -> Option<bool> {
    match v {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => match s.trim().to_lowercase().as_str() {
            "yes" | "true" => Some(true),
            "no" | "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// （BUG-20261201-139 入口补齐）：`vision` 钉死值的**写入侧**归一——与
/// 读取侧 [`parse_vision_pin`] 同源值集，供 WSAPI `models.update_field` /
/// `models.add` / CLI `model set-vision|add --vision` 统一调用（单一真相源，
/// 写入形态与读取解析永不分叉）。
///
/// 返回 `Ok(Some("yes"/"no"))` = 归一钉死值（落盘形态，小写规范形）；
/// `Ok(None)` = 清除（`"auto"`/空串/JSON null——解析链「非钉死」语义）；
/// `Err` = 其余值 loud 拒绝（写入面是显式意图，不静默纠偏——与读取面
/// 「垃圾值落回下层解析」的宽容分工是刻意的）。
pub fn normalize_vision_pin_write(v: &serde_json::Value) -> Result<Option<String>, String> {
    match v {
        serde_json::Value::Bool(b) => Ok(Some(if *b { "yes" } else { "no" }.to_string())),
        serde_json::Value::String(s) => match s.trim().to_lowercase().as_str() {
            "yes" | "true" => Ok(Some("yes".to_string())),
            "no" | "false" => Ok(Some("no".to_string())),
            "auto" | "" => Ok(None),
            other => Err(format!(
                "invalid vision value '{other}'. Supported: yes | no | true | false | auto(清除)"
            )),
        },
        serde_json::Value::Null => Ok(None),
        _ => Err(
            "invalid vision value type. Supported: yes | no | true | false | auto(清除)"
                .to_string(),
        ),
    }
}

/// 名字关键词视觉识别。**只判"支持"**（命中返回 true），认不出一律
/// 返回 false（由调用方落到默认放行）——检测链永不产生"不支持"结论，避免
/// 把用户的 VL 模型误判成纯文本（provider 4xx 才是兜底真相）。
///
/// 匹配在归一化形态（仅保留 `[a-z0-9]`）上做 contains，兼容连字符/点号/
/// 大小写变体：`Qwen2.5-VL` → `qwen25vl`、`gpt-4o` → `gpt4o`、
/// `glm-4.1v` → `glm41v`。误报（把纯文本模型标成"支持"）与默认放行同向，
/// 零额外行为代价（都进 provider 4xx 兜底）。
pub fn detect_vision_from_name(name: &str) -> bool {
    let norm: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    // 单标记家族（云端旗舰 + 常见开源 VL 家族）。
    const MARKERS: &[&str] = &[
        "gpt4o", "gpt41", "gpt42", "gpt45", "gpt5", "chatgpt", //
        "o1", "o3", "o4", //
        "gemini", "claude", //
        "llava", "internvl", "minicpmv", "minicpmo", "pixtral", "qvq",    //
        "vision", //
        "glm4v", "glm5v", "glm41v", "glm45v",
    ];
    if MARKERS.iter().any(|m| norm.contains(m)) {
        return true;
    }
    // 组合规则：qwen*/kimi* 系的 -VL 变体（qwen2.5-vl / kimi-vl 等）。
    if norm.contains("vl") && (norm.contains("qwen") || norm.contains("kimi")) {
        return true;
    }
    false
}

/// （多模态 goal）：解析 active 模型的 vision 能力。镜像
/// [`resolve_active_tier`] 的条目查找（`model_name` 或 `model` 匹配），条目
/// 额外读 `real_name` 参与名字识别。
///
/// 解析序（钉死）：
/// 1. 条目 `vision`——用户钉死，直接采信（大小写不敏感 + 布尔宽容）；
/// 2. 条目 `vision_probe`（`model probe` 第 8 题实测 bool）——true/false 均
///    采信（实测 > 猜测）；
/// 3. 名字关键词（[`detect_vision_from_name`]，model_name / model /
///    real_name 任一命中即"支持"）——只判支持；
/// 4. 默认放行——认不出的名字按支持处理，provider 4xx 兜底。
///
/// 条目缺失 / 无 model_list（standalone）→ 默认放行。
pub fn resolve_active_vision(cfg: &serde_json::Value, active_alias: &str) -> VisionResolution {
    let Some(entry) = find_model_entry(cfg, active_alias) else {
        return vision_default_allow();
    };

    // 1) 用户钉死。
    // （四轮盲审）：钉死值宽容解析——手改 config 用大写
    // （"Yes"/"NO"）或 JSON 布尔（`"vision": true`）不该被静默忽略落回
    // 名字识别/默认放行（用户明确表达了意图）。
    match entry.get("vision").map(parse_vision_pin) {
        Some(Some(true)) => {
            return VisionResolution {
                supported: true,
                source: VisionSource::User,
            };
        }
        Some(Some(false)) => {
            return VisionResolution {
                supported: false,
                source: VisionSource::User,
            };
        }
        _ => {}
    }
    // 2) 探针实测。
    if let Some(measured) = entry.get("vision_probe").and_then(|v| v.as_bool()) {
        return VisionResolution {
            supported: measured,
            source: VisionSource::Probe,
        };
    }
    // 3) 名字关键词（只判支持）。
    let name_fields = [
        entry.get("model_name").and_then(|v| v.as_str()),
        entry.get("model").and_then(|v| v.as_str()),
        entry.get("real_name").and_then(|v| v.as_str()),
    ];
    if name_fields
        .into_iter()
        .flatten()
        .any(detect_vision_from_name)
    {
        return VisionResolution {
            supported: true,
            source: VisionSource::Name,
        };
    }
    // 4) 默认放行。
    vision_default_allow()
}

/// Resolve the display model id (`provider/name`, e.g. `deepseek/deepseek-v4-flash`)
/// for the active model alias, by looking up `model_list[]` for the matching
/// entry (by `model_name` or `model`) and returning its `model` field. Falls
/// back to `active_alias` itself when config is unavailable or no entry matches.
///
/// Used by the web channel to render a per-message "供应商·模型名" badge. Pure
/// (no IO) so it's unit-testable; `AgentLoop::current_display_model` reads
/// config.json fresh each call and hands the parsed value here.
pub fn resolve_display_model(cfg: &serde_json::Value, active_alias: &str) -> String {
    find_model_entry(cfg, active_alias)
        .and_then(|m| m.get("model").and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_else(|| active_alias.to_string())
}

fn detect_tier_from_keywords(name: &str) -> Option<ModelTier> {
    let l = name.to_lowercase();
    // Cloud flagships / known-strong (no size marker needed).
    let big_markers = [
        "gpt-4",
        "gpt-5",
        "gpt-4o",
        "o1-",
        "o3-",
        "o4-",
        "claude-opus",
        "claude-sonnet",
        "claude-3",
        "claude-4",
        "gemini-1.5-pro",
        "gemini-2",
        "gemini-3",
        "deepseek-v3",
        "deepseek-r1",
        "deepseek-chat",
        "deepseek3",
        "grok-2",
        "grok-3",
        "grok-4",
        "llama-3.1-405",
        "llama-3.3-70",
        "llama-4",
        "qwen3-235",
        "qwen2.5-72",
        "qwen3-72",
        "mistral-large",
        "command-r-plus",
    ];
    if big_markers.iter().any(|m| l.contains(m)) {
        return Some(ModelTier::Big);
    }
    // Qwen 云端 API 档位命名（qwen*-max/plus/turbo/long）是 DashScope/
    // 百炼 API 专属 tier 词（旗舰/中杯/小杯/长上下文），不是开源权重命名——
    // 开源权重名必带尺寸标记（7b/30b/72b/…）已在 parse_size_marker 解析，
    // 到不了这里；而这些 API 名不含任何 big marker，却命中下方 small 裸
    // 前缀 "qwen-"/"qwen2.5-"/"qwen3-" → qwen-max/qwen2.5-max/qwen3-max/
    // qwen-vl-max 等旗舰全被砍到 Mini（13 工具 + 重试预算 3）。dashscope
    // preset 的 default_model 就是 qwen-max（provider_resolver），一键接入
    // 首选路径即触发。宁大勿小（模块头设计原则：误判强模型为小 = 不可恢复
    // 的工具面损失）：档位词族按 Big 处理。
    const QWEN_API_TIER_WORDS: &[&str] = &["-max", "-plus", "-turbo", "-long"];
    if l.contains("qwen") && QWEN_API_TIER_WORDS.iter().any(|w| l.contains(w)) {
        return Some(ModelTier::Big);
    }
    // 已知小杯 API 档位词族（BUG-20261123-010）：与 qwen 旗舰词修复**反向**
    // 的同族缺口——国产厂商 API 档位命名里**确定小**的档位词（zhipu
    // glm-4-flash/-flashx/-air/-airx ~9-32B / glm-4-lite、doubao-lite、
    // ernie-lite/-tiny/-speed、hunyuan-lite、spark-lite/-tiny）不含尺寸
    // 标记、不命中任何关键词 → 落到末尾默认 Big = 已知小模型拿全量工具面
    // + 重试预算 2，恰是 tier 分级要防的反面（小模型参数错乱烧轮次）。
    // 前缀守卫限定厂商（裸 "flash"/"lite" 太宽——gemini-2.0-flash 是中杯
    // 且已被 big marker "gemini-2" 先行救回）；每词族只收**确定小**的档位
    // 词：spark-max/glm-4-plus/doubao-pro 等旗舰词不收（保持默认 Big 宁大
    // 勿小）。归 Mini 与尺寸档一致（9-35B）。qwen3-coder 无尺寸裸名同理
    // 是 480B 旗舰——**不收进小杯表**，默认 Big 宁大勿小。
    const SMALL_API_TIER_WORDS: &[(&str, &[&str])] = &[
        ("glm", &["-flash", "-air", "-lite"]),
        ("doubao", &["-lite"]),
        ("ernie", &["-lite", "-tiny", "-speed"]),
        ("hunyuan", &["-lite"]),
        ("spark", &["-lite", "-tiny"]),
    ];
    if let Some((_, words)) = SMALL_API_TIER_WORDS.iter().find(|(p, _)| l.contains(p))
        && words.iter().any(|w| l.contains(w))
    {
        return Some(ModelTier::Mini);
    }
    // Known-small local families — absent a size marker, assume small.
    // （BUG-20261123-010 第二点）qwen 裸前缀三件（"qwen-"/"qwen2.5-"/
    // "qwen3-"）已删：裸前缀的实际覆盖面 = **无尺寸标记的 Qwen 家族名**
    // （带尺寸的 7b/30b/72b 走 parse_size_marker 先行，根本到不了这里），
    // 而无尺寸的 API 裸名（qwen3-coder 480B / qwen3-omni / qwen3-next /
    // qwen-vl）全是旗舰/多模态 API —— 全被砍 Mini，违反「宁大勿小」
    // （BUG-20261113-131 修了 -max/-plus/-turbo/-long 档位词，裸名是漏网
    // 的另一半）。删除后裸名落 None → 默认 Big 宁大勿小；Ollama 裸 tag
    // （qwen3 默认 8B）误判 Big 是该原则的可接受代价（用户可用 model
    // probe / set-tier 校正，反向不可恢复）。
    let small_markers = [
        "llama-3-8",
        "llama-3.1-8",
        "llama-3.2-",
        "mistral-7",
        "mistral-nemo",
        "gemma-",
        "gemma2-",
        "phi-",
        "phi3",
        "tinyllama",
        "yi-6",
        "yi-9",
        "internlm",
        "chatglm3",
        "glm-edge",
    ];
    if small_markers.iter().any(|m| l.contains(m)) {
        return Some(ModelTier::Mini);
    }
    None
}

/// Tool names exposed to the model at each tier (small-model-tool-robustness
/// plan,). An empty slice means "no filtering" — Tier A (Big) and
/// unresolved Auto see the full toolset. Tier C (Mini) sees a core 13; Tier B
/// (Normal) a mid 37-tool set (BUG-20261210-029 对账修正：此前注释 ~23 已陈旧；
/// 下方工具臂是唯一真相源，勿在行文里维护计数). Tools not present at runtime
/// are simply skipped.
///
/// Sixth-batch sweep: the CLI-delegation tools (`claude_code`, `codex_delegate`)
/// are Normal-tier and above. Delegation means composing a self-contained task
/// for another agent — a Mini-class model gets better results doing the work
/// with its core tools than mis-scoping a delegation prompt. Big/Auto are
/// unaffected (empty slice = full toolset).
/// `lsp` likewise Normal+ — it needs 4 exact parameters (enum op +
/// 0-based UTF-16 line/character), which Mini-class models fumble.
pub fn tier_allowed_tools(tier: ModelTier) -> &'static [&'static str] {
    match tier {
        ModelTier::Mini => &[
            "message",
            "read_file",
            "write_file",
            "edit_file",
            "list_dir",
            "exec",
            // [SEALED 2026-11-08] exec_async 封存（registry 注册点同步封存）
            // —— fire-and-forget 旁路 background_start 完成唤醒路径，见
            // loop_tools/registry.rs 封存注记。恢复 = 三面一起取消注释。
            // "exec_async",
            "grep",
            "git",
            "web_fetch",
            "memory_search",
            "cli_reference",
            "cron",
            // 建设：惰性 schema 供给的取回工具。
            // mini 强制惰性（AgentLoop::current_lazy_tool_schema）——拿不到
            // 取 schema 的工具 = 惰性断供，惰性可达的档位必含。big/Auto 全量
            // 供给时它不出现（build_tool_defs 供给闸按 lazy 旗标钉死，同
            // mcp_call 形态）。
            "tools_schema_get",
        ],
        ModelTier::Normal => &[
            "message",
            "read_file",
            "write_file",
            "edit_file",
            // 批量编辑。Mini 不给——edits 数组 schema 对
            // 小模型是参数陷阱（数组内嵌对象），单文件场景 edit_file 已覆盖
            // （2026-11-06 起 edit_file action=append 一并承载追加，append_file
            // 并入后白名单不再单列）。
            "multiedit",
            "delete_file",
            "list_dir",
            "create_dir",
            "delete_dir",
            "exec",
            // [SEALED 2026-11-08] exec_async 封存（registry 注册点同步封存）
            // —— fire-and-forget 旁路 background_start 完成唤醒路径（B4
            // 四件套 + 完成唤醒已全覆盖其用例），见 loop_tools/registry.rs
            // 封存注记。恢复 = 三面一起取消注释。
            // "exec_async",
            "grep",
            "git",
            "web_fetch",
            "memory_search",
            "memory_list",
            "cli_reference",
            "cron",
            "sleep",
            "skills_list",
            "skills_info",
            "mcp_list",
            // 2026-11-06 三合一：workflow_run/create/capabilities → 单
            // `workflow` 工具（对话生成，2026-09-22 起入 Normal）。Mini
            // 不给——完整 DAG 定义生成是长结构输出，小模型 schema 错误
            // 率高，且草稿写入是写文件语义（与 write_file 同档考虑）。
            "workflow",
            "claude_code",
            "codex_delegate",
            "lsp",
            // todo 清单工具。Mini 不给——小模型把清单
            // 更新和任务执行混在一轮里容易烧轮次。
            "todowrite",
            // 后台进程三件套。Mini 不给——job_id 跨调用
            // 记账 + offset 分页读输出对 9-35B 模型是纯轮次消耗，exec 的
            // 600s cap 已覆盖小模型的绝大多数场景。
            "background_start",
            "background_output",
            "background_kill",
            // steer 动词随家族同档——Normal+（Mini 同样
            // 不给：job_id 记账 + 中途操控是比 start 更高的多轮纪律要求）。
            "background_steer",
            // 构建/测试运行器。Mini 不给——长构建 + 聚焦
            // 回灌的检索（read_file spill）是小模型轮次陷阱；exec 已覆盖。
            "run_checks",
            // 结构化提问。Mini 不给——向用户发选项卡并
            // 阻塞等答是高信任交互，小模型容易在琐碎选择上滥用。
            "question",
            // 计划审批卡。Mini 不给——与 question 同款
            // 高信任交互（且批准动作翻转 plan→build 模式），小模型在琐碎
            // 场景滥用审批卡会打断用户。
            "present_plan",
            // 交付物登记。Mini 不给——结果面产物指引需要
            // 判断「什么值得用户看」，小模型容易把中间产物全量上报稀释价值；
            // 误登记只污染展示面（无副作用），normal/big 放行。
            "present_files",
            // 建设：惰性 schema 供给默认在
            // normal 档开启——取回工具随档必含（同 mini 侧注释；lazy 关闭
            // 时由供给闸隐藏，白名单成员无害）。
            "tools_schema_get",
            // (Phase 5 图像工具层) LLM 主动读图。Mini 不给——
            // 小模型视觉质量不可控（附图 token 成本高、利用率低）；big 全量
            // 天然含。vision=no 的模型由 dispatch 层 vision 前置闸零 IO 拒绝，
            // 白名单成员无副作用。
            "read_image",
            // 会话钩子自管（add/delete/list 单工具）。Mini 不给——
            // HIGH 落盘走审批卡 + 只能给自己设，小模型容易在琐碎场景
            // 滥用审批交互；big 全量天然含。
            "hooks",
            // 剩余上下文只读观测面（B77）。Mini 不给——纯观测工具，
            // 小模型轮次价值低（读了也不会据此调整批量策略）；big 全量
            // 天然含。
            "session_context_status",
        ],
        ModelTier::Big | ModelTier::Auto => &[],
    }
}

/// LLM 协议选择器：模型条目 `protocol` 字段的 canonical 值集
/// 与归一。单一权威定义——写入侧（dashboard models handler / CLI `model add
/// --protocol`）用它校验归一，factory 消费同值集钉死 wire 协议：
/// - `anthropic`（用户可写别名 `claude`）：Claude 消息协议（POST /v1/messages + x-api-key）
/// - `openai`（别名 `chat-completions`）：OpenAI 兼容（POST /chat/completions + Bearer）
/// - `responses`：OpenAI Responses API
/// - `images-openai`（集群专业职能框架）：图像生成（POST /v1/images/generations，
///   b64_json）。**不是对话协议**——factory/默认模型槽/probe 对它 loud 拒绝；
///   唯一消费点 = `generate_image` 工具（`tools.image_gen` 配置）。
/// - `webchat`（webchat 进程内通道）：网页聊天站驱动 lane——provider 构造
///   经 lane hook 短路进进程内浏览器引擎，无 HTTP wire。仅 gateway 进程
///   可用（hook 缺席 = loud 报错）。
///
/// 空输入 = 清除（按 provider 前缀/模型名自动推断，现状行为）；未知值 loud 拒绝。
pub fn normalize_model_protocol(input: &str) -> Result<String, String> {
    match input.trim().to_lowercase().as_str() {
        "" => Ok(String::new()),
        "anthropic" | "claude" => Ok("anthropic".to_string()),
        "openai" | "chat-completions" => Ok("openai".to_string()),
        "responses" => Ok("responses".to_string()),
        "images-openai" => Ok("images-openai".to_string()),
        "webchat" => Ok("webchat".to_string()),
        other => Err(format!(
            "unknown protocol '{other}'. Supported: anthropic | openai | responses | images-openai | webchat"
        )),
    }
}

/// 图像协议判定（单一谓词）：四道守卫与 generate_image 消费点共用，
/// 防「图像条目混进对话模型槽」各处散写 `== "images-openai"`。
pub fn is_image_protocol(protocol: &str) -> bool {
    protocol.trim().eq_ignore_ascii_case("images-openai")
}

/// 模型角色声明：模型条目 `role` 字段的 canonical 值集
/// 与归一。声明「这个模型是干什么用的」，让 default 对话模型槽的写入侧
/// 有客观依据拒绝错配条目（防杂务模型霸占主对话槽——曾用 `agents.defaults.llm`
/// 指向 8B flash 提速 /compact，首轮对话也跟着掉智）：
/// - `conversation`（缺省）：默认对话模型槽的合法形态（agent loop 主通道）
/// - `utility`：杂务通道（/compact 摘要、会话标题生成等 agents.small_model 消费）
/// - `classifier`：分类/路由/打标（对话形态，但绝不坐主对话槽）
///
/// 空输入 = conversation（缺省，老条目零迁移）；未知值 loud 拒绝。
/// 守卫语义与 images-openai 刻意不同：utility/classifier 是对话形态条目
/// （probe 走得通、messages 可收发），只是**不该当默认对话模型**——所以
/// 四道守卫里 probe 放行、三个 default 槽写入点（CLI --default、唯一模型
/// 自动坐槽、WSAPI models.set_default）+ factory 装配点 loud 拒绝/降级。
pub fn normalize_model_role(input: &str) -> Result<String, String> {
    match input.trim().to_lowercase().as_str() {
        "" | "conversation" => Ok("conversation".to_string()),
        "utility" => Ok("utility".to_string()),
        "classifier" => Ok("classifier".to_string()),
        other => Err(format!(
            "unknown model role '{other}'. Supported: conversation | utility | classifier"
        )),
    }
}

/// 对话角色判定（单一谓词）：默认对话模型槽各守卫共用。
/// 空串（缺省）与 `conversation` 均为对话形态。
pub fn is_conversation_role(role: &str) -> bool {
    let r = role.trim().to_lowercase();
    r.is_empty() || r == "conversation"
}

// ---------------------------------------------------------------------------
// 敏感级路由（智能与路由批）：请求敏感级信号 × 模型 data_class 声明
// ---------------------------------------------------------------------------

/// 请求敏感级：入站聊天文本经 DLP + 凭据扫描产出的信号，
/// 表达「这条请求携带多敏感的数据」。信号计算在 nemesis-agent
/// （`chat_guard_scan::request_sensitivity_with`——双扫描器组合核同纪律），
/// 判定原语在本模块（与模型声明面同文件防漂移）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RequestSensitivity {
    /// 无命中 / 仅低置信命中（误报面保护，W1 #26 风险点 3 同口径）。
    Low,
    /// Medium/High 置信的 Medium 级 DLP 命中（如 `password=` 键值形态）。
    Medium,
    /// 凭据扫描命中（凭据模式高置信设计）或 Medium/High 置信的
    /// High/Critical 级 DLP 命中（私钥/AWS key/JWT 等固定前缀结构）。
    High,
}

impl RequestSensitivity {
    /// 显示/文案形态（拒绝文案与测试断言共用，单一真相源）。
    pub fn as_str(self) -> &'static str {
        match self {
            RequestSensitivity::Low => "low",
            RequestSensitivity::Medium => "medium",
            RequestSensitivity::High => "high",
        }
    }
}

/// 模型数据类别声明：`model_list[]` 条目 `data_class` 键，声明该
/// 模型**允许处理**的最高数据敏感级。缺省（键缺席）= 不设限（旧行为
/// 字节兼容——只有显式声明的条目才受路由闸约束）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DataClass {
    /// 仅公开数据（网页抓取总结等）。
    Public,
    /// 内部数据及以下。
    Internal,
    /// 最高档：敏感/机密数据（本地模型或合规审核过的端点）。
    Sensitive,
}

impl DataClass {
    /// 落盘/显示形态（canonical 小写；写入侧归一与读取侧解析共用）。
    pub fn as_str(self) -> &'static str {
        match self {
            DataClass::Public => "public",
            DataClass::Internal => "internal",
            DataClass::Sensitive => "sensitive",
        }
    }
}

/// 请求敏感级 → 最低允许 `data_class`（判定单一真相源）：
/// Low→Public、Medium→Internal、High→Sensitive。
pub fn required_data_class(level: RequestSensitivity) -> DataClass {
    match level {
        RequestSensitivity::Low => DataClass::Public,
        RequestSensitivity::Medium => DataClass::Internal,
        RequestSensitivity::High => DataClass::Sensitive,
    }
}

/// 放行判定：模型 `data_class` 声明是否接受该请求级。`None`（条目未
/// 声明）= 不设限恒放行；`Some(c)` = `c >= required_data_class(level)`。
pub fn data_class_admits(class: Option<DataClass>, level: RequestSensitivity) -> bool {
    match class {
        None => true,
        Some(c) => c >= required_data_class(level),
    }
}

/// 解析 `model_list[]` 中活跃模型条目的 `data_class` 声明。条目
/// 匹配复用 [`find_model_entry`]（六层匹配）；键缺席 = `None`（不设限，
/// 旧行为字节兼容）。读取端宽容纪律（[`resolve_active_tier`] 同款）：
/// trim + 大小写折叠后解析，非法值照落 `None`（不设限 = 放行侧缺省，
/// 路由闸宁可放过不误伤正常对话）。
pub fn resolve_model_data_class(cfg: &serde_json::Value, active_alias: &str) -> Option<DataClass> {
    parse_data_class_field(find_model_entry(cfg, active_alias)?)
}

/// 扫描全表返回该敏感级下**达标**的模型名清单（data_class 放行该级
/// 的条目，含未声明条目；按 model_list 数组序）。拒绝文案的「可切模型」
/// 提示与测试断言共用（`model` 字段原值）。直接按条目本体解析（不走
/// [`resolve_model_data_class`] 的六层匹配——同名条目互不串）。
pub fn eligible_models_for_sensitivity(
    cfg: &serde_json::Value,
    level: RequestSensitivity,
) -> Vec<String> {
    let Some(arr) = cfg.get("model_list").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter(|m| data_class_admits(parse_data_class_field(m), level))
        .filter_map(|m| m.get("model").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
        .collect()
}

/// 条目内 `data_class` 字段解析（[`resolve_model_data_class`] 与
/// [`eligible_models_for_sensitivity`] 共用的最后一公里）。
fn parse_data_class_field(entry: &serde_json::Value) -> Option<DataClass> {
    let s = entry.get("data_class")?.as_str()?;
    match s.trim().to_ascii_lowercase().as_str() {
        "public" => Some(DataClass::Public),
        "internal" => Some(DataClass::Internal),
        "sensitive" => Some(DataClass::Sensitive),
        _ => None,
    }
}

/// 模型数据驻留区域声明：`model_list[]` 条目 `region` 键（如
/// `"cn"` / `"eu"` / `"local"`——运营者对端点数据驻留地的事实申报）。
/// 条目匹配复用 [`find_model_entry`]（六层匹配）；键缺席/空串 =
/// `None`（**未申报**——residency 闸开启时未申报 ≠ 放行，是「目的地
/// 未知」按违规处置并提示申报流程；与 data_class 的「未声明=不设限」
/// 极性相反，因为申报本身就是这条管控面的核心动作）。解析只 trim +
/// 非空判断，区域值原样返回（允许集比对在闸内大小写不敏感）。
pub fn resolve_model_region(cfg: &serde_json::Value, active_alias: &str) -> Option<String> {
    let entry = find_model_entry(cfg, active_alias)?;
    let s = entry.get("region")?.as_str()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// `data_class` 写入侧归一（BUG-20261210-015 入口补齐）：public|internal|
/// sensitive 大小写不敏感归一 canonical 小写；空串/"auto"/null = 清除
/// （Ok(None) → 写侧移键）；未知值 loud 拒绝——显式提交是当次意志，不做
/// 静默纠偏。与读取侧 parse_data_class_field 同源值集；读取侧宽容
/// （非法落 None = 放行缺省）是既有路由闸设计，写入侧严格是刻意分工：
/// 手改存量照旧宽容，新写入不许把 typo 钉成「以为设了闸其实是放行」。
pub fn normalize_data_class_write(v: &serde_json::Value) -> Result<Option<String>, String> {
    match v {
        serde_json::Value::String(s) => {
            let s = s.trim();
            if s.is_empty() || s.eq_ignore_ascii_case("auto") {
                return Ok(None);
            }
            match s.to_ascii_lowercase().as_str() {
                "public" => Ok(Some("public".to_string())),
                "internal" => Ok(Some("internal".to_string())),
                "sensitive" => Ok(Some("sensitive".to_string())),
                other => Err(format!(
                    "unknown data_class '{other}'. Supported: public | internal | sensitive (or empty/auto to clear)"
                )),
            }
        }
        serde_json::Value::Null => Ok(None),
        _ => Err(
            "invalid data_class value type. Supported: public | internal | sensitive | auto(清除)"
                .to_string(),
        ),
    }
}

/// `region` 写入侧归一：自由文本 trim（申报值是运营者对端点驻留地的
/// 事实描述，无值集约束——允许集比对在 residency 闸内大小写不敏感）；
/// 空串/null = 清除（Ok(None) → 写侧移键）。
pub fn normalize_region_write(v: &serde_json::Value) -> Result<Option<String>, String> {
    match v {
        serde_json::Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                Ok(None)
            } else {
                Ok(Some(s.to_string()))
            }
        }
        serde_json::Value::Null => Ok(None),
        _ => Err("invalid region value type. Supported: free-form text or empty(清除)".to_string()),
    }
}

#[cfg(test)]
mod tests;
