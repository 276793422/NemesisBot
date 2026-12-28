//! LLM 反思通道（Forge 化重构批二，G1/G2/G3/G7）。
//!
//! 旧形态三重设计缺陷（用户拍板「这是个 BUG，最终结果就是什么都学不到」）：
//! - 采样 60 条×120 字符——「多步仪式」被截成无序列的碎片拼贴，结构性
//!   不可见；
//! - 触发 20-sweep 闸且计数器内存态——重启归零，频繁重启设备可能从未
//!   反思（计数器已随批一持久化进画像文件，本模块提供触发判定纯函数）；
//! - 提示词无序列意识——即便采到完整链路也不知道要输出步骤。
//!
//! 新形态：
//! - 输入 = [`super::collection::collect_dialogue_after_scope`] 的**全量结构化行**
//!   （user 500 字摘录 + assistant 工具时间线投影），按会话分组保序；
//! - 提示词带**序列意识**（明确要求识别多步仪式并输出 steps 数组）+
//!   **ledger 上下文**（上次反思结论回灌——知识复利：不重复、可细化）；
//! - 结论落 ledger（`<ws>/forge/userprofile/reflections.jsonl`），负反馈
//!   事件（veto/rewind）由 surface/rewind 臂另行落 events.jsonl 进 prompt
//!   的负样本注记面（证据面从「无」到「有」）。

use std::path::Path;

use super::bridge::{LessonEntry, ObservationEntry};
use super::collection::DialogueRow;
use super::mining::SignalCard;
use super::store::{HabitEntry, KIND_HABIT, KIND_LESSON, MAX_EVIDENCE};

/// 反思触发：sweep 计数闸缺省值（config `user_profile.reflect_every_sweeps`
/// 可调）。
pub const REFLECT_EVERY_SWEEPS_DEFAULT: u32 = 20;
/// 反思触发：窗内新增用户消息数闸缺省值（config
/// `user_profile.reflect_min_new_messages` 可调；G1 主触发——活跃用户
/// 两天就能攒够 25 条新消息，不必等 20 个小时 tick）。
pub const REFLECT_MIN_NEW_MESSAGES_DEFAULT: u32 = 25;
/// 观察提名下限（2026-11-24 接口二·待确认观察）：habit 类结论低于置信度
/// 闸但**高于本值** = 观察提名（交人工裁决）；低于本值 = 明显弱信号，
/// 连提名都不配（防队列洪泛）。半程带设计：threshold 0.7 时观察带 =
/// [0.5, 0.7)。
pub const OBSERVATION_MIN_CONFIDENCE: f64 = 0.5;
/// 反思摘要总预算（字符）。超出丢最旧会话并加诚实注记。
const DIGEST_MAX_CHARS: usize = 24000;
/// user 消息摘录长度。
const USER_EXCERPT_CHARS: usize = 500;
/// assistant 消息摘录长度（assistant 输出长，投影更短）。
const ASSISTANT_EXCERPT_CHARS: usize = 200;
/// 反思候选类别白名单（含扩容位 environment/quality_bar）。
pub const REFLECT_CATEGORIES: &[&str] = &[
    "workflow",
    "correction",
    "tool_preference",
    "style",
    "environment",
    "quality_bar",
];

/// 反思触发判定（纯函数；G1 触发重构）：
/// - sweep 计数到顶（持久化计数器 [`super::store::UserProfile::sweeps_since_reflect`]）
///   或窗内新增用户消息 ≥ `min_new` → 触发；
/// - `reflect_every` 归一 ≥1（除零防御）；`min_new` 由 config 访问器
///   归一（0 = 回落缺省 25）。
pub fn should_reflect(
    sweeps_since_reflect: u32,
    reflect_every: u32,
    new_user_msgs: usize,
    min_new: u32,
) -> bool {
    let every = reflect_every.max(1);
    if sweeps_since_reflect >= every {
        return true;
    }
    if min_new > 0 && new_user_msgs >= min_new as usize {
        return true;
    }
    false
}

