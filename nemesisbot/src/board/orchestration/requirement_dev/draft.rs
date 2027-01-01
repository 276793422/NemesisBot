//! 需求开发流程 · 步骤 2/8（方案设计+方案确认）。
//!
//! 拍板模型：**步骤单不干活，步骤单创建子 issue 干活**——步骤 2 固定步骤单
//! （`req_step`）永不重建；本模块驱动它创建的方案起草**子单**（`req_draft`，
//! 属于 `is_auxiliary_child_origin`，不污染实单计数/预算/项目收口判定；
//! `required_profession = "architecture"`）干活，子单结果返回步骤单呈现给
//! 用户；人工打回 = 关闭当前子单、再建一张**新子单**（不是新建步骤单）。
//!
//! 职责边界（独立编排，不复制引擎）：
//! - **起草发起（[`start_draft_round`]）**：项目创建（`on_created`）或确认卡
//!   驳回后，保障顶层伞单与步骤单在场，挂一张架构起草子单（parent = 步骤 2
//!   固定步骤单，缺席回落伞单），经引擎标准派发 `dispatch_subissue_auto_core`
//!   派发给架构师/规划专家；phase 经 [`steps::complete_step1_and_enter_step2`]
//!   收口（步骤 1 需求识别瞬时完成留痕 + 进入步骤 2 起草中）。
//! - **起草收口与挂卡（[`on_draft_delivered`]）**：起草单交付进 `in_review`
//!   后，由 `review_issue` 顶部前置分流进入（不依赖 `auto_review` 开关）：
//!   解析结构化方案（JSON 优先、结构化 Markdown 次选；解析失败原单回灌重试
//!   ≤2 次，第 3 次走宽松兜底标记 `parse_fallback: true`）→ 落盘项目目录
//!   `docs/plan.md` → 方案摘要以系统评论**返回步骤 2 固定步骤单**（子单结果
//!   回步骤单）→ 确认卡 `TouchpointKind::PlanConfirm` 挂步骤 2 固定步骤单
//!   （强人工闸，`deadline_ms = 0` 永不超时、不可静音；点开步骤单即见结果与
//!   确认卡）→ 经 [`steps::mark_step2_pending_confirm`] 置确认子态（仍在
//!   步骤 2）。**子单交付即完成**（拍板 2026-12-15「子 agent 完成 → 单子
//!   完成 → 给委托方评审 → 委托方评审完 → 转人工评审」）：起草子单交付后
//!   立即收口 `done`，评审语义由委托方步骤 2 单承载——交付即转 `in_review`
//!   （评审中 = 机器初评进行中，通过后 = 待人工裁决；初评 FAIL/人工驳回 =
//!   回炉 `in_progress`），人工 confirm 后步骤单随 [`steps::
//!   confirm_step2_pass_step3_enter_step4`] 的 Complete 留痕转 `done`。
//! - **确认卡收口（[`handle_plan_confirm_resolved`]）**：经接缝 S6 驱动：
//!   - `confirm`：冻结验收标准（支持人工工作台编辑版）+ 同步写回人工修改后的
//!     `docs/plan.md` + 推进 `pending_confirm → active` + 经
//!     [`steps::confirm_step2_pass_step3_enter_step4`] 落步骤 2/3 完成留痕并
//!     进入步骤 4（`phase = planning`）+ 关闭残留承载起草子单
//!     （`in_review → done`，经 [`resolve_carrier_draft`] 定位；新形态子单
//!     交付即 done，此步幂等空转）
//!     + 向伞单追加确认方案引路段并触发拆解链 `spawn_plan_chain`（拆解发车后
//!       由挂点⑥推进步骤 5）；
//!   - `reject`：按建议返工（人工打回不限次，无机器预算死路）——步骤 2 单
//!     回炉 `in_progress`，关闭残留活跃起草子单（→ cancelled），发起新一轮
//!     **新起草子单**，驳回意见随新任务书下发，架构师逐条修正后重新交付、
//!     结果重新返回步骤单；
//!   - `reject_scratch`：推倒重来（人工打回不限次）——步骤 2 单回炉，关闭
//!     残留起草子单，发起新一轮全新起草（不沿用旧方案结构，否决原因随任务书
//!     下发）；
//!   - `cancel`：`pending_confirm → archived`，取消全部未终态隐藏起草单并留痕。
//! - **重启续走（[`recover_drafting_and_confirm`]）**：`RequirementDevFlow::recover`
//!   消费，覆盖步骤 2（起草单中断/待派发/待解析/缺确认卡）、步骤 3
//!   （`acceptance_designing` 被重启打断，瞬时环节补完成）、步骤 4
//!   （拆解链中断 / 子单已在库推进步骤 5）；人工已收口（completed）或
//!   放弃（archived）的项目不再接手。

use std::path::Path;
use std::sync::Arc;

use nemesis_board::models::{
    CommentType, IssueFilter, IssuePatch, NewComment, NewIssue, ProjectPatch, ProjectPhase,
    ProjectStatus, TaskOrigin, TouchpointKind, TouchpointStatus,
};
use nemesis_board::{Actor, BoardStore, Issue, IssueStatus, Project, REQ_DRAFT_ORIGIN_TYPE};
use nemesis_web::handlers::board::touchpoints::{create_plan_confirm_card, now_ms};
use nemesis_workflow_core::plan_chain::{RUNNING_PLANS, plan_chain_cfg};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::board::plan_effect::{PlanChainEnv, spawn_plan_chain};
use crate::board::review::BoardReviewDeps;

/// 方案起草输出解析失败时，对同一张起草单的最多自动回灌重试次数。
///
/// 注：人工驳回（`reject` / `reject_scratch`）**不限次**——拍板语义是「人工
/// 验收循环直到通过」，机器预算死路已废（`MAX_REJECT_ROUNDS` 退役）。
pub(crate) const MAX_DRAFT_PARSE_RETRIES: usize = 2;

/// 起草解析失败回灌重试评论标记（计数锚点）。
pub(crate) const DRAFT_PARSE_RETRY_MARKER: &str = "[DRAFT_PARSE_RETRY]";

/// 机器初评自动重做标记（初评臂计数锚点；挂在步骤 2 单评论流，预算
/// 按「最新人工驳回评论之后」的本标记数计——人工打回自然清零）。
pub(crate) const DRAFT_REVIEW_REDO_MARKER: &str = "[DRAFT_REVIEW_REDO]";

/// 人工驳回评论前缀（reject 臂评论开头；初评重做预算的分段锚——
/// 人工打回即新一轮预算）。
const HUMAN_REJECT_COMMENT_PREFIX: &str = "🔄 方案已驳回";

/// 推倒重来评论前缀（reject_scratch 臂；同上分段锚）。
const HUMAN_REJECT_SCRATCH_PREFIX: &str = "🔄 方案推倒重来";

/// 初评重做预算兜底值（config.board.review.draft_auto_redraft_max 缺省
/// 同值；config 读取失败时用，不让配置故障卡死流程）。
const DRAFT_REDO_BUDGET_FALLBACK: u32 = 3;

/// 方案文档在项目目录中的固定相对路径。
pub(crate) const PLAN_DOC_REL_PATH: &str = "docs/plan.md";

/// 可选原始需求文档在项目目录中的固定相对路径。
pub(crate) const REQUIREMENT_DOC_REL_PATH: &str = "docs/requirement.md";

/// 方案确认后写入伞单描述的引路段标记（幂等防重复追加）。
const CONFIRMED_PLAN_MARKER: &str = "## 已确认技术方案";

/// 读取 `docs/requirement.md` 注入起草提示词时的全文上限（UTF-8 字符
/// 边界截断）：≤ 此值全文注入（小文档不多跑工具轮）；> 此值走导引段
/// （大文档自读架构——上限思维不成立，真实需求文档几十 MB 都可能）。
const MAX_REQUIREMENT_DOC_BYTES: usize = 16 * 1024;

/// 导引段大纲条目上限（防极端文档大纲本身撑爆 prompt）。
const MAX_REQUIREMENT_OUTLINE_ENTRIES: usize = 200;

/// 需求文档镜像副本在执行根内的相对路径（执行根 = `<项目>/code/` 时由
/// `crate::board::local_dispatch` 在本机派发时复制 `docs/requirement.md`
/// 而来——board 项目 loop 围栏 root = 执行根且 restrict 强制 true，原文在
/// 执行根外一层，读族界外同拒；镜像让全文围栏内可读）。描述导引段**不**
/// 静态声称本路径（建单时不知派发形态：执行根 = 项目目录 / 集群 worker
/// 执行副本里 `docs/requirement.md` 直接可读，镜像只在本机 code/ 臂发生）
/// ——指向本路径的指引由派发侧路径注记动态给出。
pub(crate) const REQUIREMENT_DOC_MIRROR_REL: &str = ".board/requirement.md";

/// 需求文档路径注记的段标题（导引段指引语与本机派发侧注记段标题同源
/// 引用——两处各写各的字面量会漂移成「指引指向一个不存在的标题」）。
pub(crate) const REQUIREMENT_DOC_PATH_NOTE_TITLE: &str = "需求文档路径注记";

/// 判断需求文档是否超出全文注入上限（镜像判定与导引段判定的同源闸）。
pub(crate) fn requirement_doc_over_cap(raw_len: usize) -> bool {
    raw_len > MAX_REQUIREMENT_DOC_BYTES
}

/// 镜像失败时的降级段（`crate::board::local_dispatch` 派发侧消费）：
/// 截断全文 + 失败原因注记，保证信息可用（旧行为保底）。段标题与成功
/// 臂注记同源——无论镜像成败，任务卡顶部段都叫「需求文档路径注记」，
/// 导引段的指引恒能对上标题。
pub(crate) fn requirement_doc_fallback_section(trimmed: &str, reason: &str) -> String {
    format!(
        "\n[{REQUIREMENT_DOC_PATH_NOTE_TITLE}（系统注入）]\n\n\
         本任务执行根是项目的 code/ 子目录。项目需求文档 `docs/requirement.md` 是项目目录根\
         相对路径——不在执行根内，按任务卡里的写法读取不到。\
         需求文档镜像失败（{reason}），以下为截断全文（注入上限 {} KB）；\
         如需更多内容请在交付评论中说明。\n\n{}\n\n",
        MAX_REQUIREMENT_DOC_BYTES / 1024,
        truncate_utf8(trimmed, MAX_REQUIREMENT_DOC_BYTES)
    )
}

/// 镜像成功时的路径注记（`crate::board::local_dispatch` 本机 code/ 臂
/// 前置进任务卡顶部）：**覆盖式**指引——任务描述导引段指的
/// `docs/requirement.md` 是项目目录根相对路径，执行根 = code/ 时不在执行
/// 根内（相对路径解析进 code/ 落空、绝对路径默认被围栏拒），必须明说
/// 「那个路径不适用、读这个」，不能让两个路径信息并排由模型自行取舍
/// （并排 = 先试读界外路径吃一次拒绝）。
pub(crate) fn requirement_doc_mirror_note() -> String {
    format!(
        "\n[{REQUIREMENT_DOC_PATH_NOTE_TITLE}（系统注入）]\n\n\
         本任务执行根是项目的 code/ 子目录。项目需求文档 `docs/requirement.md` 是项目目录根\
         相对路径——不在执行根内，按任务卡里的写法读取不到。需求文档全文已镜像到\
         执行根内：`{REQUIREMENT_DOC_MIRROR_REL}`（相对执行根，read_file 可读）——\
         请分段读取该镜像副本（支持 offset/limit 行参数）。\
         镜像是系统预置的只读输入，不要修改或删除。\n\n"
    )
}

