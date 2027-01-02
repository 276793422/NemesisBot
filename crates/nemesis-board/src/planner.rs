//! Swarm：任务拆解 planner 纯逻辑层。
//!
//! 职责边界：本模块**不含任何 LLM 调用**——提示词模板、拆解输出 schema、
//! 解析与校验、回灌重试提示词都是纯函数（单测零依赖）；LLM 调用编排
//! （`run_detached` 裸提示词模式 + 失败回灌 ≤2 次）在 gateway 装配层。
//!
//! 拆解输出 schema 见 `swarm-impl-plan`；
//! `depends_on` 用**批内序号**（0 起始）——LLM 无从预知落库 id，序号在
//! 落库时映射为真实 issue id（`issue_dependency` 表）。

use serde::{Deserialize, Serialize};

/// 单批拆解子单数硬上限（防 LLM 失控爆拆；提示词同步声明）。2026-12-08
/// 用户拍板改回 20（2026-12-07 刀3 曾收紧 20→12——12 档 + 仪式单禁令把
/// 「先需求拆解/PRD 组装→评审→定稿→架构/UX」的深水瀑布拆解压成 8 步扁平
/// 计划，用户当场否决；对赌失控的防线上移到变体对赌机械闸与停车流程，
/// 不再靠砍数量档）。提示词纪律 4 同步（3-7 个为宜不变）。
pub const MAX_SUBISSUES: usize = 20;

/// planner 系统提示词（裸提示词模式的 system 段；经
/// `DetachedOpts.system_prompt` 注入，与主 agent 人格完全隔离）。
/// 其中 `[CHECK]` 锚点指令段与 `crate::anchor` 解析器同步演化
/// （同 `REPORT_FORMAT_SECTION` 契约；防误删快照见 planner/tests.rs）。
///
/// 文本单一真相源在 `nemesis-prompts`（集中化）；此处 re-export 保持
/// 既有公开路径不变。
pub use nemesis_prompts::board::PLANNER_SYSTEM_PROMPT;

/// planner 系统提示词完整形态（基础契约 + 职能化拆解方法论；`&'static str`
/// 驻留缓存）。派发消费方（nemesis-web issue.plan）用本函数——直接用
/// [`PLANNER_SYSTEM_PROMPT`] 常量会缺职能方法论段。
///
/// 首调拼装结果恒定，软预算告警挂在包装层：超 [`PLANNER_SOFT_BUDGET_BYTES`]
/// 时 WARN 不截断（提示词资产失控的治理信号，对齐主 prompt `check_budget`
/// 先例；资产 crate 零运行时依赖，tracing 消费点住本 crate）。
pub fn planner_system_prompt() -> &'static str {
    let p = nemesis_prompts::board::planner_system_prompt();
    if p.len() > nemesis_prompts::board::PLANNER_SOFT_BUDGET_BYTES {
        tracing::warn!(
            "[prompt] planner 系统提示词共 {} 字节，超过软预算 {} 字节（检查 PLANNER_SYSTEM_PROMPT 或 PLANNER_METHOD 是否失控）",
            p.len(),
            nemesis_prompts::board::PLANNER_SOFT_BUDGET_BYTES
        );
    }
    p
}

/// planner 输出的单个子单（schema；serde 宽容：缺字段用默认值）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlannedSubIssue {
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required_role: String,
    #[serde(default)]
    pub required_tags: Vec<String>,
    /// 集群专业职能框架：执行所需职能 slug（`family[:spec]`）；
    /// 空串 = 无职能需求。格式校验见 [`parse_plan`]（三臂）。
    #[serde(default)]
    pub required_profession: String,
    /// 派发需求运行时后端：`process`|`vm`（大小写
    /// 不敏感，解析期小写归一）；空串 = 无需求不过闸。匹配端是精确命中
    /// 加 fail-closed 硬闸、不参与松弛（见 matcher 硬条件 6）。值域校验见
    /// [`parse_plan`]。
    #[serde(default)]
    pub required_backend: String,
    /// 环境能力硬条件：执行所需节点能力词（小写
    /// 短词，与节点宣告的 capabilities 同词表）。匹配是**全量硬闸**——每项
    /// 都必须命中，且不参与松弛（环境缺口松弛不出来）；空 = 无能力需求。
    /// 词表纪律（只能写集群画像 caps 里出现过的词）在提示词侧约束；本侧只
    /// 校验形态（非空单段短词，见 [`capabilities_format_error`]）。
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default)]
    pub acceptance_criteria: String,
    #[serde(default)]
    pub depends_on: Vec<usize>,
    /// 原型里程碑单标记（触点体系 P3）：体验型任务拆解时标在首个可运行
    /// 构建的子单上（至多一个）。父单非 experience 档时 confirm_plan
    /// 落库前归一清零（该标记无消费方）。校验见 [`parse_plan`]（严格臂
    /// >1 报错回灌自纠）/ [`parse_plan_lenient`]（末轮保留首个其余清零）。
    #[serde(default)]
    pub milestone: bool,
}

/// 越权扩展申报（标准有效性闸批 2）：planner 输出的结构化字段，申报
/// **超出用户原话范围的重型功能扩展**（例：用户要计算器、计划加了主题
/// 商店/账号体系/云同步）。空 = 无越权扩展；非空 = 无 PRD 项目的批 3
/// 确认闸情况 2 判定数据源（PRD 项目走 product-accuracy 镜同名字段）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScopeExpansion {
    /// 扩展内容一句话。
    pub feature: String,
    /// 为什么值得加（一句话）。
    #[serde(default)]
    pub reason: String,
}

/// planner 输出包装（批 2）：对象形态 `{"subs": [...], "scope_expansions":
/// [...]}`（主形态）；裸数组（旧形态）兼容兜底——扩展恒空。字段级校验
/// 与旧契约完全一致（subs 逐项同 [`parse_plan`]）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlannedPlan {
    #[serde(default)]
    pub subs: Vec<PlannedSubIssue>,
    #[serde(default)]
    pub scope_expansions: Vec<ScopeExpansion>,
}