/// 反思输入摘要（根修）：按会话分组、组内时间保序——user 行 500 字
/// 摘录，assistant 行 200 字 + 工具时间线投影（`tools: a, b`）。总预算
/// [`DIGEST_MAX_CHARS`]：从最新会话往回装填，放不下的更早会话整体丢弃并
/// 在头部加诚实注记（不让 LLM 在无声截断的碎片上归纳）。
pub fn build_digest(rows: &[DialogueRow]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    // 按会话分组（首次出现序 = 时间序；rows 时间升序由采集层保证）。
    let mut order: Vec<&str> = Vec::new();
    let mut groups: std::collections::HashMap<&str, Vec<&DialogueRow>> = Default::default();
    for r in rows {
        if !groups.contains_key(r.session.as_str()) {
            order.push(&r.session);
        }
        groups.entry(r.session.as_str()).or_default().push(r);
    }
    // 从最新会话往回装填预算。
    let mut kept_rev: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut dropped = 0usize;
    for session in order.iter().rev() {
        let block = render_session(session, groups.get(session).expect("grouped above"));
        if used + block.len() > DIGEST_MAX_CHARS && !kept_rev.is_empty() {
            dropped = order.len() - kept_rev.len();
            break;
        }
        used += block.len();
        kept_rev.push(block);
    }
    if dropped == 0 && kept_rev.len() < order.len() {
        // 单块超预算且是唯一块：整体保留（诚实展示畸形会话，不静默丢）。
        dropped = order.len() - kept_rev.len();
    }
    let mut out = String::new();
    if dropped > 0 {
        out.push_str(&format!("（更早 {dropped} 个会话超出摘要预算，已截去）\n"));
    }
    for block in kept_rev.iter().rev() {
        out.push_str(block);
    }
    out
}

/// 单会话块渲染。
///
/// 批 C ② 完整化：assistant 行投影补三面——**文件种类**（`file_changes`/
/// `deliverables` 扩展名分类，工作域读法素材）、**中间轮叙述**（work 时间线
/// text 缩进行，模型「怎么干的」过程读法素材）、**模型名**（切换行为读法
/// 素材）；user 行带**来源通道**标记（IM vs Dashboard 风格读法素材）。
/// 全部缺省跳过（空 = 不加标签，摘要紧凑优先）。
fn render_session(session: &str, rows: &[&DialogueRow]) -> String {
    let mut out = format!("### 会话 {session}\n");
    for (i, r) in rows.iter().enumerate() {
        if r.role == "user" {
            let excerpt: String = r.content.chars().take(USER_EXCERPT_CHARS).collect();
            let channel = if r.channel.is_empty() {
                String::new()
            } else {
                format!("@{}", r.channel)
            };
            out.push_str(&format!("{}. [用户{channel}] {excerpt}\n", i + 1));
        } else {
            let excerpt: String = r.content.chars().take(ASSISTANT_EXCERPT_CHARS).collect();
            let mut tags = String::new();
            if !r.work_tools.is_empty() {
                tags.push_str(&format!(" | 工具: {}", r.work_tools.join(", ")));
            }
            if !r.file_kinds.is_empty() {
                tags.push_str(&format!(" | 文件: {}", r.file_kinds.join(",")));
            }
            if !r.model.is_empty() {
                tags.push_str(&format!(" | 模型: {}", r.model));
            }
            out.push_str(&format!("{}. [助手{tags}] {excerpt}\n", i + 1));
            for note in &r.work_notes {
                out.push_str(&format!("    · {note}\n"));
            }
        }
    }
    out
}