/// 从 markdown 文本提取章节大纲（(1-based 起始行, 标题原文) 列表）。
/// 代码围栏内的 `#`（注释/shebang）不算标题——围栏状态机按 CommonMark
/// 简化：行首 ≤3 空格缩进 + ≥3 个同种围栏字符（``` 或 ~~~）即切态。
fn extract_markdown_outline(raw: &str, max_entries: usize) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut in_fence = false;
    let mut fence_char = ' ';
    for (idx, line) in raw.split_inclusive('\n').enumerate() {
        let trimmed_end = line.trim_end();
        let indent = trimmed_end.len() - trimmed_end.trim_start().len();
        let t = trimmed_end.trim_start();
        let fence_run = |c: char| {
            indent <= 3 && t.starts_with(c) && t.chars().take_while(|&ch| ch == c).count() >= 3
        };
        if !in_fence && (fence_run('`') || fence_run('~')) {
            in_fence = true;
            fence_char = if t.starts_with('~') { '~' } else { '`' };
            continue;
        }
        if in_fence {
            if fence_run(fence_char) {
                in_fence = false;
            }
            continue;
        }
        // ATX 标题：缩进 ≤3 空格 + #{1,6} 后跟空格或行尾（4 空格缩进 =
        // 代码块，其中的 # 不是标题）。
        let hashes = t.chars().take_while(|&ch| ch == '#').count();
        if indent <= 3 && (1..=6).contains(&hashes) {
            let rest = &t[hashes..];
            if rest.is_empty() || rest.starts_with(' ') {
                out.push((idx + 1, t.trim_end().to_string()));
                if out.len() >= max_entries {
                    break;
                }
            }
        }
    }
    out
}

/// 载入项目 `docs/requirement.md`（两版注入段共用的单一读取点）。文档
/// 缺席 / 空 / 不可读（含非 UTF-8）= None——与派发侧镜像的缺席判定同源
/// （同为 `read_to_string` Err → 无注入），不会出现「注入段声称有文档、
/// 派发侧却读不到」的分叉。
struct RequirementDoc {
    /// 原文（行号基准：大纲行号按原文 1-based 计）。
    raw: String,
    /// trim 后正文（规模统计与全文注入用）。
    trimmed: String,
}

fn load_requirement_doc(project: &Project) -> Option<RequirementDoc> {
    let dir = project.directory.as_deref()?.trim();
    if dir.is_empty() {
        return None;
    }
    let path = Path::new(dir).join(REQUIREMENT_DOC_REL_PATH);
    let raw = std::fs::read_to_string(&path).ok()?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    Some(RequirementDoc { raw, trimmed })
}

/// 章节大纲渲染（两版超限注入段共用）：标题行 + `- L{行号}  {标题}` 列
/// 表；条目达上限时追加 `overflow_note`（两版措辞不同——描述版指路原文，
/// 初评版无原文可读，如实说明未列出）。
fn render_requirement_outline(raw: &str, overflow_note: &str) -> String {
    let outline = extract_markdown_outline(raw, MAX_REQUIREMENT_OUTLINE_ENTRIES);
    let mut s = String::from("章节大纲（标题 → 起始行）：\n");
    for (line_no, title) in &outline {
        s.push_str(&format!("- L{line_no}  {title}\n"));
    }
    if outline.len() >= MAX_REQUIREMENT_OUTLINE_ENTRIES {
        s.push_str(overflow_note);
    }
    s
}

/// 起草单描述消费的注入段（随单落库、随派发任务卡进入执行者 prompt）：
/// - ≤ `MAX_REQUIREMENT_DOC_BYTES`：全文注入（`## 原始需求文档` 标题）；
/// - 超限：导引段（`## 需求文档导引` 标题）——规模 + 读取指引 + 章节
///   大纲，正文不进 prompt。
///
/// **导引段必须形态中立**（建单时落库，不知日后派发到哪）。`docs/
/// requirement.md` 是项目目录根相对路径，在三个执行环境里两个直接
/// 成立：执行根 = 项目目录（本机回落臂）、集群 worker 执行副本（派发
/// 基线 = 当下工作集，`docs/requirement.md` 不在 .gitignore 排除清单，
/// 随包到达 worker 执行根）。唯一不成立的本机 code/ 臂（原文在围栏外）
/// 由派发侧路径注记动态覆盖——导引段只做指引，不静态声称镜像副本在场
/// （声称「已放置镜像」而实际不在 = 给集群 worker 一个必失败的读取）。
///
/// 返回完整 section 文本（含标题行）；文档缺席/空 = None。
fn read_requirement_section(project: &Project) -> Option<String> {
    let doc = load_requirement_doc(project)?;
    if !requirement_doc_over_cap(doc.trimmed.len()) {
        return Some(requirement_fulltext_section(&doc.trimmed));
    }
    let total_lines = doc.raw.split_inclusive('\n').count();
    let mut s = format!(
        "\n## 需求文档导引（docs/requirement.md，全文 {total_lines} 行 / {bytes} 字节，未随本单附带）\n\n\
         需求文档超出注入上限，正文不随本单附带。全文在项目目录的 `docs/requirement.md`：\
         请用 read_file 分段读取后按需分析（支持 offset/limit 行参数），\
         不要凭大纲臆测未读章节的内容。\n\
         读取路径以执行环境内实际在场者为准——执行根内没有 `docs/requirement.md` 时\
         （如执行根是项目的 code/ 子目录），以任务卡顶部的「{REQUIREMENT_DOC_PATH_NOTE_TITLE}」为准。\n\n",
        bytes = doc.trimmed.len(),
    );
    s.push_str(&render_requirement_outline(
        &doc.raw,
        &format!(
            "- …（大纲条目已达上限 {MAX_REQUIREMENT_OUTLINE_ENTRIES}，其余章节请按需读取原文）\n"
        ),
    ));
    Some(s)
}

/// 初评 prompt 消费的注入段。初评员是 **NoTools 单发**——没有文件工具、
/// 没有执行根，任何「用 read_file 读取」「镜像副本可读」对它都是执行
/// 不了的指令（能力错配，还会诱导「已核对全文」的幻觉）：
/// - ≤ `MAX_REQUIREMENT_DOC_BYTES`：全文注入（与描述版同一格式——初评
///   员可逐句核对）；
/// - 超限：结构段（`## 需求文档结构` 标题）——规模 + 章节大纲，**零工具
///   指令、零路径声称**。超限场景初评的核对粒度 = 结构级（按大纲章节
///   核对方案覆盖面）；逐句精读全文是验收评审环节（有工具、能取证）的
///   职责，不是初评的尺子。
///
/// 返回完整 section 文本（含标题行）；文档缺席/空 = None。
fn read_requirement_review_section(project: &Project) -> Option<String> {
    let doc = load_requirement_doc(project)?;
    if !requirement_doc_over_cap(doc.trimmed.len()) {
        return Some(requirement_fulltext_section(&doc.trimmed));
    }
    let total_lines = doc.raw.split_inclusive('\n').count();
    let mut s = format!(
        "\n## 需求文档结构（docs/requirement.md，全文 {total_lines} 行 / {bytes} 字节，未随本评审附带）\n\n\
         需求文档超出注入上限，全文未随本评审附带，评审侧也无法用工具读取——\
         章节大纲即本次评审可见的需求结构全貌。\
         初评为结构级核对：按大纲章节核对方案是否遗漏关键需求章节；\
         大纲未展开的章节正文不作逐句要求，也不要声称已核对全文。\n\n",
        bytes = doc.trimmed.len(),
    );
    s.push_str(&render_requirement_outline(
        &doc.raw,
        &format!("- …（大纲条目已达上限 {MAX_REQUIREMENT_OUTLINE_ENTRIES}，其余章节未列出）\n"),
    ));
    Some(s)
}

/// 全文注入段（两版 ≤ 上限共用，格式单一真相源）。
fn requirement_fulltext_section(trimmed: &str) -> String {
    format!("\n## 原始需求文档（docs/requirement.md）\n\n{trimmed}\n")
}

/// 结构化方案起草产物（供 `docs/plan.md` 渲染、确认卡 payload 投影及
/// 批 3 出包节点提取打包脚本共用）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct DraftPlanDoc {
    /// 一段话核心摘要（确认卡顶栏直览）。
    #[serde(default)]
    pub summary: String,
    /// 核心目标列表。
    #[serde(default)]
    pub goals: Vec<String>,
    /// 技术架构与模块边界说明。
    #[serde(default)]
    pub architecture: String,
    /// 顶层模块/子任务规划概览（两级树约束，不嵌套）。
    #[serde(default)]
    pub modules: Vec<String>,
    /// 拟冻结的项目级验收标准列表（人工可在工作台编辑后冻结）。
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    /// 可选项目级出包/构建脚本（阶段 6 打包节点优先自动执行）。
    #[serde(default)]
    pub package_script: Option<String>,
    /// 风险、前置假设与边界约束。
    #[serde(default)]
    pub risks: Vec<String>,
    /// 渲染后的完整 Markdown（落盘 `docs/plan.md`）。
    #[serde(default)]
    pub raw_markdown: String,
}

/// 方案确认卡 payload 结构（写入 `touchpoint.payload` JSON，前端
/// `PlanConfirmWorkbench.vue` 与回流处理共用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PlanConfirmPayload {
    pub project_id: i64,
    pub project_name: String,
    pub round: usize,
    /// 本承载单累计被人工驳回次数（人工打回不限次，仅展示用）。
    pub reject_count: usize,
    pub parse_fallback: bool,
    pub plan_doc_path: String,
    pub summary: String,
    pub goals: Vec<String>,
    pub architecture: String,
    pub modules: Vec<String>,
    pub acceptance_criteria: Vec<String>,
    pub package_script: Option<String>,
    pub risks: Vec<String>,
    pub plan_markdown: String,
    pub draft_issue_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reject_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// 机器初评结论注记（requirement-dev 初评臂；None = 初评未执行——
    /// 评审故障诚实降级，不造「初评通过」假象）。人工确认卡展示为注记
    /// 块，人工确认仍是最终裁决。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preliminary_review: Option<String>,
}

/// 解析起草单的交付文本 → [`DraftPlanDoc`]。
///
/// 两级解析：
/// 1. 优先提取 JSON 对象（支持 ```` ```json ... ``` ```` 代码块或正文内顶层
///    `{ ... }`），要求 `summary` 非空且（`acceptance_criteria` 非空或
///    `architecture` 非空）；规范化渲染 `raw_markdown`。
/// 2. 次选结构化 Markdown 章节提取（至少包含 `## 验收标准` 列表项与一段
///    实质架构/摘要正文），容忍 worker 直接产出高质量 Markdown 方案。
/// 3. 两者均不满足 → 返回明确错误，驱动调用方回灌重试或兜底。
pub(crate) fn parse_draft_plan_doc(raw: &str) -> Result<DraftPlanDoc, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("方案起草交付正文为空".to_string());
    }

    if let Some(json_str) = extract_json_object(trimmed)
        && let Ok(mut doc) = serde_json::from_str::<DraftPlanDoc>(json_str)
    {
        normalize_draft_doc(&mut doc);
        let has_substance = !doc.summary.is_empty()
            && (!doc.acceptance_criteria.is_empty() || !doc.architecture.is_empty());
        if has_substance {
            if doc.raw_markdown.is_empty() {
                doc.raw_markdown = render_plan_markdown(&doc);
            }
            return Ok(doc);
        }
    }

    if let Some(doc) = parse_structured_markdown(trimmed) {
        return Ok(doc);
    }

    Err(
        "方案起草输出未包含合法 JSON 或结构化 Markdown（至少需要方案摘要/架构设计与验收标准列表）"
            .to_string(),
    )
}