/// 解析失败的原因（`message` 直接回灌给 LLM，必须人读且指明怎么改）。
#[derive(Debug, Clone, PartialEq)]
pub struct PlanParseError {
    pub message: String,
}

impl std::fmt::Display for PlanParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// 从 LLM 原始输出中提取 JSON 值文本（对象或数组，批 2 对象主形态）：
/// 剥 ``` 围栏、丢弃围栏外文字。对象形态取首个 `{` 到末个 `}`；数组形态
/// 取首个 `[` 到末个 `]`；两者都在时取更早出现的开头（对象内部的
/// subs 数组不会早于对象自身的 `{`）。
fn extract_json_value(raw: &str) -> Option<String> {
    let obj_start = raw.find('{');
    let arr_start = raw.find('[');
    let obj_first = match (obj_start, arr_start) {
        (Some(o), Some(a)) => o < a,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => return None,
    };
    if obj_first {
        let start = obj_start?;
        let end = raw.rfind('}')?;
        (end >= start).then(|| raw[start..=end].to_string())
    } else {
        let start = arr_start?;
        let end = raw.rfind(']')?;
        (end >= start).then(|| raw[start..=end].to_string())
    }
}

/// 解析 + 校验 planner 的 LLM 输出（含越权扩展申报，标准有效性闸批 2）。
///
/// 形态：对象 `{"subs": [...], "scope_expansions": [...]}`（主形态）或
/// 裸数组（旧形态兼容，扩展恒空）。容忍：markdown 代码围栏、前后杂散
/// 文字。校验：subs 非空、数量上限、title 非空、depends_on 界内、
/// 不自引用、无循环依赖。
pub fn parse_plan_with_scope(raw: &str) -> Result<PlannedPlan, PlanParseError> {
    let json_text = extract_json_value(raw).ok_or_else(|| PlanParseError {
        message: "输出中找不到 JSON（应为 {\"subs\": [...], \"scope_expansions\": [...]} 对象或子任务 JSON 数组）。请只输出 JSON 本身。"
            .to_string(),
    })?;
    let (mut plan, scope_expansions) = if json_text.trim_start().starts_with('{') {
        let parsed: PlannedPlan = serde_json::from_str(&json_text).map_err(|e| PlanParseError {
            message: format!("JSON 解析失败：{e}。请检查引号/逗号/字段类型，只输出 JSON 本身。"),
        })?;
        (parsed.subs, parsed.scope_expansions)
    } else {
        let plan: Vec<PlannedSubIssue> =
            serde_json::from_str(&json_text).map_err(|e| PlanParseError {
                message: format!(
                    "JSON 解析失败：{e}。请检查引号/逗号/字段类型，只输出 JSON 本身。"
                ),
            })?;
        (plan, Vec::new())
    };

    validate_strict_plan(&mut plan)?;

    Ok(PlannedPlan {
        subs: plan,
        scope_expansions,
    })
}

/// 解析 + 校验 planner 的 LLM 输出（旧签名兼容：只取计划，丢弃越权
/// 扩展申报；需要申报的消费方走 [`parse_plan_with_scope`]）。
///
/// 容忍：markdown 代码围栏（```json … ```）、前后杂散文字（对象形态取
/// 首个 `{` 到末个 `}`，数组形态取第一个 `[` 到最后一个 `]`）。校验：
/// 非空、数量上限、title 非空、depends_on 界内、不自引用、无循环依赖。
pub fn parse_plan(raw: &str) -> Result<Vec<PlannedSubIssue>, PlanParseError> {
    parse_plan_with_scope(raw).map(|p| p.subs)
}

/// 严格臂逐项校验内核（[`parse_plan_with_scope`] 单一消费方）：字段级
/// 校验与旧 parse_plan 完全一致。
fn validate_strict_plan(plan: &mut [PlannedSubIssue]) -> Result<(), PlanParseError> {
    if plan.is_empty() {
        return Err(PlanParseError {
            message: "拆解结果为空数组。请至少拆解出 1 个子任务。".to_string(),
        });
    }
    if plan.len() > MAX_SUBISSUES {
        return Err(PlanParseError {
            message: format!(
                "子任务数量 {} 超过上限 {MAX_SUBISSUES}。请合并粒度、减少数量后重新输出。",
                plan.len()
            ),
        });
    }
    // 数量在循环前定死（iter_mut 借用期间不能取 plan.len()）。
    let total = plan.len();
    for (i, sub) in plan.iter_mut().enumerate() {
        if sub.title.trim().is_empty() {
            return Err(PlanParseError {
                message: format!("第 {i} 个子任务的 title 为空。每个子任务都必须有非空标题。"),
            });
        }
        // required_backend 归一在严格臂就地完成（大小写不敏感是设计语义，
        // "VM"/" Process" 都收编为合法值再校验值域）。修复6 归一兜底：
        // "process" 与空串同义——全节点皆可进程执行，process 闸无信息量
        // （提示词规则 10 已明示「不要填 process」），归一为空串放行、
        // 不拒绝（老输出/手填容错）。前提：未来出现不可跑进程的节点类型
        // （process 重新成为闸值）时需回看本归一。
        if !sub.required_backend.trim().is_empty() {
            let normalized = sub.required_backend.trim().to_ascii_lowercase();
            if normalized == "process" {
                sub.required_backend.clear();
            } else {
                if let Some(err) = backend_format_error(i, &normalized) {
                    return Err(err);
                }
                sub.required_backend = normalized;
            }
        }
        if let Some(err) = profession_format_error(i, &sub.required_profession) {
            return Err(err);
        }
        if let Some(err) = capabilities_format_error(i, &sub.required_capabilities) {
            return Err(err);
        }
        if let Some(err) =
            review_marker_format_error(i, &sub.required_profession, &sub.acceptance_criteria)
        {
            return Err(err);
        }
        for &dep in &sub.depends_on {
            if dep >= total {
                return Err(PlanParseError {
                    message: format!(
                        "第 {i} 个子任务的 depends_on 引用了序号 {dep}，但本批只有 {total} 个子任务（序号 0-{}）。",
                        total - 1
                    ),
                });
            }
            if dep == i {
                return Err(PlanParseError {
                    message: format!(
                        "第 {i} 个子任务的 depends_on 包含自身（{dep}），不允许自引用。"
                    ),
                });
            }
        }
    }
    // 里程碑单标记校验：至多一个（首个可运行构建）；0 个合法（无里程碑
    // = 无原型触点，回退旧行为）。多个 → 回灌自纠（严格臂给 LLM 教训，
    // 末轮宽和臂兜底降级）。
    let milestone_count = plan.iter().filter(|s| s.milestone).count();
    if milestone_count > 1 {
        return Err(PlanParseError {
            message: format!(
                "milestone=true 的子任务有 {milestone_count} 个，最多只能标 1 个（首个可运行构建的里程碑单）。请只保留一个 milestone=true 后重新输出。"
            ),
        });
    }
    detect_cycle(plan)?;
    analyze_shared_touch(plan)?;
    variant_gambling_error(plan)?;

    Ok(())
}