/// 反思通道：LLM 按主语分型归纳 →（习惯候选，教训候选，观察提名）三元组。
/// **反思通道产物 auto=false**，与挖掘器固定产物分桶。
/// `prior_conclusions` = ledger 尾部结论（知识复利上下文）；`threshold` =
/// 置信度闸（config）。
///
/// 提示词四要素：① **主语分型**（批 A——同一信号两种读法：主语=用户的
/// 稳定偏好归 `habit`（画像注入面），主语=助手自身的失误/低效/系统性
/// 问题归 `lesson`（分流 bridge 队列给 Forge 自学习，不丢弃也不伪装成
/// 用户习惯）；② 序列意识（明确要求识别**跨消息的多步仪式**，输出
/// steps 数组，G3）；③ 负样本注记（veto/forget/rewind 事件摘要——被否决
/// 的归纳不再提）；④ ledger 回灌（已有结论不重复，可细化补充步骤）。
///
/// 三元组第三元（2026-11-24 接口二）：habit 类结论落**边缘带**
/// `[OBSERVATION_MIN_CONFIDENCE, threshold)` → 观察提名（bridge 队列，
/// Dashboard「待确认观察」人工裁决——确认入画像/忽略转负样本）；lesson
/// 类低置信 = 丢弃（教训消费面在 Forge，无人工确认面）。
///
/// 批二（话术 AI 化 §4.3）：`signals` = 本拍触发的信号卡（进 prompt
/// 「确定性信号」节，参考话术供 AI 自行措辞）；`existing_rules` = 画像
/// 既有规则化条目（rule_id + 当前话术，取自 sweep 开头快照）——AI 可
/// 点名改写历史兜底条目（不止本拍新卡）。返回值 habit 槽升级为
/// [`ReflectedHabit`]（条目 + 可选 rule_ids 回填）。
///
/// 批三（语义分型，2026-11-26）：`scope` = 本反思所属画像（位置兜底锚
/// ）——prompt 增加归属画像判定指令，每条 habit/observation 结论可带
/// `scope` 提案（lesson 无此维度；observation 提名时同字段钉死归属——
/// 横扫 2026-11-26：确认落库按条目自带 scope 路由，不再依赖 handler
/// 参数；缺省/未知 = 本 scope，旧响应零迁移）。
#[allow(clippy::type_complexity)]
pub(crate) fn reflect_semantic_habits(
    caller: &std::sync::Arc<dyn crate::reflector_llm::LLMCaller>,
    rows: &[DialogueRow],
    prior_conclusions: &[String],
    negative_events: &[serde_json::Value],
    rt: &tokio::runtime::Handle,
    threshold: f64,
    signals: &[SignalCard],
    existing_rules: &[(String, String)],
    scope: super::store::ProfileScope,
) -> Result<(Vec<ReflectedHabit>, Vec<LessonEntry>, Vec<ObservationEntry>), String> {
    let digest = build_digest(rows);
    if digest.trim().is_empty() {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    let now = chrono::Local::now().to_rfc3339();
    let mut prompt = String::from(
        "以下是某用户近期与 AI 助手的对话记录（按会话与时间顺序排列）。请按**主语**分两类归纳：\n\n\
         1. kind=\"habit\"：该**用户**稳定的偏好/习惯（工作流形态、风格、工具偏好、环境、质量标准）\
         ——用于让助手更懂这位用户、配合得更顺手；\n\
         2. kind=\"lesson\"：**助手自身**的失误/低效/系统性问题（例如工具用法反复出错、流程走了弯路、\
         交付形态不合需求被返工）——这些是给助手改进用的教训，不是用户的习惯。\n\n\
         判定方法：这条结论的主语是用户还是助手？用户怎么做事 → habit；助手哪里做得不好 → lesson。\
         两类都输出，不要互相伪装（不要把助手的失误写成用户的偏好，也不要把用户的习惯写成助手的教训）。\n\
         两类都只限风格与流程层面，绝不包含权限、审批、安全相关语义。\n\n\
         注意：\n\
         - 跨多条消息的**多步流程仪式**请识别为 workflow 条目，\
         并把每个阶段写进 steps 数组（按执行顺序，每步一句话）；\
         阶段内容必须取自记录中该用户**实际说过/做过的事**，禁止套用任何预设流程模板；\n\
         - 协作节奏维度（与信号卡同向覆盖，谁先有证据谁上榜）：**开场形态**\
         （用户是开场即派活还是寒暄铺垫）、**催促模式**（等待中会不会复述/催促）、\
         **分工风格**（微观管理型高频插细节指令 vs 派单型派后沉默）、**返工节奏**\
         （迭代型先快出再看 vs 一次成型型先对齐方案）；有跨会话证据时输出为条目；\n\
         - 所有结论必须能在记录中找到原文依据；禁止编造、脑补或照搬任何示例形态；\
         只在有充分证据时输出，单次偶然行为不算；\n\
         - content 必须一句话（不含换行）。",
    );
    // 批三：归属画像分型指令（habit 结论直接生效；observation 走观察
    // 提名队列，同字段钉死归属、确认时按其路由；lesson 落 bridge 队列
    // 无归属画像维度）。缺省 = 本反思所属画像（位置兜底，旧响应零迁移）。
    let scope_name = match scope {
        super::store::ProfileScope::Dialogue => "对话画像",
        super::store::ProfileScope::Project => "项目画像",
    };
    prompt.push_str(&format!(
        "\n\n**归属画像分型**（每条 kind=\"habit\" 的结论都要判断 scope）：\
         内容属于「项目协作/项目工作方式」（项目流程仪式、仓库内协作规范、\
         跨轮续跑机制等）→ \"scope\": \"project\"；个人偏好/风格/环境 → \
         \"scope\": \"dialogue\"；不确定 → 省略该字段（缺省 = 本反思所属\
         画像，当前为{scope_name}）。"
    ));
    // 确定性信号节（批二 §4.3）：本拍触发的信号卡 + 既有规则化条目清单
    // ——AI 是第一写作者（参考话术不是标准答案），可合并同族信号并在
    // rule_ids 中点名（对号入座归并的前提）。
    if !signals.is_empty() {
        prompt.push_str(
            "\n\n本拍确定性信号（程序按阈值数数自动触发，供你参考）。\
             请**用你自己的话**总结这些习惯——参考话术不是标准答案；\
             多条同族信号可合并为一条结论，并在该结论的 rule_ids 数组中\
             列出全部对应规则 id：",
        );
        for s in signals {
            let mut line = format!("\n- [{}] {}", s.rule_id, s.fallback_statement);
            if !s.steps.is_empty() {
                line.push_str(&format!("（步骤：{}）", s.steps.join(" → ")));
            }
            if !s.evidence.is_empty() {
                line.push_str(&format!("（证据：{}）", s.evidence.join("；")));
            }
            prompt.push_str(&line);
        }
    }
    if !existing_rules.is_empty() {
        prompt.push_str(
            "\n\n画像中已有的条目（若你的某条结论与下面某条**实质相同**——\
             即使措辞不同——必须在该结论的 rule_ids 中点名其规则 id，\
             该习惯会被确认为再次命中；不要为实质相同的结论另立新条。\
             若是对某条的更好表述，点名后原地改写；合并多条时列出全部 id）：",
        );
        for (id, wording) in existing_rules {
            prompt.push_str(&format!("\n- [{id}] {wording}"));
        }
    }
    if !prior_conclusions.is_empty() {
        prompt.push_str(
            "\n\n此前已归纳的结论（不要原样重复；如本轮证据支持，可给出 steps 细化版本）：",
        );
        for c in prior_conclusions {
            prompt.push_str(&format!("\n- {c}"));
        }
    }
    if !negative_events.is_empty() {
        prompt.push_str("\n\n用户曾否决/回退以下归纳（不要再次提出同类结论）：");
        for ev in negative_events {
            let kind = ev.get("kind").and_then(|k| k.as_str()).unwrap_or("?");
            let content = ev.get("content").and_then(|c| c.as_str()).unwrap_or("");
            if content.is_empty() {
                prompt.push_str(&format!("\n- [{kind}]"));
            } else {
                prompt.push_str(&format!("\n- [{kind}] {content}"));
            }
        }
    }
    prompt.push_str(&format!(
        "\n\n只输出 JSON 数组，每项 {{\"kind\": \"habit\"|\"lesson\", \
         \"scope\": \"dialogue\"|\"project\", \"category\": \"{}\", \
         \"content\": \"<一句话陈述>\", \"confidence\": <0.0-1.0>, \
         \"steps\": [\"步骤1\", \"步骤2\"], \
         \"rule_ids\": [\"规则id\"]}}（kind/scope 缺省按 habit/本画像；\
         steps/rule_ids 可省略——rule_ids 只能取自上文信号与既有条目给出的\
         规则 id）。无稳定结论则输出 []。\n\n对话记录：\n{digest}",
        REFLECT_CATEGORIES.join("|")
    ));
    let resp =
        rt.block_on(caller.chat("你是用户行为分析师。只输出 JSON。", &prompt, Some(2048)))?;
    parse_reflection_response(&resp, &now, threshold, scope)
}

/// 反思 habit 产物（批二 §4.3）：条目 + 可选 rule_ids 回填。`rule_ids`
/// 空 = 纯 AI 自发结论（现行为，upsert by content）；非空 = AI 点名了
/// 规则身份证（sweep 末尾临界区按 id 原地改写/合并既有条目）。
/// 批三：`target_scope` = AI 提案归属画像（scope 字段缺省/未知 = 本反思
/// 所属 scope 位置兜底）；路由规则（改写恒留本 scope / 插入跨文件）在
/// mod.rs 短临界区。
pub(crate) struct ReflectedHabit {
    pub entry: HabitEntry,
    pub rule_ids: Vec<String>,
    pub target_scope: super::store::ProfileScope,
}

/// 反思响应提取（数组感知）：[`crate::reflector_llm::extract_json`] 只认
/// `{...}` 对象段（first `{` → last `}`），而反思响应按提示词约定是**数组**
/// 形态——对象段提取会把数组切成元素片段永远解析失败。这里先做 `[...]`
/// 数组段提取（首 `[` → 尾 `]`），失败回落单对象（模型偶尔只回一条结论时
/// 包成单元素数组；对象须带 `category` 才认——裸 JSON 对象误回不收）。
fn extract_entry_values(resp: &str) -> Option<Vec<serde_json::Value>> {
    let trimmed = resp.trim();
    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']'))
        && end > start
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&trimmed[start..=end])
        && let Some(arr) = v.as_array()
    {
        return Some(arr.clone());
    }
    let obj = crate::reflector_llm::extract_json(resp)?;
    if obj.get("category").is_some() {
        Some(vec![obj])
    } else {
        None
    }
}