fn normalize_draft_doc(doc: &mut DraftPlanDoc) {
    doc.summary = doc.summary.trim().to_string();
    doc.architecture = doc.architecture.trim().to_string();
    doc.goals = clean_lines(&doc.goals);
    doc.modules = clean_lines(&doc.modules);
    doc.acceptance_criteria = clean_lines(&doc.acceptance_criteria);
    doc.risks = clean_lines(&doc.risks);
    doc.package_script = doc
        .package_script
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    doc.raw_markdown = doc.raw_markdown.trim().to_string();
}

fn clean_lines(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|s| s.trim().trim_start_matches(['-', '*', '•']).trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// 将 [`DraftPlanDoc`] 渲染为规范 `docs/plan.md` 正文。
pub(crate) fn render_plan_markdown(doc: &DraftPlanDoc) -> String {
    // BUG-20261230-025：列表项来自起草交付的 JSON 字符串（可含换行），
    // 记录行只折行——换行会把一个 bullet 拆成多条伪造记录。
    let line = |s: &str| nemesis_utils::sanitize::md_single_line(s);
    let mut out = String::new();
    out.push_str("# 技术方案设计\n\n");

    if !doc.summary.is_empty() {
        out.push_str("## 方案摘要\n\n");
        out.push_str(doc.summary.trim());
        out.push_str("\n\n");
    }

    if !doc.goals.is_empty() {
        out.push_str("## 核心目标\n\n");
        for g in &doc.goals {
            out.push_str(&format!("- {}\n", line(g)));
        }
        out.push('\n');
    }

    if !doc.architecture.is_empty() {
        out.push_str("## 架构设计\n\n");
        out.push_str(doc.architecture.trim());
        out.push_str("\n\n");
    }

    if !doc.modules.is_empty() {
        out.push_str("## 模块与子任务规划\n\n");
        for (i, m) in doc.modules.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", i + 1, line(m)));
        }
        out.push('\n');
    }

    out.push_str("## 验收标准\n\n");
    if doc.acceptance_criteria.is_empty() {
        out.push_str("- （待补充验收标准）\n\n");
    } else {
        for ac in &doc.acceptance_criteria {
            out.push_str(&format!("- {}\n", line(ac)));
        }
        out.push('\n');
    }

    if let Some(script) = doc
        .package_script
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        out.push_str("## 打包脚本\n\n```sh\n");
        out.push_str(script.trim());
        out.push_str("\n```\n\n");
    }

    if !doc.risks.is_empty() {
        out.push_str("## 风险与约束\n\n");
        for r in &doc.risks {
            out.push_str(&format!("- {}\n", line(r)));
        }
        out.push('\n');
    }

    out.trim_end().to_string() + "\n"
}

/// 从确认版 `docs/plan.md` 的 `## 打包脚本`（兼容 `出包脚本`/`构建脚本`）
/// 章节中提取首个非空 fenced code block，供批 3 阶段 6 打包节点消费。
pub(crate) fn extract_package_script_from_plan_md(plan_md: &str) -> Option<String> {
    let mut in_section = false;
    let mut in_fence = false;
    let mut buf = Vec::new();

    for line in plan_md.lines() {
        let trimmed = line.trim();
        if !in_fence && trimmed.starts_with('#') {
            let heading = trimmed.trim_start_matches('#').trim();
            if in_section {
                break;
            }
            if heading.contains("打包脚本")
                || heading.contains("出包脚本")
                || heading.contains("构建脚本")
                || heading.eq_ignore_ascii_case("package script")
                || heading.eq_ignore_ascii_case("build script")
            {
                in_section = true;
                continue;
            }
        }
        if !in_section {
            continue;
        }
        if trimmed.starts_with("```") {
            if in_fence {
                break;
            }
            in_fence = true;
            continue;
        }
        if in_fence {
            buf.push(line);
        }
    }

    let script = buf.join("\n").trim().to_string();
    let has_exec_line = script
        .lines()
        .map(str::trim)
        .any(|l| !l.is_empty() && !l.starts_with('#'));
    if has_exec_line { Some(script) } else { None }
}

fn extract_json_object(raw: &str) -> Option<&str> {
    // 先找 ```json ... ``` 或 ``` ... ``` 代码块。
    let mut rest = raw;
    while let Some(start_fence) = rest.find("```") {
        let after_fence = &rest[start_fence + 3..];
        let Some(nl) = after_fence.find('\n') else {
            break;
        };
        let lang = after_fence[..nl].trim();
        let body = &after_fence[nl + 1..];
        let Some(end_fence) = body.find("```") else {
            break;
        };
        let block = body[..end_fence].trim();
        if (lang.is_empty() || lang.eq_ignore_ascii_case("json"))
            && block.starts_with('{')
            && block.ends_with('}')
        {
            return Some(block);
        }
        rest = &body[end_fence + 3..];
    }

    // 回退：整段内首个 '{' 到最后一个 '}'。
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end > start {
        Some(&raw[start..=end])
    } else {
        None
    }
}

fn parse_structured_markdown(raw: &str) -> Option<DraftPlanDoc> {
    let mut section = String::new();
    let mut summary_lines = Vec::new();
    let mut goal_lines = Vec::new();
    let mut arch_lines = Vec::new();
    let mut module_lines = Vec::new();
    let mut ac_lines = Vec::new();
    let mut risk_lines = Vec::new();
    let mut in_fence = false;

    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_fence = !in_fence;
            if section == "arch" {
                arch_lines.push(line.to_string());
            }
            continue;
        }
        if !in_fence && t.starts_with("##") {
            let h = t.trim_start_matches('#').trim();
            section = if h.contains("摘要") || h.contains("概述") || h.contains("背景") {
                "summary".to_string()
            } else if h.contains("目标") {
                "goals".to_string()
            } else if h.contains("架构") || h.contains("设计") || h.contains("方案") {
                "arch".to_string()
            } else if h.contains("模块") || h.contains("子任务") || h.contains("拆分") {
                "modules".to_string()
            } else if h.contains("验收") || h.contains("标准") {
                "ac".to_string()
            } else if h.contains("风险") || h.contains("约束") {
                "risks".to_string()
            } else {
                "other".to_string()
            };
            continue;
        }
        match section.as_str() {
            "summary" => summary_lines.push(line.to_string()),
            "goals" => goal_lines.push(line.to_string()),
            "arch" => arch_lines.push(line.to_string()),
            "modules" => module_lines.push(line.to_string()),
            "ac" => ac_lines.push(line.to_string()),
            "risks" => risk_lines.push(line.to_string()),
            _ => {}
        }
    }

    let extract_bullets = |lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .filter_map(|l| {
                let s = l.trim();
                if s.is_empty() {
                    return None;
                }
                let stripped = s
                    .strip_prefix("- ")
                    .or_else(|| s.strip_prefix("* "))
                    .or_else(|| s.strip_prefix("• "))
                    .or_else(|| {
                        let idx = s.find(". ")?;
                        if idx > 0 && s[..idx].chars().all(|c| c.is_ascii_digit()) {
                            Some(&s[idx + 2..])
                        } else {
                            None
                        }
                    })
                    .unwrap_or(s);
                let trimmed = stripped.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            })
            .collect()
    };

    let ac = extract_bullets(&ac_lines);
    let summary = summary_lines.join("\n").trim().to_string();
    let arch = arch_lines.join("\n").trim().to_string();
    if ac.is_empty() || (summary.is_empty() && arch.is_empty()) {
        return None;
    }

    let final_summary = if summary.is_empty() {
        truncate_utf8(&arch, 180)
    } else {
        summary
    };
    let doc = DraftPlanDoc {
        summary: final_summary,
        goals: extract_bullets(&goal_lines),
        architecture: arch,
        modules: extract_bullets(&module_lines),
        acceptance_criteria: ac,
        package_script: extract_package_script_from_plan_md(raw),
        risks: extract_bullets(&risk_lines),
        raw_markdown: raw.trim().to_string() + "\n",
    };
    Some(doc)
}

pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", s[..end].trim_end())
}

/// 保障项目顶层伞单（`parent_issue_id.is_none() && origin_type == "project"`）
/// 存在；若已有则直接返回（幂等，与 `board/plan.rs` 同口径）。
pub(crate) fn ensure_umbrella_issue(
    store: &BoardStore,
    project: &Project,
    actor: &Actor,
) -> Result<Issue, String> {
    let existing = store.list_issues(&IssueFilter {
        project_id: Some(project.id),
        ..Default::default()
    })?;
    if let Some(umbrella) = existing.into_iter().find(|i| {
        i.parent_issue_id.is_none()
            && i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == "project")
    }) {
        return Ok(umbrella);
    }

    store.create_issue(NewIssue {
        title: project.name.clone(),
        description: project.description.clone(),
        priority: nemesis_board::models::priority::HIGH,
        creator: actor.clone(),
        project_id: Some(project.id),
        acceptance_criteria: (!project.acceptance_criteria.trim().is_empty())
            .then(|| project.acceptance_criteria.clone()),
        origin: Some(TaskOrigin {
            origin_type: "project".to_string(),
            origin_id: project.id.to_string(),
            origin_meta: std::collections::BTreeMap::new(),
        }),
        ..Default::default()
    })
}

/// 组装方案起草单描述（发往架构师/规划专家的确定性任务书）。
fn build_draft_issue_description(
    project: &Project,
    round: usize,
    feedback: Option<&str>,
    requirement_section: Option<&str>,
) -> String {
    let mut s = format!(
        "# 需求开发 · 方案设计起草（第 {round} 轮）\n\n\
         项目名称：{}\n\
         项目描述：{}\n",
        project.name,
        if project.description.trim().is_empty() {
            "（未填写）"
        } else {
            project.description.trim()
        }
    );

    if !project.acceptance_criteria.trim().is_empty() {
        s.push_str("\n## 项目初始验收期望\n\n");
        s.push_str(project.acceptance_criteria.trim());
        s.push('\n');
    }

    if let Some(section) = requirement_section {
        s.push_str(section);
    }

    if let Some(fb) = feedback.map(str::trim).filter(|v| !v.is_empty()) {
        s.push_str(&format!("\n## 上轮人工驳回意见\n\n{fb}\n"));
    }

    s.push_str(
        "\n## 交付要求（严格遵守）\n\n\
         1. 本单是**方案设计起草单**，只产出完整技术方案，**不要修改业务源码**。\n\
         2. 需求开发流程采用**两级任务树**（项目 → 执行子任务），`modules` 列表列出顶层执行模块即可，不嵌套子层级。\n\
         3. 如项目可编译/打包，请提供可直接在项目根目录执行的 `package_script`（可空）。\n\
         4. 请在最终交付回复中直接输出如下 JSON 代码块（所有字段使用中文）：\n\n\
         ```json\n\
         {\n\
           \"summary\": \"一句话概括技术方案核心思路\",\n\
           \"goals\": [\"核心目标1\", \"核心目标2\"],\n\
           \"architecture\": \"技术选型、目录/模块划分、关键数据流与接口边界\",\n\
           \"modules\": [\"模块1：职责与交付物\", \"模块2：职责与交付物\"],\n\
           \"acceptance_criteria\": [\"可机检/可核验的验收标准1\", \"验收标准2\"],\n\
           \"package_script\": \"可选构建/打包命令（如 cargo build --release 或 npm run build），无则 null\",\n\
           \"risks\": [\"主要风险与规避措施\"]\n\
         }\n\
         ```\n",
    );
    s
}