/// 校验臂内核：`required_profession` 非空时格式必须合法（slug 语法
/// `^[a-z0-9_-]+([a-z0-9_-]+)?$`）。返回 `Some(PlanParseError)` = 格式
/// 非法（挂进既有回灌重试）；格式合法但目录未知（用户自定义职能）=
/// `None` 保留派发（匹配端诚实找不到）。空串/空白 = 无职能需求。
fn profession_format_error(index: usize, raw: &str) -> Option<PlanParseError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    nemesis_prompts::professions::meta::validate_slug(trimmed).err().map(|e| PlanParseError {
        message: format!(
            "第 {index} 个子任务的 required_profession=\"{trimmed}\" 格式非法：{e}。职能 slug 形如 dev、dev:cpp（小写字母/数字/连字符/下划线，至多一个冒号分段）；无职能需求填空串。"
        ),
    })
}

/// 后端值校验臂：入参必须是**已归一**（trim + 小写）的值，非空时
/// 值域 = `process`|`vm`（process 在 parse 归一臂已先路短路为空串——值域
/// 保留它合法是归一不拒绝语义的一部分；实际不会走到本臂）。返回
/// `Some(PlanParseError)` = 非法（挂进既有回灌重试）；空串/空白由调用方
/// 先行短路 = 无后端需求。
fn backend_format_error(index: usize, normalized: &str) -> Option<PlanParseError> {
    if normalized.is_empty() || normalized == "process" || normalized == "vm" {
        return None;
    }
    Some(PlanParseError {
        message: format!(
            "第 {index} 个子任务的 required_backend=\"{normalized}\" 非法。值域为 vm（虚拟机执行，任务需浏览器/GUI 等隔离环境）；不要填 process——process 是全节点默认执行形态，不是闸值，等同空串；无后端需求填空串。"
        ),
    })
}

/// 能力词校验臂（批）：每项必须是非空单段短词（不含空白；节点
/// 宣告的 capabilities 都是单段词，含空格的项永远无法命中=变相停车）。
/// 返回 `Some(PlanParseError)` = 任一项非法（挂进回灌重试）。
fn capabilities_format_error(index: usize, caps: &[String]) -> Option<PlanParseError> {
    for cap in caps {
        let trimmed = cap.trim();
        if trimmed.is_empty()
            || trimmed.chars().any(char::is_whitespace)
            || trimmed.chars().count() > 64
        {
            return Some(PlanParseError {
                message: format!(
                    "第 {index} 个子任务的 required_capabilities 含非法项 \"{cap}\"。能力词必须是非空单段短词（如 chrome、docker，不含空格）；无能力需求用空数组。"
                ),
            });
        }
    }
    None
}

/// 评审单声明校验臂（BUG 2026-12-08）：`[REVIEW]` 行只在 test-\* 职能单
/// 上有语义（评审单判定 = test-\* 职能 + [REVIEW] 行，见
/// `crate::rework::is_review_ticket`）。返回 `Some(PlanParseError)` =
/// 形态非法（挂进既有回灌重试）：
/// - 非 test-\* 单写了 `[REVIEW]` → 无消费方（结论主语悬空），回灌自纠；
/// - test-\* 单写了 `[REVIEW]` 但缺路径 / 路径形态非法 → 回灌（路径与
///   `file:` 锚点同族安全契约，复用 `crate::anchor::validate_anchor_path_shape`）。
///
/// 没写 `[REVIEW]` = `None`（测试单/普通单都不受影响）。
fn review_marker_format_error(
    index: usize,
    required_profession: &str,
    acceptance_criteria: &str,
) -> Option<PlanParseError> {
    let target = crate::rework::parse_review_target(acceptance_criteria)?;
    if !required_profession.trim().starts_with("test-") {
        return Some(PlanParseError {
            message: format!(
                "第 {index} 个子任务的 acceptance_criteria 含 [REVIEW] 行，但该单不是测试职能（required_profession=\"{}\"）。[REVIEW] 只用于测试职能的评审类单据（评审/评估某文档而非测试实现，结论对象=被评审文档）：评审文档的任务请把 required_profession 设为 test-whitebox 并保留该行；其余任务请删掉该行后重新输出。",
                required_profession.trim()
            ),
        });
    }
    if target.is_empty() {
        return Some(PlanParseError {
            message: format!(
                "第 {index} 个子任务的 [REVIEW] 行缺被评审文档路径。格式：[REVIEW] <工作区相对路径>（项目单按 code/ 布局，如 [REVIEW] code/docs/prd.md）。"
            ),
        });
    }
    crate::anchor::validate_anchor_path_shape(&target)
        .err()
        .map(|e| PlanParseError {
            message: format!(
                "第 {index} 个子任务的 [REVIEW] 行路径非法：{e}。写被评审文档的工作区相对路径（项目单按 code/ 布局，如 [REVIEW] code/docs/prd.md）。"
            ),
        })
}