/// 反思响应解析（纯函数可单测）。纪律沿旧实现：类别白名单（扩容位
/// environment/quality_bar）、换行拒绝、长度截断、置信度 clamp 后过闸；
/// steps 数组清洗（[`HabitEntry::sanitize_steps`]）。
/// 批 A：`kind` 分型解析——缺省/未知值回落 habit（旧响应零迁移）；
/// `lesson` 项构造 [`LessonEntry`]（confidence 同闸、同白名单、evidence
/// 解析截断），与 habit 项分流返回。
/// 接口二（2026-11-24）：habit 类结论落边缘带
/// `[OBSERVATION_MIN_CONFIDENCE, threshold)` → [`ObservationEntry`] 观察提名
/// 第三元（不自动生效也不丢弃，人工裁决）；lesson 类低置信 = 丢弃。
/// 批二（话术 AI 化 §4.3）：habit 类结论可选 `rule_ids` 数组回填
/// （LLM 从给定域内选的规则身份证；空 = 纯 AI 自发结论，现行为）——
/// 条目本体 `rule_id` 字段保持空，改写/插入落库时由编排层定夺。
/// 批三（语义分型，2026-11-26）：可选 `scope` 字段解析——显式
/// `"dialogue"`/`"project"` 采纳，缺省/未知 = `fallback_scope`（本反思
/// 所属画像，位置兜底，旧响应零迁移）；产出 `ReflectedHabit.target_scope`。
pub(crate) fn parse_reflection_response(
    resp: &str,
    now: &str,
    threshold: f64,
    fallback_scope: super::store::ProfileScope,
) -> Result<(Vec<ReflectedHabit>, Vec<LessonEntry>, Vec<ObservationEntry>), String> {
    let arr = extract_entry_values(resp).ok_or("reflect response is not valid JSON")?;
    let mut habits = Vec::new();
    let mut lessons = Vec::new();
    let mut observations = Vec::new();
    for item in arr {
        let content = item.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let category = item
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("style");
        let confidence = item
            .get("confidence")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let kind = item
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or(KIND_HABIT);
        let content = content.trim();
        if content.is_empty() || content.contains('\n') || content.contains('\r') {
            continue; // 空陈述 / 夹带换行（会伪造注入行结构）= 整条跳过
        }
        if !REFLECT_CATEGORIES.contains(&category) {
            continue;
        }
        let steps: Vec<String> = item
            .get("steps")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str())
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();
        let evidence: Vec<String> = item
            .get("evidence")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str())
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();
        // 先钳制再过阈值：>1.0 的候选经 clamp 后仍可参与比较。
        let confidence = confidence.clamp(0.0, 1.0);
        // 边缘带（接口二·待确认观察）：habit 类低于置信度闸但高于观察
        // 下限 = 观察提名（人工裁决）；lesson 类低置信 = 丢弃（教训无
        // 人工确认面，弱教训进 Forge 队列只会稀释消费面）。
        if confidence < threshold {
            if kind != KIND_LESSON && confidence >= OBSERVATION_MIN_CONFIDENCE {
                // 提名即钉归属画像（与 habit 同一 `scope` 字段语义：显式
                // 采纳，缺省/未知 = 位置兜底）——确认落库按此路由，不依赖
                // handler 参数（旧队列文件缺键 = 空串，confirm 侧回落参数）。
                let obs_scope = match item.get("scope").and_then(|v| v.as_str()) {
                    Some("project") => super::store::ProfileScope::Project,
                    Some("dialogue") => super::store::ProfileScope::Dialogue,
                    _ => fallback_scope,
                };
                observations.push(ObservationEntry {
                    id: String::new(), // bridge::append_observations 入队时分配
                    ts_ms: chrono::Utc::now().timestamp_millis(),
                    kind: "observation".into(),
                    category: category.to_string(),
                    content: content.chars().take(200).collect(),
                    confidence,
                    steps: HabitEntry::sanitize_steps(&steps),
                    scope: obs_scope.slug().to_string(),
                    status: super::bridge::OBS_STATUS_PENDING.into(),
                    resolved_ts_ms: None,
                });
            }
            continue;
        }
        if kind == KIND_LESSON {
            lessons.push(LessonEntry {
                id: String::new(), // bridge::append_lessons 入队时分配
                ts_ms: chrono::Utc::now().timestamp_millis(),
                kind: KIND_LESSON.into(),
                category: category.to_string(),
                content: content.chars().take(200).collect(),
                confidence,
                evidence: {
                    let mut e = evidence;
                    e.truncate(MAX_EVIDENCE);
                    e
                },
                session_count: 0, // 反思单批归纳无精确会话计数，诚实填 0
                status: super::bridge::LESSON_STATUS_PENDING.into(),
            });
            continue;
        }
        let mut entry = HabitEntry {
            category: category.to_string(),
            // 单行约束已由换行拒绝保证；长度截 200 字符防 LLM 长篇。
            content: content.chars().take(200).collect(),
            confidence,
            hits: 1,
            first_seen: now.to_string(),
            last_seen: now.to_string(),
            status: super::store::STATUS_ACTIVE.into(),
            pinned: false,
            steps: HabitEntry::sanitize_steps(&steps),
            scope: String::new(),
            evidence: Vec::new(),
            auto: false,
            kind: KIND_HABIT.into(),
            source: String::new(),
            rule_id: String::new(),
            legacy_backfilled: false,
        };
        entry.evidence.truncate(MAX_EVIDENCE);
        // rule_ids 回填提取（批二 §4.3）：LLM 从给定域内选的规则身份证。
        // 域外/重复清洗在编排层（临界区）做——解析层只收字符串，不做域
        // 判定（域 = 本拍信号卡 ∪ 既有条目，编排层两集齐备）。防呆上限
        // 8 个（正常合并 ≤3，LLM 刷屏按截断处理）。
        let rule_ids: Vec<String> = item
            .get("rule_ids")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .take(8)
                    .collect()
            })
            .unwrap_or_default();
        // scope 提案解析（批三）：显式值采纳，缺省/未知 = 位置兜底。
        let target_scope = match item.get("scope").and_then(|v| v.as_str()) {
            Some("project") => super::store::ProfileScope::Project,
            Some("dialogue") => super::store::ProfileScope::Dialogue,
            _ => fallback_scope,
        };
        habits.push(ReflectedHabit {
            entry,
            rule_ids,
            target_scope,
        });
    }
    Ok((habits, lessons, observations))
}