/// 发起一轮方案起草（`on_created`、`reject` 回调与 `recover` 共用）。
///
/// 幂等：项目不在 `pending_confirm` 时返回 `Ok(None)`；已有活跃起草单时直接
/// 返回该单不重复建单。
pub(crate) fn start_draft_round(
    deps: &BoardReviewDeps,
    project_id: i64,
    round: usize,
    feedback: Option<&str>,
) -> Result<Option<Issue>, String> {
    let store = &deps.store;
    let project = store.get_project(project_id)?;
    if project.status != ProjectStatus::PendingConfirm.as_str() {
        return Ok(None);
    }

    // 幂等检查：是否已有活跃的隐藏起草单。
    let all_issues = store.list_issues(&IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    if let Some(active_draft) = all_issues.iter().find(|i| {
        i.origin
            .as_ref()
            .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
            && !matches!(i.status, IssueStatus::Done | IssueStatus::Cancelled)
    }) {
        info!(
            "[ReqDev] 项目 {project_id} 已有活跃方案起草单 {}（{}），跳过重复建单",
            active_draft.number, active_draft.status
        );
        return Ok(Some(active_draft.clone()));
    }

    let system = Actor::system("board");
    let umbrella = ensure_umbrella_issue(store, &project, &system)?;
    // 步骤 2 固定步骤单（拍板：步骤单不干活、创建子单干活）——起草子单
    // parent 挂它；缺席（老项目/建单时序缺口）自愈补建后仍缺则回落伞单。
    super::step_issues::ensure_step_issues(store, project.id);
    let draft_parent = super::step_issues::find_step_issue(store, project.id, 2)
        .ok()
        .flatten()
        .map(|s2| s2.id)
        .unwrap_or(umbrella.id);
    let req_section = read_requirement_section(&project);
    let description =
        build_draft_issue_description(&project, round, feedback, req_section.as_deref());

    let draft_issue = store.create_issue(NewIssue {
        title: format!("方案起草（第 {round} 轮）：{}", project.name),
        description,
        priority: nemesis_board::models::priority::HIGH,
        creator: system.clone(),
        parent_issue_id: Some(draft_parent),
        project_id: Some(project.id),
        acceptance_criteria: Some(
            "输出合法 JSON 技术方案（含 summary / architecture / modules / acceptance_criteria）"
                .to_string(),
        ),
        origin: Some(TaskOrigin {
            origin_type: REQ_DRAFT_ORIGIN_TYPE.to_string(),
            origin_id: format!("project:{}:round:{}", project.id, round),
            origin_meta: feedback
                .map(|f| {
                    let mut m = std::collections::BTreeMap::new();
                    m.insert("feedback".to_string(), f.to_string());
                    m
                })
                .unwrap_or_default(),
        }),
        required_profession: Some("architecture".to_string()),
        ..Default::default()
    })?;

    // 步骤 1（需求识别，瞬时）完成留痕 + 进入步骤 2（起草中）。驳回重起草
    // （pending_confirm）时仍在步骤 2，只置回 drafting 并记重起草事件。
    super::steps::complete_step1_and_enter_step2(
        store,
        project.id,
        &format!("专家起草技术方案（第 {round} 轮）"),
    );

    dispatch_draft_issue(deps, draft_issue.id, &system);
    info!(
        "[ReqDev] 项目 {}「{}」已发起第 {round} 轮方案起草单 {}",
        project.id, project.name, draft_issue.number
    );
    Ok(Some(draft_issue))
}

fn dispatch_draft_issue(deps: &BoardReviewDeps, draft_issue_id: i64, actor: &Actor) {
    let candidates = nemesis_web::handlers::board::matcher_candidates(&deps.store, &deps.cluster);
    let backend_of = |t: &str| {
        nemesis_web::handlers::board::resolve_remote_backend(t, Some(&deps.cluster), &deps.store)
    };
    match nemesis_workflow_core::dispatch::dispatch_subissue_auto_core(
        nemesis_web::handlers::board::live_board_config().as_ref(),
        &deps.store,
        &candidates,
        &backend_of,
        &nemesis_web::handlers::experts::live_experts_roster(),
        draft_issue_id,
        actor,
        true,
    ) {
        Ok(Some(_)) => {}
        Ok(None) => {
            let _ = deps.store.add_comment(NewComment {
                issue_id: draft_issue_id,
                author: actor.clone(),
                content:
                    "⏸ 方案起草单暂缓派发：当前无可用执行节点，将在节点上线后由 sweep 自动派发"
                        .to_string(),
                parent_id: None,
                ctype: CommentType::System,
            });
        }
        Err(e) => {
            warn!("[ReqDev] 方案起草单 {draft_issue_id} 自动派发失败：{e}");
            let _ = deps.store.add_comment(NewComment {
                issue_id: draft_issue_id,
                author: actor.clone(),
                content: format!("⏸ 方案起草单自动派发暂失败：{e}（将在 sweep 或重启恢复时重试）"),
                parent_id: None,
                ctype: CommentType::System,
            });
        }
    }
}

/// 原单直派（in_progress/in_review 状态闸）：[`dispatch_draft_issue`] 走
/// `dispatch_subissue_auto_core`，其状态闸只放行 backlog/todo——重派时
/// 起草单刚转回 in_progress（或停在 in_review 承载确认卡），恒停车。
/// 本函数改为显式目标直派 `dispatch_issue_core`（状态闸放行
/// in_progress/in_review），目标选取复用送达失败 sweep 同款
/// [`pick_send_failure_redispatch_target`]：本地档延续本地接收者词
/// （self/专家），集群档末次 worker 在线优先、否则匹配榜首；无可用目标 =
/// 诚实停车评论（重启恢复臂会补重派）。
///
/// `feedback` 随任务书下发（解析失败重跑说明 / 重启恢复补派均走此通道）。
/// 边界：**仅用于解析失败的原单机器级重跑与重启恢复在途补派**——人工
/// 驳回返工不走这里（拍板：返工 = 关旧子单 + `start_draft_round` 建新子单，
/// 不是原单重派）。
fn dispatch_draft_retry(
    deps: &BoardReviewDeps,
    draft_issue_id: i64,
    actor: &Actor,
    feedback: Option<&str>,
) {
    let candidates = nemesis_web::handlers::board::matcher_candidates(&deps.store, &deps.cluster);
    let backend_of = |t: &str| {
        nemesis_web::handlers::board::resolve_remote_backend(t, Some(&deps.cluster), &deps.store)
    };
    let Some(target) = nemesis_workflow_core::dispatch::pick_send_failure_redispatch_target(
        &deps.store,
        &candidates,
        draft_issue_id,
    ) else {
        let _ = deps.store.add_comment(NewComment {
            issue_id: draft_issue_id,
            author: actor.clone(),
            content: "⏸ 方案重派暂无可用执行节点：重启恢复或节点上线后重派".to_string(),
            parent_id: None,
            ctype: CommentType::System,
        });
        return;
    };
    match nemesis_workflow_core::dispatch::dispatch_issue_core(
        &deps.store,
        backend_of(&target),
        draft_issue_id,
        &target,
        actor,
        feedback,
    ) {
        Ok(_) => {}
        Err(e) => {
            warn!("[ReqDev] 方案起草单 {draft_issue_id} 重派失败：{e}");
            let _ = deps.store.add_comment(NewComment {
                issue_id: draft_issue_id,
                author: actor.clone(),
                content: format!("⏸ 方案重派暂失败：{e}（将在 sweep 或重启恢复时重试）"),
                parent_id: None,
                ctype: CommentType::System,
            });
        }
    }
}

/// 初评重做预算计数（初评臂）：步骤 2 单评论流中「最新人工驳回评论之后」
/// 的 [`DRAFT_REVIEW_REDO_MARKER`] 数。人工打回（reject / reject_scratch
/// 系统评论）即开启新一轮预算——人工意志优先于机器预算，打回后自动重做
/// 配额重新计满。无驳回评论史（首轮）= 全量累计。
fn count_draft_review_redos(store: &BoardStore, card_host: i64) -> usize {
    let Ok(comments) = store.list_comments(card_host) else {
        return 0;
    };
    let last_reject_idx = comments.iter().rposition(|c| {
        c.ctype == CommentType::System
            && (c.content.starts_with(HUMAN_REJECT_COMMENT_PREFIX)
                || c.content.starts_with(HUMAN_REJECT_SCRATCH_PREFIX))
    });
    let scope = match last_reject_idx {
        Some(i) => &comments[i + 1..],
        None => &comments[..],
    };
    scope
        .iter()
        .filter(|c| c.content.contains(DRAFT_REVIEW_REDO_MARKER))
        .count()
}

/// 初评 reasons 渲染（列表行）；空列表给诚实注记。
fn render_reason_lines(reasons: &[String]) -> String {
    if reasons.is_empty() {
        return "- （初评员未给出理由）".to_string();
    }
    reasons
        .iter()
        .map(|r| format!("- {}", r.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 初评 FAIL 的差距文本（退回重做的整改指令；parse_review 保证 FAIL
/// 必有非空 gap，空 gap 兜底回落 reasons——防御臂数据兜底，不空转）。
fn draft_review_gap_text(out: &nemesis_board::ReviewOutput) -> String {
    let gap = out.gap.trim();
    if gap.is_empty() {
        render_reason_lines(&out.reasons)
    } else {
        gap.to_string()
    }
}

/// 前轮初评 FAIL 差距历史（BUG-D 重做轮带轮 + 转人工聚合的历史来源）：
/// 扫描步骤 2 单评论流中全部初评系统评论（[`DRAFT_REVIEW_REDO_MARKER`]），
/// 按时间序提取每条评论的 gap 正文。两种机器形态同收——重做评论（
/// `：\n> ` 引用形态）与预算耗尽转人工评论（「初评差距历史」聚合块形态，
/// 多轮合一条）。持久来源（评论流），重启/多轮起草重入都不丢；本轮自己
/// 的 FAIL 还没落评论，天然只含前轮。
fn collect_draft_review_gap_history(store: &BoardStore, card_host: i64) -> Vec<String> {
    let Ok(comments) = store.list_comments(card_host) else {
        return Vec::new();
    };
    comments
        .iter()
        .filter(|c| c.ctype == CommentType::System && c.content.contains(DRAFT_REVIEW_REDO_MARKER))
        .filter_map(|c| {
            let body = c
                .content
                .split_once("：\n> ")
                .map(|(_, r)| r.trim().to_string())
                .or_else(|| {
                    c.content
                        .split_once("供人工对照）：")
                        .map(|(_, r)| r.trim().to_string())
                })?;
            (!body.is_empty()).then_some(body)
        })
        .collect()
}

/// 初评结论注记（确认卡 `preliminary_review` 块 + 系统评论共用渲染）。
/// 三态同形：结论头 + 差距（FAIL）+ 逐条意见。
fn render_draft_review_note(out: &nemesis_board::ReviewOutput) -> String {
    let head = match out.verdict {
        nemesis_board::ReviewVerdict::Pass => "✅ 机器初评通过（仅预筛，人工确认仍是最终裁决）",
        nemesis_board::ReviewVerdict::Unsure => "⚠️ 机器初评无法客观判定（UNSURE），请人工重点核对",
        nemesis_board::ReviewVerdict::Fail => "❌ 机器初评未通过（自动重做预算已用尽，转人工裁决）",
    };
    let mut s = String::from(head);
    let gap = out.gap.trim();
    if !gap.is_empty() {
        s.push_str(&format!("\n\n差距：{gap}"));
    }
    s.push_str("\n\n初评意见：\n");
    s.push_str(&render_reason_lines(&out.reasons));
    s
}

/// 初评 prompt 构造（用户消息）：项目名/描述 + 可选需求文档 + 方案全文 +
/// 前轮 FAIL 差距历史（BUG-D 尺度漂移根修之一：初评无状态是尺度只升不降
/// 的根因——重做轮带历史 + 「已修复不得重提 / 新增仅限白名单」指令锚住
/// 粒度）。系统提示词（初评纪律与输出契约）在
/// [`crate::board::review::run_draft_preliminary_review`] 内注入，本函数只
/// 带数据。
fn build_draft_review_prompt(
    project: &Project,
    doc: &DraftPlanDoc,
    round: usize,
    past_gaps: &[String],
) -> String {
    let mut p = format!(
        "# 待初评方案（第 {round} 轮）\n\n## 项目名称\n{}\n\n## 项目描述\n{}\n",
        project.name,
        project.description.trim()
    );
    // 需求文档注入段自带头部（≤16KB 全文 / 超限结构段——初评员 NoTools，
    // 超限时只给规模 + 大纲，不给工具指令），直接整段拼入。
    if let Some(req) = read_requirement_review_section(project).filter(|s| !s.trim().is_empty()) {
        p.push_str(&req);
    }
    p.push_str("\n## 方案文档（docs/plan.md 全文）\n");
    p.push_str(doc.raw_markdown.trim());
    p.push('\n');
    if !past_gaps.is_empty() {
        p.push_str("\n## 前轮初评差距历史（逐轮核对）\n\n");
        for (i, gap) in past_gaps.iter().enumerate() {
            p.push_str(&format!("- 第 {} 轮机器初评 FAIL：{}\n", i + 1, gap));
        }
        p.push_str(
            "\n历史核对指令：\n\
             1. 先逐条核对以上历史差距在本方案中是否已修复——已修复的历史差距不得再次提出，未修复的才可重提。\n\
             2. 新增意见仅限重大缺陷（系统提示词的 FAIL 白名单四形态）；不得引入与前轮粒度不一致的更高标准\
             （逐条映射、穷举测试向量等是验收设计环节职责，不是初评要求）。\n",
        );
    }
    p
}

/// 隐藏起草单交付后的处理器（从 `review_issue` 顶部前置分流进入）。
pub(crate) async fn on_draft_delivered(
    deps: &BoardReviewDeps,
    draft_issue: &Issue,
) -> Result<bool, String> {
    let store = &deps.store;
    let system = Actor::system("board");
    let Some(project_id) = draft_issue.project_id else {
        let _ = store.transition_issue(draft_issue.id, IssueStatus::Cancelled, &system);
        return Ok(false);
    };

    let project = store.get_project(project_id)?;
    if project.status != ProjectStatus::PendingConfirm.as_str() {
        let _ = store.add_comment(NewComment {
            issue_id: draft_issue.id,
            author: system.clone(),
            content: format!(
                "ℹ 项目状态已变为 `{}`（不再处于 pending_confirm），隐藏起草单自动关闭",
                project.status
            ),
            parent_id: None,
            ctype: CommentType::System,
        });
        let _ = store.transition_issue(draft_issue.id, IssueStatus::Cancelled, &system);
        return Ok(false);
    }

    let comments = store.list_comments(draft_issue.id)?;
    // 兜底臂必须同时排除 System 与 StatusChange：writeback 把未匹配结构化
    // 汇报的回复降级为普通评论（ctype=comment），其后紧跟 in_review 状态行
    // （ctype=status_change）——若状态行参与兜底，最新一条永远是状态行而非
    // worker 交付正文，解析必败（真机实证：live E2E 起草单第一轮即败）。
    let delivery_text = comments
        .iter()
        .rev()
        .find(|c| c.ctype == CommentType::Delivery)
        .or_else(|| {
            comments
                .iter()
                .rev()
                .find(|c| !matches!(c.ctype, CommentType::System | CommentType::StatusChange))
        })
        .map(|c| c.content.as_str())
        .unwrap_or("");

    let retry_count = comments
        .iter()
        .filter(|c| c.content.contains(DRAFT_PARSE_RETRY_MARKER))
        .count();

    let (doc, parse_fallback, fallback_warning) = match parse_draft_plan_doc(delivery_text) {
        Ok(d) => (d, false, None),
        Err(parse_err) if retry_count < MAX_DRAFT_PARSE_RETRIES => {
            let next_attempt = retry_count + 1;
            store.add_comment(NewComment {
                issue_id: draft_issue.id,
                author: system.clone(),
                content: format!(
                    "{DRAFT_PARSE_RETRY_MARKER} 方案解析失败（第 {next_attempt}/{MAX_DRAFT_PARSE_RETRIES} 次重试）：\
                     {parse_err}。\n请按要求输出合法 JSON 代码块（含 summary / architecture / modules / acceptance_criteria）。"
                ),
                parent_id: None,
                ctype: CommentType::System,
            })?;
            // 状态机合法路径：in_review → in_progress（起草继续，等待重派）——
            // 回退 todo 不是合法转移（in_progress/in_review 均不可回 todo）。
            store.transition_issue(draft_issue.id, IssueStatus::InProgress, &system)?;
            // 原单重派必须走显式目标直派（dispatch_issue_core）：上面的
            // dispatch_subissue_auto_core 状态闸只放行 backlog/todo，对刚转回
            // in_progress 的起草单恒 Ok(None) 停车（真机 live E2E 实证：重派
            // 评论「无可用执行节点」但节点实际在线——是状态闸挡的，不是没人）。
            // 目标选取复用送达失败 sweep 同款解析（本地档延续 self/专家词，
            // 集群档末次 worker 在线优先，否则匹配榜首）。
            dispatch_draft_retry(
                deps,
                draft_issue.id,
                &system,
                Some(
                    "上一轮交付未解析出合法 JSON 技术方案，原单重跑：\
                     请在最终回复直接输出 ```json 代码块（含 summary / architecture / modules / acceptance_criteria）。",
                ),
            );
            info!(
                "[ReqDev] 起草单 {} 解析失败（{next_attempt}/{MAX_DRAFT_PARSE_RETRIES}），已原单重派",
                draft_issue.number
            );
            return Ok(true);
        }
        Err(parse_err) => {
            let ac_fallback: Vec<String> = {
                let items: Vec<String> = project
                    .acceptance_criteria
                    .lines()
                    .map(|l| l.trim().trim_start_matches(['-', '*', '•']).trim())
                    .filter(|l| !l.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if items.is_empty() {
                    vec!["（自动提取失败，请在确认卡内手动补充验收标准）".to_string()]
                } else {
                    items
                }
            };
            let raw_md = if delivery_text.trim().is_empty() {
                // BUG-20261230-025：项目名用户可控（无字符集校验），记录行折行。
                format!(
                    "# 技术方案设计（兜底）\n\n项目：{}\n\n（起草单未产出正文，请在工作台编辑或驳回重做）\n",
                    nemesis_utils::sanitize::md_single_line(&project.name)
                )
            } else {
                format!("{}\n", delivery_text.trim())
            };
            let d = DraftPlanDoc {
                summary: truncate_utf8(
                    if delivery_text.trim().is_empty() {
                        "方案解析兜底：请人工审阅并补充验收标准"
                    } else {
                        delivery_text.trim()
                    },
                    180,
                ),
                goals: Vec::new(),
                architecture: String::new(),
                modules: Vec::new(),
                acceptance_criteria: ac_fallback,
                package_script: extract_package_script_from_plan_md(&raw_md),
                risks: Vec::new(),
                raw_markdown: raw_md,
            };
            (
                d,
                true,
                Some(format!(
                    "起草输出连续 {MAX_DRAFT_PARSE_RETRIES} 次未命中结构化格式（{parse_err}），已按原文兜底挂卡，请在确认前核对/编辑方案与验收标准。"
                )),
            )
        }
    };

    // 落盘 docs/plan.md（项目目录配置存在时）。
    let mut disk_warning = fallback_warning;
    if let Some(dir) = project
        .directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let plan_path = Path::new(dir).join(PLAN_DOC_REL_PATH);
        if let Some(parent) = plan_path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            warn!("[ReqDev] 创建方案目录 {} 失败：{e}", parent.display());
        }
        if let Err(e) = std::fs::write(&plan_path, &doc.raw_markdown) {
            warn!("[ReqDev] 写入 {} 失败：{e}", plan_path.display());
            let w =
                format!("方案文件 `{PLAN_DOC_REL_PATH}` 落盘失败（{e}），确认卡正文已保留完整方案");
            disk_warning = Some(match disk_warning {
                Some(prev) => format!("{prev}\n{w}"),
                None => w,
            });
        }
    }

    // 起草子单语义（拍板 2026-12-15「子 agent 交付即完成」）：子单交付后
    // 立即收口 `done`——子 agent 的工单画上句号，后续检查/评审语义由委托方
    // 步骤 2 单承载（`in_review` = 评审中：机器初评进行中，通过后 = 待人工
    // 裁决）。交付回调到达时通常已是 in_review（worker 完成链转移）→ done
    // 合法转移；旧形态 done 残留幂等跳过。解析失败重试路径不走此处
    // （上方 retry 臂保持 in_review ↔ in_progress 循环，原单重派语义不变）。
    if draft_issue.status != IssueStatus::Done
        && let Err(e) = store.transition_issue(draft_issue.id, IssueStatus::Done, &system)
    {
        warn!(
            "[ReqDev] 起草单 {} 转 done 失败（{e}），确认卡照常挂载",
            draft_issue.number
        );
    }
    // 委托方步骤 2 单 → 评审中（初评开始前即呈现，列表页可感知「NB-23 评
    // 审中」）。幂等；挂卡时 mark_step2_pending_confirm 内再收敛兜底。
    super::steps::mark_step2_reviewing(store, project.id);

    // 确认卡与结果落点 = 步骤 2 固定步骤单（拍板：子单结果返回步骤单，
    // 由步骤单呈现给用户；确认卡挂步骤单而非子单）。步骤单缺席（时序
    // 缺口，start_draft_round 已自愈补建）回落子单自身。
    let card_host = super::step_issues::find_step_issue(store, project.id, 2)
        .ok()
        .flatten()
        .map(|s2| s2.id)
        .unwrap_or(draft_issue.id);
    // 幂等：挂载单已有 Pending PlanConfirm 不重挂；驳回再交付时旧卡已
    // VetoedLocal，会重挂新卡并累计 reject_count（卡挂步骤单，跨轮累计
    // = 项目累计驳回数）。
    let existing_tps = store.list_touchpoints_by_issue(card_host)?;
    let has_pending = existing_tps
        .iter()
        .any(|tp| tp.kind == TouchpointKind::PlanConfirm && tp.status == TouchpointStatus::Pending);
    if !has_pending {
        let round = parse_round_from_origin(draft_issue.origin.as_ref()).unwrap_or(1);
        let reject_count = existing_tps
            .iter()
            .filter(|tp| {
                tp.kind == TouchpointKind::PlanConfirm && tp.status == TouchpointStatus::VetoedLocal
            })
            .count();

        // —— 初评臂（requirement-dev，拍板：子单交付后先由机器初评把质量
        // 关，PASS 才挂人工确认卡）：三态处置 + estop 停车 + 评审故障诚实
        // 降级（不造卡假象）+ FAIL 预算内自动重做（复用人工驳回同款路径：
        // 关活跃起草单 → start_draft_round 新轮，反馈=初评意见）。
        // 预算 = config.board.review.draft_auto_redraft_max（缺省 3，
        // 0 = 关初评重做），计数锚 = 步骤 2 单评论流最新人工驳回之后的
        // DRAFT_REVIEW_REDO_MARKER 数（人工打回即新一轮预算）。
        let redo_budget = crate::board::review::load_board_flags(&deps.home)
            .map(|cfg| cfg.review.draft_auto_redraft_max)
            .unwrap_or_else(|e| {
                warn!(
                    "[ReqDev] 读取 board.review 配置失败（{e}），初评重做预算用缺省 {DRAFT_REDO_BUDGET_FALLBACK}"
                );
                DRAFT_REDO_BUDGET_FALLBACK
            });
        // 前轮 FAIL 差距历史（BUG-D）：重做轮初评 prompt 带逐轮 gap +
        // 核对指令；转人工评论同源聚合（人工裁决有完整上下文）。
        let past_gaps = collect_draft_review_gap_history(store, card_host);
        let review_prompt = build_draft_review_prompt(&project, &doc, round, &past_gaps);
        let mut review_note: Option<String> = None;
        match crate::board::review::run_draft_preliminary_review(deps, draft_issue, &review_prompt)
            .await
        {
            crate::board::review::DraftReviewOutcome::EstopParked => {
                // 急停停车：不挂卡不重做（人工确认卡挂出违反冻结语义）；
                // release 后经 resume_issue_review 初评重入臂（BUG-20270101-021）
                // 重跑初评（解析/落盘/done 幂等）。
                info!(
                    "[ReqDev] 起草单 {} 初评被 estop 冻结，已停车（释放后自动恢复）",
                    draft_issue.number
                );
                return Ok(true);
            }
            crate::board::review::DraftReviewOutcome::Failed(err) => {
                // 评审故障不造卡假象：跳过初评照常挂卡 + 双留痕（评论 +
                // 卡 warning 注记），人工确认是唯一裁决。
                warn!(
                    "[ReqDev] 起草单 {} 初评未执行（{err}），诚实降级直接挂人工卡",
                    draft_issue.number
                );
                let _ = store.add_comment(NewComment {
                    issue_id: card_host,
                    author: system.clone(),
                    content: format!("ℹ️ 机器初评未执行（{err}），已跳过初评直接挂人工确认卡。"),
                    parent_id: None,
                    ctype: CommentType::System,
                });
                disk_warning = Some(match disk_warning.take() {
                    Some(prev) => format!("{prev}\n机器初评未执行：{err}"),
                    None => format!("机器初评未执行：{err}（评审故障不造卡假象，直接转人工）"),
                });
            }
            crate::board::review::DraftReviewOutcome::Verdict(out) => match out.verdict {
                nemesis_board::ReviewVerdict::Fail => {
                    let redos = count_draft_review_redos(store, card_host);
                    if redo_budget > 0 && (redos as u32) < redo_budget {
                        // 预算内自动重做：复用人工驳回同款序列（人工确认卡
                        // 暂不挂——重做交付后重新走本流程再评）。
                        let gap_text = draft_review_gap_text(&out);
                        store.add_comment(NewComment {
                            issue_id: card_host,
                            author: system.clone(),
                            content: format!(
                                "{DRAFT_REVIEW_REDO_MARKER} 机器初评未通过（自动重做第 {}/{redo_budget} 轮，\
                                 暂不挂人工卡）：\n> {}",
                                redos + 1,
                                gap_text
                            ),
                            parent_id: None,
                            ctype: CommentType::System,
                        })?;
                        let feedback =
                            format!("请逐条修正以下方案初评意见，重新交付完整方案：\n{gap_text}");
                        // 委托方步骤 2 单回炉（in_review → in_progress）：
                        // 初评打回 = 评审不通过，回到起草中重做。
                        super::steps::reopen_step2_to_drafting(store, project.id);
                        // 关闭全部活跃起草单（start_draft_round 幂等闸会命中
                        // 活跃单拒绝新建，必须先关再建；与人工 reject 臂同款）。
                        // 新形态下本轮起草单已交付即 done，此循环通常空转。
                        if let Ok(issues) = store.list_issues(&IssueFilter {
                            project_id: Some(project.id),
                            ..Default::default()
                        }) {
                            for i in issues.iter().filter(|i| {
                                i.origin
                                    .as_ref()
                                    .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
                                    && !matches!(
                                        i.status,
                                        IssueStatus::Done | IssueStatus::Cancelled
                                    )
                            }) {
                                let _ =
                                    store.transition_issue(i.id, IssueStatus::Cancelled, &system);
                            }
                        }
                        let rounds = count_draft_rounds(store, project.id);
                        if let Err(e) =
                            start_draft_round(deps, project.id, rounds + 1, Some(&feedback))
                        {
                            warn!(
                                "[ReqDev] 项目 {} 初评驳回后新建起草子单失败：{e}",
                                project.id
                            );
                        }
                        info!(
                            "[ReqDev] 起草单 {} 初评 FAIL（第 {}/{redo_budget} 次自动重做），已关旧建新",
                            draft_issue.number,
                            redos + 1
                        );
                        return Ok(true);
                    }
                    // 预算耗尽（或 0=关初评重做）：挂卡附初评意见转人工。
                    // 差距历史聚合（BUG-D）：转人工评论带全部轮次 gap（旧
                    // 形态只带最新一条，人工裁决缺上下文）。
                    warn!(
                        "[ReqDev] 起草单 {} 初评 FAIL 且自动重做预算不可用（已做 {redos}/预算 {redo_budget}），挂卡转人工",
                        draft_issue.number
                    );
                    let mut history_block = String::new();
                    let total_rounds = past_gaps.len() + 1;
                    for (i, gap) in past_gaps.iter().enumerate() {
                        history_block.push_str(&format!("\n- 第 {} 轮：{gap}", i + 1));
                    }
                    history_block.push_str(&format!(
                        "\n- 第 {total_rounds} 轮（本轮）：{}",
                        draft_review_gap_text(&out)
                    ));
                    let _ = store.add_comment(NewComment {
                        issue_id: card_host,
                        author: system.clone(),
                        content: format!(
                            "{DRAFT_REVIEW_REDO_MARKER} 机器初评未通过且自动重做预算不可用\
                             （已做 {redos}/预算 {redo_budget}），转人工裁决。\
                             初评差距历史（{total_rounds} 轮聚合，供人工对照）：{history_block}"
                        ),
                        parent_id: None,
                        ctype: CommentType::System,
                    });
                    review_note = Some(render_draft_review_note(&out));
                }
                // PASS / UNSURE：注记随卡（UNSURE 附意见请人工重点核对，
                // 不自动重做——机器判定不了的事交人）。
                _ => review_note = Some(render_draft_review_note(&out)),
            },
        }

        let summary_preview = doc.summary.clone();
        let payload = PlanConfirmPayload {
            project_id: project.id,
            project_name: project.name.clone(),
            round,
            reject_count,
            parse_fallback,
            plan_doc_path: PLAN_DOC_REL_PATH.to_string(),
            summary: doc.summary,
            goals: doc.goals,
            architecture: doc.architecture,
            modules: doc.modules,
            acceptance_criteria: doc.acceptance_criteria,
            package_script: doc.package_script,
            risks: doc.risks,
            plan_markdown: doc.raw_markdown,
            draft_issue_id: Some(draft_issue.id),
            last_reject_reason: None,
            warning: disk_warning,
            preliminary_review: review_note,
        };
        let payload_json = serde_json::to_string(&payload)
            .map_err(|e| format!("序列化 PlanConfirm payload 失败：{e}"))?;
        create_plan_confirm_card(store, &system, card_host, Some(project.id), &payload_json)?;
        // 子单结果返回步骤 2 单（拍板：子单干完 → 结果返回步骤单）。
        if card_host != draft_issue.id {
            let _ = store.add_comment(NewComment {
                issue_id: card_host,
                author: system.clone(),
                content: format!(
                    "📝 本轮方案起草子单 {} 已交付：{}\n\n完整方案见 `docs/plan.md`，\
                     确认卡挂在本单（人工确认/打回）。",
                    draft_issue.number,
                    if summary_preview.is_empty() {
                        "（无摘要，详见方案正文）"
                    } else {
                        &summary_preview
                    }
                ),
                parent_id: None,
                ctype: CommentType::System,
            });
        }
    }

    super::steps::mark_step2_pending_confirm(store, project.id, "方案起草完成，待人工确认");

    info!(
        "[ReqDev] 项目 {}「{}」方案起草完成，已挂 PlanConfirm 确认卡（draft={}）",
        project.id, project.name, draft_issue.number
    );
    Ok(true)
}

fn parse_round_from_origin(origin: Option<&TaskOrigin>) -> Option<usize> {
    let id = &origin?.origin_id;
    let tail = id.rsplit("round:").next()?;
    tail.parse::<usize>().ok().filter(|&n| n >= 1)
}

/// 从确认卡挂载单解析本轮承载起草单：旧形态卡挂起草单（挂载单本身即
/// 起草单）第一层直接命中；新形态卡挂步骤 2 固定步骤单（`req_step`）→
/// 回退查该项目最新活跃起草单（id 最大）。返回 `None` = 无活跃起草单
/// （已收口或异常态）。
fn resolve_carrier_draft(store: &BoardStore, issue_id: i64, project_id: i64) -> Option<Issue> {
    if let Ok(issue) = store.get_issue(issue_id)
        && issue
            .origin
            .as_ref()
            .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
    {
        return Some(issue);
    }
    store
        .list_issues(&IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .ok()?
        .into_iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
                && !matches!(i.status, IssueStatus::Done | IssueStatus::Cancelled)
        })
        .max_by_key(|i| i.id)
}

/// 该项目已发起过的起草轮数（含已收口/已取消）——新一轮起草的 round 基数。
fn count_draft_rounds(store: &BoardStore, project_id: i64) -> usize {
    store
        .list_issues(&IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .map(|issues| {
            issues
                .iter()
                .filter(|i| {
                    i.origin
                        .as_ref()
                        .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
                })
                .count()
        })
        .unwrap_or(0)
}

/// 驳回意见提取：WSAPI 链路的 `human_input` 是结构化 JSON
/// `{"action":"reject","reason":"…"}`（touchpoints 响应层组装），直调/测试
/// 可能传纯文本——优先解析 JSON 取 `reason`，解析失败回落原文 trim。
fn reject_reason_from_input(human_input: &str) -> String {
    serde_json::from_str::<serde_json::Value>(human_input)
        .ok()
        .and_then(|v| {
            v.get("reason")
                .and_then(|r| r.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| human_input.trim().to_string())
}

/// 确认卡收口处理（接缝 S6 → `RequirementDevFlow::on_touchpoint_resolved`）。
pub(crate) fn handle_plan_confirm_resolved(
    deps: &BoardReviewDeps,
    project_id: i64,
    issue_id: i64,
    touchpoint_id: i64,
    action: &str,
    human_input: &str,
) {
    let store = &deps.store;
    let system = Actor::system("board");
    let Ok(project) = store.get_project(project_id) else {
        warn!("[ReqDev] on_touchpoint_resolved 查项目 {project_id} 失败，忽略");
        return;
    };

    let tp = store.get_touchpoint(touchpoint_id).ok().flatten();
    let orig_payload: Option<PlanConfirmPayload> = tp
        .as_ref()
        .and_then(|t| serde_json::from_str::<PlanConfirmPayload>(&t.payload).ok());

    match action {
        "confirm" => {
            if project.status != ProjectStatus::PendingConfirm.as_str() {
                info!(
                    "[ReqDev] 项目 {project_id} 已是 `{}`，忽略重复 confirm",
                    project.status
                );
                return;
            }
            let input_val: serde_json::Value =
                serde_json::from_str(human_input).unwrap_or_else(|_| serde_json::json!({}));

            // 1. 若人工在工作台修改了方案正文，同步写回 docs/plan.md。
            let edited_plan_md = input_val
                .get("plan_markdown")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(md) = edited_plan_md
                && let Some(dir) = project
                    .directory
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let plan_path = Path::new(dir).join(PLAN_DOC_REL_PATH);
                if let Some(parent) = plan_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(e) = std::fs::write(&plan_path, format!("{md}\n")) {
                    warn!("[ReqDev] 同步人工编辑版 docs/plan.md 失败：{e}");
                }
            }

            // 2. 计算冻结验收标准（人工编辑优先 > 方案草案 > 项目原验收标准）。
            let frozen_ac = input_val
                .get("acceptance_criteria")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    orig_payload
                        .as_ref()
                        .filter(|p| !p.acceptance_criteria.is_empty())
                        .map(|p| {
                            p.acceptance_criteria
                                .iter()
                                .map(|line| format!("- {line}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                })
                .or_else(|| {
                    (!project.acceptance_criteria.trim().is_empty())
                        .then(|| project.acceptance_criteria.clone())
                });

            // 3. 项目状态 pending_confirm → active + 冻结 AC；phase 经 steps
            //    收口：步骤 2 完成 → 步骤 3（验收设计，瞬时，进入即完成）
            //    → 进入步骤 4（规格冻结，planning）。
            if let Err(e) = store.update_project(
                project.id,
                &ProjectPatch {
                    status: Some(ProjectStatus::Active.as_str().to_string()),
                    acceptance_criteria: frozen_ac.clone(),
                    ..Default::default()
                },
            ) {
                warn!("[ReqDev] 方案确认推进项目 {project_id} → active 失败：{e}");
                return;
            }
            super::steps::confirm_step2_pass_step3_enter_step4(
                store,
                project.id,
                "验收标准已随方案确认冻结",
                "两级任务拆解启动",
            );

            // 4. 关闭本轮承载起草子单（步骤 2 的工单画上句号）。卡挂步骤 2
            //    固定步骤单（issue_id 非起草单）→ resolve_carrier_draft 第二
            //    层找最新活跃起草单；旧形态卡挂起草单第一层直接命中；旧旧
            //    形态卡挂伞单且无活跃起草单 → None 跳过不误关伞单。
            let carrier = resolve_carrier_draft(store, issue_id, project.id);
            if let Some(carrier) = carrier
                && carrier.status == IssueStatus::InReview
                && let Err(e) = store.transition_issue(carrier.id, IssueStatus::Done, &system)
            {
                warn!("[ReqDev] 确认后关闭起草单 {} 失败：{e}", carrier.number);
            }

            // 5. 将冻结的 AC 与方案引路段同步到伞单，供 planner 拆解直接消费。
            let Ok(mut umbrella) = ensure_umbrella_issue(store, &project, &system) else {
                warn!("[ReqDev] 项目 {project_id} 保障伞单失败，无法启动拆解");
                return;
            };

            let mut new_desc = umbrella.description.clone();
            if !new_desc.contains(CONFIRMED_PLAN_MARKER) {
                let summary_line = orig_payload
                    .as_ref()
                    .map(|p| p.summary.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("详见项目根 docs/plan.md（项目目录下，不在 code/ 执行根内）");
                let modules_block = orig_payload
                    .as_ref()
                    .filter(|p| !p.modules.is_empty())
                    .map(|p| {
                        let list = p
                            .modules
                            .iter()
                            .enumerate()
                            .map(|(i, m)| format!("{}. {m}", i + 1))
                            .collect::<Vec<_>>()
                            .join("\n");
                        format!("\n模块规划：\n{list}\n")
                    })
                    .unwrap_or_default();
                if !new_desc.is_empty() && !new_desc.ends_with('\n') {
                    new_desc.push('\n');
                }
                new_desc.push_str(&format!(
                    "\n{CONFIRMED_PLAN_MARKER}\n\n\
                     方案文档：`{PLAN_DOC_REL_PATH}`（路径相对**项目根**——项目目录下的系统档案区，\
                     不在 worker 执行根 code/ 内；子任务引用此输入时 [READ] 写 `{PLAN_DOC_REL_PATH}`）\n\
                     方案摘要：{summary_line}\n\
                     {modules_block}"
                ));
            }
            if let Ok(updated) = store.update_issue(
                umbrella.id,
                &IssuePatch {
                    description: Some(new_desc),
                    acceptance_criteria: frozen_ac,
                    ..Default::default()
                },
                &system,
            ) {
                umbrella = updated;
            }

            let _ = store.add_comment(NewComment {
                issue_id: umbrella.id,
                author: system.clone(),
                content: "✅ 方案已人工确认并冻结验收标准（pending_confirm → active），正在发起两级任务拆解…".to_string(),
                parent_id: None,
                ctype: CommentType::System,
            });

            // 5. 发起拆解链（有 tokio runtime 且 moderator_loop 就绪时立即发车）。
            try_spawn_plan_for_umbrella(deps, umbrella);
        }

        "reject" => {
            // 按建议返工（拍板：返工不是新建步骤单，是步骤单再建一张**新
            // 子单**再干一轮——关闭当前活跃起草子单 → cancelled，新一轮起草
            // 驳回意见随新任务书下发；人工打回不限次，无机器预算死路）。
            if project.status != ProjectStatus::PendingConfirm.as_str() {
                return;
            }
            let reason = reject_reason_from_input(human_input);
            let _ = store.add_comment(NewComment {
                issue_id,
                author: system.clone(),
                content: format!(
                    "🔄 方案已驳回：关闭本轮起草子单，另建新子单按意见返工（不限次数）：\n> {reason}"
                ),
                parent_id: None,
                ctype: CommentType::System,
            });
            let feedback = format!("请逐条修正以下人工驳回意见，重新交付完整方案：\n{reason}");
            // 委托方步骤 2 单回炉（in_review → in_progress）：驳回 = 评审
            // 不通过，回到起草中等新一轮交付。
            super::steps::reopen_step2_to_drafting(store, project.id);
            // 关闭全部活跃起草单（正常至多一张活跃；start_draft_round 幂等闸
            // 会命中活跃单拒绝新建，必须先关再建）。新形态下本轮起草单已交付
            // 即 done，此循环通常空转。
            if let Ok(issues) = store.list_issues(&IssueFilter {
                project_id: Some(project.id),
                ..Default::default()
            }) {
                for i in issues.iter().filter(|i| {
                    i.origin
                        .as_ref()
                        .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
                        && !matches!(i.status, IssueStatus::Done | IssueStatus::Cancelled)
                }) {
                    let _ = store.transition_issue(i.id, IssueStatus::Cancelled, &system);
                }
            }
            let rounds = count_draft_rounds(store, project.id);
            if let Err(e) = start_draft_round(deps, project.id, rounds + 1, Some(&feedback)) {
                warn!("[ReqDev] 项目 {project_id} 驳回后新建起草子单失败：{e}");
            }
        }

        "reject_scratch" => {
            // 推倒重来：关闭当前起草单，发起新一轮全新起草（人工打回不限次）。
            // 否决原因随任务书下发（新设计须避开旧方案的否决点）。
            if project.status != ProjectStatus::PendingConfirm.as_str() {
                return;
            }
            let reason = reject_reason_from_input(human_input);
            let _ = store.add_comment(NewComment {
                issue_id,
                author: system.clone(),
                content: format!(
                    "🔄 方案推倒重来：关闭本轮起草单，发起新一轮全新设计（不限次数）。否决原因：\n> {}",
                    if reason.is_empty() { "（未填写）" } else { reason.as_str() }
                ),
                parent_id: None,
                ctype: CommentType::System,
            });
            // 先关掉全部活跃起草单（start_draft_round 的幂等闸会命中活跃单
            // 拒绝新建）。新形态下本轮起草单已交付即 done，此循环通常空转。
            // 推倒重来同属评审不通过：委托方步骤 2 单回炉到起草中。
            super::steps::reopen_step2_to_drafting(store, project.id);
            if let Ok(issues) = store.list_issues(&IssueFilter {
                project_id: Some(project.id),
                ..Default::default()
            }) {
                for i in issues.iter().filter(|i| {
                    i.origin
                        .as_ref()
                        .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
                        && !matches!(i.status, IssueStatus::Done | IssueStatus::Cancelled)
                }) {
                    let _ = store.transition_issue(i.id, IssueStatus::Cancelled, &system);
                }
            }
            let feedback = (!reason.is_empty()).then(|| {
                format!(
                    "【推倒重来】上轮方案已被人工整体否决，请全新设计、不要沿用旧方案结构。否决原因：\n{reason}"
                )
            });
            let rounds = count_draft_rounds(store, project.id);
            if let Err(e) = start_draft_round(deps, project.id, rounds + 1, feedback.as_deref()) {
                warn!("[ReqDev] 项目 {project_id} 推倒重来新起草失败：{e}");
            }
        }

        "cancel" => {
            if project.status == ProjectStatus::PendingConfirm.as_str()
                && let Err(e) = store.update_project(
                    project.id,
                    &ProjectPatch {
                        status: Some(ProjectStatus::Archived.as_str().to_string()),
                        ..Default::default()
                    },
                )
            {
                warn!("[ReqDev] 放弃方案归档项目 {project_id} 失败：{e}");
            }
            // 取消全部尚未终态的隐藏起草单。
            if let Ok(issues) = store.list_issues(&IssueFilter {
                project_id: Some(project.id),
                ..Default::default()
            }) {
                for i in issues {
                    if i.origin
                        .as_ref()
                        .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
                        && !matches!(i.status, IssueStatus::Done | IssueStatus::Cancelled)
                    {
                        let _ = store.transition_issue(i.id, IssueStatus::Cancelled, &system);
                    }
                }
            }
            let _ = store.add_comment(NewComment {
                issue_id,
                author: system,
                content: "🚫 方案确认已放弃，项目已归档（pending_confirm → archived）".to_string(),
                parent_id: None,
                ctype: CommentType::System,
            });
        }

        other => {
            warn!("[ReqDev] 忽略未识别的 PlanConfirm 收口动作 `{other}` (project={project_id})");
        }
    }
}

fn read_plan_md(project: &Project) -> Option<String> {
    let dir = project.directory.as_deref()?.trim();
    if dir.is_empty() {
        return None;
    }
    std::fs::read_to_string(Path::new(dir).join(PLAN_DOC_REL_PATH)).ok()
}

/// 尝试为已确认项目的伞单发起拆解链（有 tokio runtime + moderator_loop 就绪时
/// 发车；否则留痕由 `recover` 或人工 `issue.plan` 补发）。
pub(crate) fn try_spawn_plan_for_umbrella(deps: &BoardReviewDeps, umbrella: Issue) {
    let already_running = RUNNING_PLANS
        .lock()
        .values()
        .any(|rp| rp.issue_id == umbrella.id);
    if already_running {
        return;
    }
    let Some(agent_loop) = deps.moderator_loop.read().clone() else {
        let _ = deps.store.add_comment(NewComment {
            issue_id: umbrella.id,
            author: Actor::system("board"),
            content:
                "⏸ 主 Agent 尚未就绪，拆解链暂未发车——就绪后由重启恢复或手动 `issue.plan` 触发"
                    .to_string(),
            parent_id: None,
            ctype: CommentType::System,
        });
        return;
    };
    if tokio::runtime::Handle::try_current().is_err() {
        warn!(
            "[ReqDev] 当前线程无 tokio runtime，跳过拆解链异步发车（umbrella={}）",
            umbrella.number
        );
        return;
    }
    let plan_id = format!("plan-{}-{}", umbrella.id, now_ms());
    let cfg = plan_chain_cfg(Some(deps.home.as_path()));
    let env = Arc::new(PlanChainEnv {
        store: deps.store.clone(),
        cluster: Some(deps.cluster.clone()),
        agent_loop,
        issue: umbrella,
        actor: Actor::system("board"),
        home: Some(deps.home.clone()),
        hub: None,
        estop: Some(deps.estop.clone()),
    });
    spawn_plan_chain(env, plan_id, 1, cfg);
}

/// 重启恢复（方案起草 / 确认挂卡 / 拆解起步三段），由 `RequirementDevFlow::recover` 调用。
pub(crate) fn recover_drafting_and_confirm(deps: &BoardReviewDeps) {
    let store = &deps.store;
    let Ok(projects) = store.list_projects() else {
        return;
    };
    let system = Actor::system("board");

    for project in projects
        .into_iter()
        .filter(|p| p.project_type == nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV)
        .filter(|p| !super::steps::is_terminal_project_status(&p.status))
    {
        let issues = match store.list_issues(&IssueFilter {
            project_id: Some(project.id),
            ..Default::default()
        }) {
            Ok(v) => v,
            Err(_) => continue,
        };

        if project.status == ProjectStatus::PendingConfirm.as_str() {
            let umbrella = issues.iter().find(|i| {
                i.parent_issue_id.is_none()
                    && i.origin
                        .as_ref()
                        .is_some_and(|o| o.origin_type == "project")
            });
            // 旧形态守卫：升级前旧版把确认卡挂在伞单（起草单已 done）——伞单
            // 仍有 Pending 卡时不动（人工 respond 后走 confirm/reject 臂的
            // 旧形态兼容分支），避免补挂第二张卡。
            let has_legacy_umbrella_card = umbrella.is_some_and(|u| {
                store
                    .list_touchpoints_by_issue(u.id)
                    .map(|tps| {
                        tps.iter().any(|t| {
                            t.kind == TouchpointKind::PlanConfirm
                                && t.status == TouchpointStatus::Pending
                        })
                    })
                    .unwrap_or(false)
            });
            if has_legacy_umbrella_card {
                continue;
            }

            let drafts: Vec<&Issue> = issues
                .iter()
                .filter(|i| {
                    i.origin
                        .as_ref()
                        .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
                })
                .collect();

            // 新形态主臂（子单交付即完成）：步骤 2 单 in_review = 待人工裁决
            // 态（评审中/等人评审）。pending 卡在场 = 无事可做；缺席（重启
            // 打断在挂卡前）不在此处理——落到下方「无活跃起草单 + plan.md
            // 在场 + 起草单已 done」补挂臂（该臂自带 pending 卡防重挂守卫）。
            if let Ok(Some(s2)) = super::step_issues::find_step_issue(store, project.id, 2)
                && s2.status == IssueStatus::InReview
            {
                let has_pending_card = store
                    .list_touchpoints_by_issue(s2.id)
                    .map(|tps| {
                        tps.iter().any(|t| {
                            t.kind == TouchpointKind::PlanConfirm
                                && t.status == TouchpointStatus::Pending
                        })
                    })
                    .unwrap_or(false);
                if has_pending_card {
                    continue;
                }
            }

            if let Some(in_review) = drafts.iter().find(|d| d.status == IssueStatus::InReview) {
                // in_review = 待确认态（工单已交付待裁决）：pending 卡挂在
                // 步骤 2 固定步骤单——在场 = 无事可做；缺席（重启打断在挂
                // 卡前）= 重跑交付处理补挂（on_draft_delivered 幂等：已
                // in_review 不再转移）。
                let has_pending_card = super::step_issues::find_step_issue(store, project.id, 2)
                    .ok()
                    .flatten()
                    .map(|s2| {
                        store
                            .list_touchpoints_by_issue(s2.id)
                            .map(|tps| {
                                tps.iter().any(|t| {
                                    t.kind == TouchpointKind::PlanConfirm
                                        && t.status == TouchpointStatus::Pending
                                })
                            })
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if has_pending_card {
                    // 旧形态存量收敛（拍板 2026-12-15「子单交付即完成」）：
                    // 老版本停在 in_review 待裁决的起草单就地转 done、委托方
                    // 步骤 2 单推 in_review（评审中/待人工裁决），与新形态
                    // 对齐；pending 卡原样保留（用户正在等的卡不重挂）。
                    if in_review.status != IssueStatus::Done
                        && let Err(e) =
                            store.transition_issue(in_review.id, IssueStatus::Done, &system)
                    {
                        warn!(
                            "[ReqDev] 存量收敛：起草单 {} 转 done 失败：{e}",
                            in_review.number
                        );
                    }
                    super::steps::mark_step2_reviewing(store, project.id);
                    continue;
                }
                if tokio::runtime::Handle::try_current().is_ok() {
                    let deps_c = deps.clone();
                    let draft_c = (*in_review).clone();
                    tokio::spawn(async move {
                        if let Err(e) = on_draft_delivered(&deps_c, &draft_c).await {
                            warn!(
                                "[ReqDev] 重启恢复起草单 {} 解析挂卡失败：{e}",
                                draft_c.number
                            );
                        }
                    });
                }
                continue;
            }

            if let Some(pending_dispatch) = drafts
                .iter()
                .find(|d| matches!(d.status, IssueStatus::Backlog | IssueStatus::Todo))
            {
                dispatch_draft_issue(deps, pending_dispatch.id, &system);
                continue;
            }

            if drafts.iter().any(|d| d.status == IssueStatus::InProgress) {
                // 在途派发交集群/超时 sweep 接管；无在途派发的 in_progress
                // 起草单 = 解析失败重派时停车（节点当时不可用）的残留——
                // 补重派（有在途派发的单 dispatch_issue_core 会诚实拒绝，
                // 双保险）。
                for d in drafts
                    .iter()
                    .filter(|d| d.status == IssueStatus::InProgress)
                {
                    if !store.has_active_dispatch(d.id).unwrap_or(true) {
                        dispatch_draft_retry(deps, d.id, &system, None);
                    }
                }
                continue;
            }

            // 无活跃起草单：若有已落盘 docs/plan.md 且最近起草单已收口，
            // 说明重启打断在收口与挂卡之间 → 补挂确认卡（卡挂步骤 2 固定
            // 步骤单——拍板：卡挂步骤单；步骤单缺席回落伞单）；否则补发
            // 起草单。
            if let Some(plan_md) = read_plan_md(&project).filter(|s| !s.trim().is_empty())
                && drafts.iter().any(|d| d.status == IssueStatus::Done)
            {
                let doc = parse_draft_plan_doc(&plan_md).unwrap_or(DraftPlanDoc {
                    summary: truncate_utf8(plan_md.trim(), 180),
                    raw_markdown: plan_md.clone(),
                    ..Default::default()
                });
                let payload = PlanConfirmPayload {
                    project_id: project.id,
                    project_name: project.name.clone(),
                    round: drafts.len().max(1),
                    reject_count: 0,
                    parse_fallback: false,
                    plan_doc_path: PLAN_DOC_REL_PATH.to_string(),
                    summary: doc.summary,
                    goals: doc.goals,
                    architecture: doc.architecture,
                    modules: doc.modules,
                    acceptance_criteria: doc.acceptance_criteria,
                    package_script: doc.package_script,
                    risks: doc.risks,
                    plan_markdown: plan_md,
                    draft_issue_id: drafts.last().map(|d| d.id),
                    last_reject_reason: None,
                    warning: None,
                    // 重启恢复补挂（收口与挂卡之间的打断残段）：不重跑初评
                    // ——恢复面只补卡不阻塞（初评已在常规交付链跑过/或历史
                    // 轮无初评语义），None = 卡面无初评注记，人工确认仍是
                    // 最终裁决。
                    preliminary_review: None,
                };
                if let Ok(json) = serde_json::to_string(&payload) {
                    // 挂载单：步骤 2 固定步骤单优先，缺则退伞单。
                    let target = match super::step_issues::find_step_issue(store, project.id, 2) {
                        Ok(Some(s2)) => s2.id,
                        _ => match ensure_umbrella_issue(store, &project, &system) {
                            Ok(u) => u.id,
                            Err(_) => continue,
                        },
                    };
                    // 防重挂守卫：目标单已有 pending 确认卡 = 卡未丢，跳过
                    //（新形态下每次重启都会走到本臂——起草单 done 是常态态
                    // 而非异常，无守卫则等人工期间重启必重复挂卡）。
                    let has_pending = store
                        .list_touchpoints_by_issue(target)
                        .map(|tps| {
                            tps.iter().any(|t| {
                                t.kind == TouchpointKind::PlanConfirm
                                    && t.status == TouchpointStatus::Pending
                            })
                        })
                        .unwrap_or(false);
                    if has_pending {
                        continue;
                    }
                    let _ =
                        create_plan_confirm_card(store, &system, target, Some(project.id), &json);
                    super::steps::mark_step2_pending_confirm(
                        store,
                        project.id,
                        "重启恢复：补挂方案确认卡",
                    );
                }
                continue;
            }

            if let Err(e) = start_draft_round(deps, project.id, drafts.len() + 1, None) {
                warn!("[ReqDev] 重启恢复项目 {} 补发起草单失败：{e}", project.id);
            }
            continue;
        }

        // 步骤 3（验收设计，瞬时）被重启打断：补完成留痕并推进步骤 4。
        let phase_now = if project.phase == ProjectPhase::AcceptanceDesigning.as_str() {
            super::steps::recover_step3_to_step4(
                store,
                project.id,
                "验收标准随方案确认冻结",
                "两级任务拆解启动",
            );
            ProjectPhase::Planning.as_str().to_string()
        } else {
            project.phase.clone()
        };

        // 步骤 4（规格冻结）：已确认但拆解尚未产出子单 → 补发拆解；已有子单
        // → 步骤 4 完成留痕 + 进入步骤 5（迭代实现）。
        if project.status == ProjectStatus::Active.as_str()
            && phase_now == ProjectPhase::Planning.as_str()
        {
            let has_real_subtasks = issues.iter().any(|i| {
                i.parent_issue_id.is_some()
                    && !i
                        .origin
                        .as_ref()
                        .is_some_and(|o| nemesis_board::is_auxiliary_child_origin(&o.origin_type))
            });
            if has_real_subtasks {
                super::steps::complete_step4_enter_step5(
                    store,
                    project.id,
                    "重启恢复：拆解子单已在库",
                );
            } else if let Some(u) = issues.iter().find(|i| {
                i.parent_issue_id.is_none()
                    && i.origin
                        .as_ref()
                        .is_some_and(|o| o.origin_type == "project")
            }) {
                try_spawn_plan_for_umbrella(deps, u.clone());
            }
        }
    }
}

#[cfg(test)]
#[path = "draft_tests.rs"]
mod draft_tests;