/// 宽和解析结果（[`parse_plan_lenient`] 专用）：计划 + 降级清单 + 越权
/// 扩展申报（批 2：末轮是拆解链的最终输出面，申报必须跟着活下来——
/// 无 PRD 项目的批 3 确认闸数据源）。
#[derive(Debug, Clone, PartialEq)]
pub struct LenientPlan {
    pub plan: Vec<PlannedSubIssue>,
    /// 降级明细：`(子单序号, 原始非法值)`。落库层逐条写 issue 系统评论
    /// 「required_profession=`…` 非法，已降级无职能」+ WARN。
    pub downgraded: Vec<(usize, String)>,
    /// 越权扩展申报（对象形态输出时提取；裸数组恒空）。
    pub scope_expansions: Vec<ScopeExpansion>,
}

/// 末轮宽和臂：与 [`parse_plan_with_scope`] 同一解析与全部校验，唯一
/// 差别 = `required_profession` 格式非法**不报错**——该子单职能置空照常
/// 收进计划，降级明细随结果返回。仅供回灌预算（首跑+≤2）耗尽的最后一轮
/// 使用；严格版 [`parse_plan_with_scope`] 是常规路径。
pub fn parse_plan_lenient(raw: &str) -> Result<LenientPlan, PlanParseError> {
    let json_text = extract_json_value(raw).ok_or_else(|| PlanParseError {
        message: "输出中找不到 JSON（应为 {\"subs\": [...], \"scope_expansions\": [...]} 对象或子任务 JSON 数组）。请只输出 JSON 本身。"
            .to_string(),
    })?;
    let (mut plan, scope_expansions) = if json_text.trim_start().starts_with('{') {
        let parsed: PlannedPlan = serde_json::from_str(&json_text).map_err(|e| PlanParseError {
            message: format!("JSON 解析失败：{e}。请检查引号/逗号/字段类型，只输出 JSON 本身。"),
        })?;
        (parsed.subs, parsed.scope_expansions)
    } else {
        let plan: Vec<PlannedSubIssue> =
            serde_json::from_str(&json_text).map_err(|e| PlanParseError {
                message: format!(
                    "JSON 解析失败：{e}。请检查引号/逗号/字段类型，只输出 JSON 本身。"
                ),
            })?;
        (plan, Vec::new())
    };

    if plan.is_empty() {
        return Err(PlanParseError {
            message: "拆解结果为空数组。请至少拆解出 1 个子任务。".to_string(),
        });
    }
    if plan.len() > MAX_SUBISSUES {
        return Err(PlanParseError {
            message: format!(
                "子任务数量 {} 超过上限 {MAX_SUBISSUES}。请合并粒度、减少数量后重新输出。",
                plan.len()
            ),
        });
    }

    let mut downgraded: Vec<(usize, String)> = Vec::new();
    let sub_count = plan.len();
    for (i, sub) in plan.iter_mut().enumerate() {
        if sub.title.trim().is_empty() {
            return Err(PlanParseError {
                message: format!("第 {i} 个子任务的 title 为空。每个子任务都必须有非空标题。"),
            });
        }
        // 宽和臂唯一放宽点：职能格式非法 → 置空 + 记降级（其余字段照常严校）。
        if profession_format_error(i, &sub.required_profession).is_some() {
            downgraded.push((i, std::mem::take(&mut sub.required_profession)));
        }
        // 宽和臂后端处理：非法值置空（照能力词「剔除非法」先例，
        // 不进 required_profession 专属降级台账）+ WARN 留痕。非法后端值在
        // 匹配端永不命中，置空让计划落地；严格臂前两轮已给过自纠机会。
        if !sub.required_backend.trim().is_empty() {
            let normalized = sub.required_backend.trim().to_ascii_lowercase();
            if normalized == "process" {
                // 修复6 归一兜底：process 与空串同义（闸无信息量），置空。
                sub.required_backend.clear();
            } else if normalized == "vm" {
                sub.required_backend = normalized;
            } else {
                tracing::warn!(
                    index = i,
                    raw = %sub.required_backend,
                    "[Board] planner 末轮宽和：required_backend 非法，置空降级"
                );
                sub.required_backend.clear();
            }
        }
        // 宽和臂能力词处理（批）：非法项（空/trim 后含空白/超长）直接
        // 剔除、合法项保留——非法能力词在匹配端永远无法命中，剔除比整字段
        // 降级更贴近意图；不记 downgrades（该台账语义是 required_profession
        // 专属，confirm_plan 按它写职能降级评论）。
        sub.required_capabilities.retain(|cap| {
            let t = cap.trim();
            !t.is_empty() && !t.chars().any(char::is_whitespace) && t.chars().count() <= 64
        });
        // 宽和臂评审声明处理（BUG 2026-12-08）：只 warn 留痕、保留原行
        //（绝不摘除——摘了 [REVIEW] 会把评审单翻回测试单，FAIL 结论落进
        // 收口数据面 = 本 BUG 要修的错位本身）。严格臂前两轮已给过自纠
        // 机会；末轮放行优先。
        if let Some(err) =
            review_marker_format_error(i, &sub.required_profession, &sub.acceptance_criteria)
        {
            tracing::warn!(
                index = i,
                reason = %err.message,
                "[Board] planner 末轮宽和：[REVIEW] 声明形态非法，保留原行放行"
            );
        }
        for &dep in &sub.depends_on {
            if dep >= sub_count {
                return Err(PlanParseError {
                    message: format!(
                        "第 {i} 个子任务的 depends_on 引用了序号 {dep}，但本批只有 {sub_count} 个子任务（序号 0-{}）。",
                        sub_count - 1
                    ),
                });
            }
            if dep == i {
                return Err(PlanParseError {
                    message: format!(
                        "第 {i} 个子任务的 depends_on 包含自身（{dep}），不允许自引用。"
                    ),
                });
            }
        }
    }
    // 宽和臂里程碑处理：保留首个，其余清零（严格臂前两轮已给过自纠
    // 机会；多标不破坏派发，只多挂原型卡，降级不进 downgrades 台账——
    // 该台账语义是 required_profession 专属）。
    let mut first_milestone_seen = false;
    for sub in plan.iter_mut() {
        if sub.milestone {
            if first_milestone_seen {
                sub.milestone = false;
                tracing::warn!("[Board] planner 末轮宽和：多余 milestone 标记清零（保留首个）");
            } else {
                first_milestone_seen = true;
            }
        }
    }
    detect_cycle(&plan)?;
    analyze_shared_touch(&plan)?;
    variant_gambling_error(&plan)?;

    Ok(LenientPlan {
        plan,
        downgraded,
        scope_expansions,
    })
}