// ---------- ledger（反思结论持久化，知识复利面） ----------

/// ledger 路径（`<ws>/forge/userprofile/reflections.jsonl`）。
fn ledger_path(workspace: &Path) -> std::path::PathBuf {
    workspace
        .join("forge")
        .join("userprofile")
        .join("reflections.jsonl")
}

/// 追加一轮反思记录（`{ts_ms, conclusions}`；失败静默——学习侧旁路数据）。
/// 持 WRITE_LOCK（复查 2026-11-25：prune_ledger 引入后的 RMW 竞窗防线，
/// bridge/collection 同族模式）。
pub fn append_ledger(workspace: &Path, conclusions: &[String]) {
    if conclusions.is_empty() {
        return;
    }
    let path = ledger_path(workspace);
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let record = serde_json::json!({
        "ts_ms": chrono::Utc::now().timestamp_millis(),
        "conclusions": conclusions,
    });
    let Ok(line) = serde_json::to_string(&record) else {
        return;
    };
    let _w = LEDGER_WRITE_LOCK.lock();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

/// ledger 写串行（append_ledger ↔ prune_ledger_older_than 的 RMW 竞窗
/// 防线；bridge.rs / collection.rs / telemetry.rs 同族模式）。
static LEDGER_WRITE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 清理反思 ledger：`ts_ms` 早于 `cutoff_ms` 的行整行删除（其余原样保留，
/// 损坏行不过滤——不吃数据）。ledger 的唯一消费者是反思 prompt 回灌
/// （read_recent_conclusions 只取尾部窗口），清理不伤语义。**全程持
/// LEDGER_WRITE_LOCK**。非零删除才原子写回。返回删除条数。缺文件 = Ok(0)。
pub fn prune_ledger_older_than(workspace: &Path, cutoff_ms: i64) -> Result<usize, String> {
    let path = ledger_path(workspace);
    let _w = LEDGER_WRITE_LOCK.lock();
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("read reflections: {e}")),
    };
    let mut pruned = 0usize;
    let mut out = String::new();
    for line in content.lines() {
        let ts = serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|v| v.get("ts_ms").and_then(|t| t.as_i64()));
        match ts {
            Some(ts) if ts < cutoff_ms => {
                pruned += 1;
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    if pruned == 0 {
        return Ok(0);
    }
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), out.as_bytes(), 0o600)
        .map_err(|e| format!("write reflections: {e}"))?;
    Ok(pruned)
}

/// 读最近 `limit` 条结论（时间升序尾部取回；反思 prompt 的回灌上下文）。
/// 缺失/损坏 = 空 vec。tail-before-parse：行倒序、行内结论也倒序，逐条
/// push 到 limit 即止，最后整体 reverse 还原升序（复查 2026-11-25 批 D
/// ——旧行为全量解析后丢头部；注意 ledger 行内是多结论数组，只反行不反
/// 行内会把同一行的结论顺序翻掉、整行 push 后判 limit 也会越过条数闸）。
pub fn read_recent_conclusions(workspace: &Path, limit: usize) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let path = ledger_path(workspace);
    let Ok(content) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut tail = Vec::new();
    'outer: for line in content.lines().rev() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(arr) = v.get("conclusions").and_then(|c| c.as_array()) {
            for c in arr.iter().rev().filter_map(|c| c.as_str()) {
                tail.push(c.to_string());
                if tail.len() >= limit {
                    break 'outer;
                }
            }
        }
    }
    tail.reverse();
    tail
}

#[cfg(test)]
mod tests;