/// 共享文件分析（看板项目档案 goal，拆解期第 1 层冲突防线）：
/// [TOUCH] 声明聚合——两个子任务声明写同一路径且**无串行保证** = 并行改
/// 同一文件，回传合并必然冲突 → 校验失败回灌重试（复用既有 PLAN_BAD
/// 机制与重试预算）。串行保证 = 直接依赖边（互不 depends_on 不成立）**或
/// 传递可达**（沿 depends_on 链任一方可达另一方——拓扑序强制一前一后，
/// 后者拿到的基线已含前者的合入，与直接边同保证；链中穿插中间任务
/// （初稿→评审→定稿）是 planner 的自然计划形态，直接边检查会误杀合法
/// 计划，2026-12-09 NB-17 真机 18/18 误拒实证）。路径匹配与调度层
/// [TOUCH] 互斥同口径：trim 后精确相等。
fn analyze_shared_touch(plan: &[PlannedSubIssue]) -> Result<(), PlanParseError> {
    // 传递可达集（detect_cycle 已先行——DAG 上沿 depends_on 收全部祖先，
    // reach[i] = i 的全部传递依赖，即必然先于 i 完成的子任务）。
    let reach: Vec<std::collections::BTreeSet<usize>> = (0..plan.len())
        .map(|i| {
            let mut seen = std::collections::BTreeSet::new();
            let mut stack: Vec<usize> = plan[i].depends_on.clone();
            while let Some(x) = stack.pop() {
                if seen.insert(x) {
                    stack.extend(plan[x].depends_on.iter().copied());
                }
            }
            seen
        })
        .collect();
    // path -> 声明它的子任务序号列表。
    let mut owners: std::collections::BTreeMap<String, Vec<usize>> = Default::default();
    for (i, sub) in plan.iter().enumerate() {
        for p in parse_touch_paths(&sub.acceptance_criteria) {
            owners.entry(p).or_default().push(i);
        }
    }
    let mut violations: Vec<String> = Vec::new();
    for (path, subs) in &owners {
        if subs.len() < 2 {
            continue;
        }
        for (a_idx, &a) in subs.iter().enumerate() {
            for &b in subs.iter().skip(a_idx + 1) {
                let serialized = plan[a].depends_on.contains(&b)
                    || plan[b].depends_on.contains(&a)
                    || reach[a].contains(&b)
                    || reach[b].contains(&a);
                if !serialized {
                    violations.push(format!(
                        "第 {a} 和第 {b} 个子任务都声明写「{path}」但没有依赖边（并行执行会在合并时冲突）"
                    ));
                }
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    Err(PlanParseError {
        message: format!(
            "共享文件冲突：{}。请修正后重新输出：给冲突双方之一加 depends_on 串行化、或合并为一个子任务、或修正 [TOUCH] 声明使其准确反映各自实际写入范围。",
            violations.join("；")
        ),
    })
}

// ---------------------------------------------------------------------------
// 变体对赌机械闸（刀3，2026-12-07）
// ---------------------------------------------------------------------------

/// UTF-8 安全的公共前缀长度（char 级迭代，字节切片会撕裂多字节字符）。
fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

/// 取字符串前 n 个 char（char 边界安全）。
fn char_prefix(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// 变体记号判定：尾段（title 去公共前缀后的剩余部分）是否呈变体标记
/// 形态。只认尾段开头的标记形态，不扫全文关键词（误伤面控制）：
/// - 词表直认：变体…/备选…/对赌…
/// - 「方案X」「版本X」：词头 + 紧跟字母数字（方案A/方案一/版本2——
///   `char::is_alphanumeric` 覆盖中文数字「一二三」）
/// - 「vN」：v/V + 数字
/// - 括号标签开头：（轻量版）… / (A) …
/// - 单字符标号 + 分隔符：A（轻量）/ B：企业——第二字符非字母数字
///   才认（「A撰写」这类正文接续不误伤）
fn variant_tail_marked(tail: &str) -> bool {
    let t = tail.trim_start();
    let mut cs = t.chars();
    let Some(first) = cs.next() else {
        return false;
    };
    let second = cs.next();
    if ["变体", "备选", "对赌"].iter().any(|w| t.starts_with(w)) {
        return true;
    }
    if ["方案", "版本"].iter().any(|w| {
        t.strip_prefix(w)
            .is_some_and(|rest| rest.chars().next().is_some_and(char::is_alphanumeric))
    }) {
        return true;
    }
    if matches!(first, 'v' | 'V') && second.is_some_and(|c| c.is_ascii_digit()) {
        return true;
    }
    if matches!(first, '（' | '(') {
        return true;
    }
    first.is_alphanumeric() && second.is_some_and(|c| !c.is_alphanumeric())
}

/// 变体对赌机械闸（刀3，2026-12-07）：同批 ≥3 张子任务 title 共享 ≥6 字
/// 公共前缀、簇内无依赖边、尾段互异，且（≥2 个尾段呈变体标记 或 共享
/// 前缀含变体词）= 同一交付物的互斥备选方案被拆成并行子任务对赌——
/// 「计算器」轮 PRD 方案A/B/C 三单并行、全灭于评审裁决需求决策的直因
/// 形态。变体词在共享前缀的形态（「实现登录模块变体：简版/完整版」）
/// 同样命中；planner 已用 depends_on 串行化的成员不拦（有真实执行顺序
/// = 不是并行对赌，顺序迁移/流程链放行）。
///
/// 机械启发式，宁漏勿滥：正文接续型尾段（「…方案A撰写」的「A撰写」）
/// 不命中；三臂 parse 均拒绝（严格臂回灌自纠；宽和臂不降级——对赌
/// 落库 = 需求决策被执行链接管，宁可 plan_failed 落人工）。
fn variant_gambling_error(plan: &[PlannedSubIssue]) -> Result<(), PlanParseError> {
    const MIN_PREFIX_CHARS: usize = 6;
    const MIN_CLUSTER: usize = 3;
    let titles: Vec<&str> = plan.iter().map(|s| s.title.trim()).collect();
    for i in 0..titles.len() {
        for j in (i + 1)..titles.len() {
            let p = common_prefix_chars(titles[i], titles[j]);
            if p < MIN_PREFIX_CHARS {
                continue;
            }
            // 以 (i, j) 为种子展开簇：与 i 共享 ≥MIN_PREFIX_CHARS 前缀的成员。
            let mut cluster: Vec<usize> = vec![i, j];
            for (k, t) in titles.iter().enumerate() {
                if k != i && k != j && common_prefix_chars(titles[i], t) >= MIN_PREFIX_CHARS {
                    cluster.push(k);
                }
            }
            if cluster.len() < MIN_CLUSTER {
                continue;
            }
            // 簇真正共享前缀 = 全体成员与锚的最小公共前缀（BUG-20261211-026）：
            // 某成员分叉早于种子对前缀 p 时，按 p 截尾段会把该成员的**正文
            // 中段**误当尾段（假变体标记可把 hits 从 1 推到 2 → 误拦）；min
            // 保证每成员尾段都是相对真正共享前缀的余段（入簇条件保证 min ≥
            // MIN_PREFIX_CHARS）。
            let shared = cluster
                .iter()
                .map(|&k| common_prefix_chars(titles[i], titles[k]))
                .min()
                .unwrap_or(p);
            let prefix = char_prefix(titles[i], shared);
            // 尾段按 char 数截取（成员可能在与 i 更早的位置分叉，字节切片
            // 会越界/撕裂——统一 skip(shared) 拿余段）。
            let tails: Vec<String> = cluster
                .iter()
                .map(|&k| titles[k].chars().skip(shared).collect())
                .collect();
            let distinct = tails.iter().collect::<std::collections::HashSet<_>>().len() >= 2;
            let hits = tails.iter().filter(|t| variant_tail_marked(t)).count();
            // 变体词也可能落在共享前缀里（「实现登录模块变体：简版/完整版/
            // 企业版」——记号全簇共享，尾段只剩纯中文词），前缀含变体词 =
            // 全簇命中信号。
            let prefix_marked = ["变体", "备选", "对赌", "方案", "版本"]
                .iter()
                .any(|w| prefix.contains(w));
            // 簇内依赖边：planner 已用 depends_on 串行化的成员不是**并行**
            // 对赌（顺序迁移/仪式链有真实先后），放行——对赌的定义形态是
            // 互斥备选并行等裁决。
            let has_internal_edge = cluster
                .iter()
                .any(|&a| plan[a].depends_on.iter().any(|d| cluster.contains(d)));
            if distinct && !has_internal_edge && (hits >= 2 || prefix_marked) {
                let members: Vec<String> = cluster
                    .iter()
                    .map(|&k| format!("第{k}个「{}」", titles[k]))
                    .collect();
                let tail_list = tails
                    .iter()
                    .map(|t| format!("「{t}」"))
                    .collect::<Vec<_>>()
                    .join("/");
                return Err(PlanParseError {
                    message: format!(
                        "拆解呈「变体对赌」形态：子任务 {} 共享前缀「{prefix}」，尾段（{tail_list}）呈互斥备选标记。同一交付物的备选方案取舍是需求决策，不是可并行执行的任务——禁止拆成多张子任务对赌、让评审或执行链裁决。二选一改法：① 依据父任务材料自行选定唯一方案，只拆选定方案的实现链；② 材料不足以拍板时，拆一张「需求澄清」前置子任务（描述列明互斥方案与各自代价，验收标准=产出供用户拍板的方案对比清单），其余子任务 depends_on 它。请重新输出。",
                        members.join("、")
                    ),
                });
            }
        }
    }
    Ok(())
}

/// 批内依赖环检测（DFS 三色标记；发现环指明成员，便于回灌自纠）。
/// pub(crate)：replan 的 add 批依赖环检测共用（同一统一定义）。
pub(crate) fn detect_cycle(plan: &[PlannedSubIssue]) -> Result<(), PlanParseError> {
    // 0=未访问 1=在栈 2=已完成
    let mut color = vec![0u8; plan.len()];
    let mut stack: Vec<usize> = Vec::new();

    fn visit(
        i: usize,
        plan: &[PlannedSubIssue],
        color: &mut [u8],
        stack: &mut Vec<usize>,
    ) -> Result<(), PlanParseError> {
        match color[i] {
            2 => return Ok(()),
            1 => {
                let cycle_start = stack.iter().position(|&s| s == i).unwrap_or(0);
                let members: Vec<String> = stack[cycle_start..]
                    .iter()
                    .chain(std::iter::once(&i))
                    .map(|&s| s.to_string())
                    .collect();
                return Err(PlanParseError {
                    message: format!(
                        "depends_on 存在循环依赖：{}。请打断环路后重新输出。",
                        members.join(" -> ")
                    ),
                });
            }
            _ => {}
        }
        color[i] = 1;
        stack.push(i);
        for &dep in &plan[i].depends_on {
            visit(dep, plan, color, stack)?;
        }
        stack.pop();
        color[i] = 2;
        Ok(())
    }

    for i in 0..plan.len() {
        visit(i, plan, &mut color, &mut stack)?;
    }
    Ok(())
}

/// 拆解用户提示词（user 段）：父任务上下文 + 可选团队经验注入槽
/// （集体记忆接线点；空切片 = 不渲染该段）。
///
/// `project_context` 是项目执行根事实段（`nemesis_prompts::board::
/// project_exec_root_note` 的产物）：`Some` = 看板项目单，注入项目目录与
/// code/ 执行根坐标系——激活 PLANNER_SYSTEM_PROMPT code/ 段的「拆解材料
/// 含项目目录说明」适用前提（判据错位死结根修：此前该前提永不成立，
/// planner 走「非项目单」分支把判据写成「项目根目录」，worker 按 code/
/// 树交付后锚点必 MISS）。`None` = 零注入字节（非项目单 prompt 与历史
/// 一致，保 prompt cache 与存量测试）。
///
/// `host_env_context` 是 `# 宿主执行环境事实` 段（`nemesis_board::
/// render_host_env_facts` 的产物，标准有效性闸批 1）：验收标准制定的
/// 硬约束——planner 只能写本机可执行的判据。`None` = 零注入字节（存量
/// 测试 / 探测缺席路径 prompt 与历史一致）。
pub fn build_planner_user_prompt(
    title: &str,
    description: &str,
    acceptance_criteria: Option<&str>,
    team_experience: &[String],
    cluster_profile: Option<&str>,
    project_context: Option<&str>,
    host_env_context: Option<&str>,
) -> String {
    let mut prompt = String::new();
    prompt.push_str("# 父任务\n");
    prompt.push_str(&format!("标题：{title}\n"));
    prompt.push_str(&format!(
        "描述：\n{}\n",
        if description.trim().is_empty() {
            "（未提供）"
        } else {
            description
        }
    ));
    prompt.push_str(&format!(
        "\n# 整体验收标准\n{}\n",
        acceptance_criteria
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("（未提供）")
    ));
    // 执行根事实段紧跟判据（坐标系语义：判据里的路径/目录词按此段解释）。
    if let Some(ctx) = project_context
        && !ctx.trim().is_empty()
    {
        prompt.push('\n');
        prompt.push_str(ctx);
    }
    // 宿主环境事实段紧跟执行根（同为「判据制定硬约束」语义块）。
    if let Some(ctx) = host_env_context
        && !ctx.trim().is_empty()
    {
        prompt.push('\n');
        prompt.push_str(ctx);
    }
    if !team_experience.is_empty() {
        prompt.push_str("\n# 团队经验（历史沉淀，拆解时参考）\n");
        for exp in team_experience {
            prompt.push_str(&format!("- {exp}\n"));
        }
    }
    // R-10（goal）：集群画像注入——拆解即按可执行者拆（技术选型/role/
    // required_tags 与真实节点能力对齐，防「拆出无人能执行的任务」）。
    if let Some(profile) = cluster_profile
        && !profile.trim().is_empty()
    {
        prompt.push_str(&format!(
            "\n# 可用执行节点（集群画像——拆解必须与此对齐）\n{profile}\n\
             约束：required_tags 只能从上述节点的 tags/category 中选；\
             required_capabilities 只能从上述节点 caps= 里出现过的词选（硬条件：\
             无节点具备=该子单无法派发）；技术选型\
             （语言/运行时/工具）必须落在节点具备的能力内；每个子单的描述里\
             写明运行环境假设。\n"
        ));
    }
    prompt.push_str("\n请拆解上述父任务，只输出符合格式的 JSON 对象。");
    prompt
}

/// 解析失败后的回灌重试提示词（把错误与原输出喂回，要求自纠）。
pub fn build_retry_prompt(prev_output: &str, error: &PlanParseError) -> String {
    // 截断必须走 rune 边界安全版（与 review 同源）：裸 `&prev_output[..4000]`
    // 在中文输出上会因字节下标落在多字节字符内部 panic（真机实证，
    // panic 顺带杀死整个规划 tokio 任务，看板零留痕）。
    let prev = crate::review::truncate_bytes(prev_output, 4000);
    format!(
        "你上一次的输出无法通过校验：{}\n\n上一次输出：\n{prev}\n\n请修正后重新输出：只输出符合格式的 JSON 数组，不要任何其他文字或解释。",
        error.message
    )
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;

/// R-9（goal）：解析 acceptance_criteria 里的 `[TOUCH] <路径>` 行——
/// 子单写资源声明，调度互斥与交付回传清单的素材。非 [TOUCH] 行忽略；
/// 路径 trim 后去空；相对路径形态不做强校验（宽容解析）。
/// 提取后统一过 [`normalize_touch_path`] 比较键归一（BUG-20270102-010）：
/// 全部消费点（共享文件分析 / R-9 互斥谓词 / replan 冲突图 / prd_gate
/// 并集去重）都是「按路径相等判交」，原始拼写精确等值在 Windows 大小写
/// 不敏感文件系统上被拼写变体旁路——归一在解析漏斗单点做，消费方全部
/// 自动继承。
pub fn parse_touch_paths(acceptance_criteria: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in acceptance_criteria.lines() {
        let t = line.trim();
        if let Some(p) = t.strip_prefix("[TOUCH]") {
            let p = normalize_touch_path(p.trim());
            if !p.is_empty() && !out.iter().any(|x| x == &p) {
                out.push(p);
            }
        }
    }
    out
}

/// `[TOUCH]` 路径比较键（BUG-20270102-010）。分隔符归一恒做：`\`→`/`、
/// 剥 `./` 前缀（循环剥，`././a` 亦归一）、剥尾部 `/`（`src/` 与 `src`
/// 同一处）；大小写折叠仅 Windows——Linux 上 case 变体是真实不同文件，
/// 折叠会制造假冲突延后风暴。家族形态对齐 checkpoint `path_key`
/// （BUG-20261226-008/009 判例：判重键必须与文件系统语义同口径）；不
/// 上收 utils 单点：checkpoint 键处理绝对路径 `\\?\` 前缀族，本键只管
/// 仓库相对声明，域不同。
fn normalize_touch_path(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_string();
    }
    let s = s.trim_end_matches('/');
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// NB-43（输入基线缺失事故，2026-12-15）：解析 acceptance_criteria 里的
/// `[READ] <路径>` 行——资源声明输入清单（提示词「资源声明」节的机器
/// 消费面；此前只有提示词约定零机器解析，拆解引用派发时缺席的输入照常
/// 发车，重做无法修复缺失输入、烧满重派预算才升级）。与
/// [`parse_touch_paths`] 同族同纪律：trim 后严格行首前缀、路径 trim 后
/// 去空、去重；非 [READ] 行忽略。
pub fn parse_read_paths(acceptance_criteria: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in acceptance_criteria.lines() {
        let t = line.trim();
        if let Some(p) = t.strip_prefix("[READ]") {
            let p = p.trim();
            if !p.is_empty() && !out.iter().any(|x| x == p) {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// NB-43 输入在场性闸的纯判定核（IO 探测在内核内、无外部依赖）：逐条
/// 检查 [READ] 声明路径在 roots 任一根下是否在场，返回缺席路径与原因。
/// 路径形状非法（绝对路径 / 含 `..` 组件）= 缺席并注明形态非法；IO 探测
/// 失败（权限等）同样计缺席（fail-closed：不可证明在场 = 不在场）；
/// roots 为空 = 全部声明计缺席（无候选根 = 无法证明输入可达）。
pub fn missing_read_inputs(
    acceptance_criteria: &str,
    roots: &[&std::path::Path],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for path in parse_read_paths(acceptance_criteria) {
        if let Some(reason) = read_input_missing_reason(&path, roots) {
            out.push((path, reason));
        }
    }
    out
}

/// 单路径在场性判定：Some(原因) = 缺席。形状校验语义与锚点纪律对齐
/// （拒越界）但不走 `anchor::validate_anchor_path_shape`——[READ] 是资源
/// 声明行不是 [CHECK] 锚点，无 exists/contains:/re: 后缀形态。
fn read_input_missing_reason(path: &str, roots: &[&std::path::Path]) -> Option<String> {
    let p = std::path::Path::new(path);
    if p.is_absolute() {
        return Some("路径为绝对路径（[READ] 须写项目目录根相对路径）".to_string());
    }
    if p.components().any(|c| c == std::path::Component::ParentDir) {
        return Some("路径含 `..` 组件（越界形态，禁止）".to_string());
    }
    if roots.is_empty() {
        return Some("无候选根可核（调用方未提供项目目录）".to_string());
    }
    let hits: Vec<&std::path::Path> = roots
        .iter()
        .filter(|r| r.join(p).exists())
        .copied()
        .collect();
    if hits.is_empty() {
        let listed = roots
            .iter()
            .map(|r| r.display().to_string())
            .collect::<Vec<_>>()
            .join("、");
        Some(format!("所有候选根均无此文件（候选根：{listed}）"))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 可实现性机械粗筛（A 线：冻结 × 能力反模式确定性网）
// ---------------------------------------------------------------------------

/// 冻结依赖类词表（「不许动」类表述，含构建锁依赖）。词表刻意**收敛在
/// 本模块常量内、不外溢配置**：词是提示面不是闸，误报由 planner 自纠/
/// 人工忽略零成本吸收；调词 = 改代码重编译，防止配置面误动把网整个关掉。
const FEASIBILITY_FROZEN_TERMS: &[&str] = &[
    "禁改",
    "不得修改",
    "不许修改",
    "禁止修改",
    "不得改动",
    "禁止改动",
    "不许改动",
    "不得变更",
    "禁止变更",
    "不得删除",
    "禁止删除",
    "保持不变",
    "保持不动",
    "不要动",
    "不许动",
    "禁止动",
    "不动",
    "--locked",
    "frozen",
    "冻结",
];

/// 能力开放类词表（「要引入新东西」类表述）。缩写词（UIA/COM/FFI）按
/// 大小写敏感匹配（全大写形态，防 commit/command 等小写子串误报）；
/// 「驱动」用多字形态（驱动程序/设备驱动/内核驱动）控制「事件驱动/
/// 数据驱动」类高频误报噪音。误报零成本吸收（提示不拦截派发）。
const FEASIBILITY_CAPABILITY_TERMS: &[&str] = &[
    "新 feature",
    "新feature",
    "新依赖",
    "新增依赖",
    "添加依赖",
    "引入依赖",
    "新 crate",
    "新crate",
    "新增 crate",
    "新模块",
    "启用 feature",
    "开启 feature",
    "UIA",
    "UI Automation",
    "UIAutomation",
    "COM 组件",
    "COM 接口",
    "COM接口",
    "驱动程序",
    "设备驱动",
    "内核驱动",
    "FFI",
    "内核模块",
];

/// 机械粗筛单点：扫描任务文本（description ∪ AC 合并），返回（命中的
/// 冻结词, 命中的能力词）。两侧都非空 = 可实现性交叉命中（NB-12 形态：
/// 约束冻结 × 能力依赖验收同单共存，执行必然越界）。纯函数零 IO 零
/// LLM；命中处置（系统评论 + WARN）由调用方决定，**不拦截派发、不回灌
/// LLM**——本函数只产提示素材。
pub fn feasibility_cross_scan(text: &str) -> (Vec<&'static str>, Vec<&'static str>) {
    let frozen: Vec<&'static str> = FEASIBILITY_FROZEN_TERMS
        .iter()
        .copied()
        .filter(|t| text.contains(t))
        .collect();
    let capability: Vec<&'static str> = FEASIBILITY_CAPABILITY_TERMS
        .iter()
        .copied()
        .filter(|t| text.contains(t))
        .collect();
    (frozen, capability)
}

/// 交叉命中时落单的系统评论正文（提示面；调用方以 `Actor::system("board")`
/// + `CommentType::System` 落库，与里程碑/降级评论同构）。
pub fn feasibility_hint_comment(frozen: &[&str], capability: &[&str]) -> String {
    format!(
        "⚡ 可实现性自查提示：本单同时出现冻结约束类表述（{}）与能力开放类表述（{}）\
——「不许动」与「要引入新」同单共存时执行必然越界。请对照仓库事实自查，或把\
能力开放拆为前置子单。（机械粗筛提示，不拦截派发；误报请忽略）",
        frozen.join("、"),
        capability.join("、"),
    )
}
