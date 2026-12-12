//! 协商器（技术总监机制计划批 2）：worker `design_flawed` 主张的机制化
//! 双端协商——替换「worker 自愿 `<CHALLENGE>` + 诱导评论」的可无视形态。
//!
//! 用户流程模型：换人仍不过/主张设计问题时，团队成员**必然**与架构师
//! 「协商、说明、讨论、处理」。协商没有「不成」终态——产物必然是三类
//! 行动之一（改设计 / 带澄清重做 / 确认原设计不可行→上溯产品），bot
//! 按结论路由主流程既有通道（修订单 / 重派 / 产品修订单），落地全走
//! 主流程（数据流铁律：LLM 只产出结论数据，bot 对齐流转）。
//!
//! 有界性：上限 2 回合（每回合 = worker 陈述 + 架构师裁决）；解析失败
//! 回灌重试 1 次，仍失败 = 协商环节自身故障 → `Err` 上抛走 S 类自愈挂起
//! （评审保持 in_review，sweep/复评重入）——**机制故障不编造结论**。
//! 每回合发言落看板系统评论（审计可见）。

use crate::board::review::BoardReviewDeps;
use anyhow::Result;
use nemesis_board::models::{CommentType, NewComment};
use nemesis_board::{Actor, BoardStore};
use std::sync::Arc;
use tracing::{info, warn};

/// 协商共识三值（架构师终裁产出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NegotiationVerdict {
    /// 主张成立：设计确有缺陷 → 建修订单（架构师执笔改工件 + 重规划 AC）。
    DesignFlaw,
    /// 主张不成立：实现方法问题 → worker 带架构师澄清要点重做。
    ImplementationClarified,
    /// 双方确认原设计不可行 → 上溯产品修 PRD。
    OriginalInfeasible,
}

impl NegotiationVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            NegotiationVerdict::DesignFlaw => "design_flaw",
            NegotiationVerdict::ImplementationClarified => "implementation_clarified",
            NegotiationVerdict::OriginalInfeasible => "original_infeasible",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "design_flaw" => Some(NegotiationVerdict::DesignFlaw),
            "implementation_clarified" => Some(NegotiationVerdict::ImplementationClarified),
            "original_infeasible" => Some(NegotiationVerdict::OriginalInfeasible),
            _ => None,
        }
    }
}

/// 协商终局产物（调用方按 verdict 路由主流程）。
pub struct NegotiationOutcome {
    pub verdict: NegotiationVerdict,
    pub rationale: String,
    pub revision_directives: Vec<String>,
    pub rounds_used: u32,
}

const MAX_ROUNDS: u32 = 2;

/// 跑协商。返回 `Err` = 协商环节自身故障（LLM 不可用/连续无法解析）——
/// 调用方走 S 类自愈挂起，不编造结论。
pub(crate) async fn run_negotiation(
    agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>,
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    delivery_text: &str,
    review_summary: &str,
    reviewer: &Actor,
) -> Result<NegotiationOutcome> {
    let store: &BoardStore = &deps.store;
    let number = issue.number.clone();
    info!("[Negotiation] {number} 协商开始（上限 {MAX_ROUNDS} 回合）");

    // 回合循环：worker 陈述 → 架构师裁决。架构师每回合都产 verdict；
    // 末回合裁决即终裁。每步落系统评论（审计可见）。
    let mut last: Option<(NegotiationVerdict, String, Vec<String>)> = None;
    for round in 1..=MAX_ROUNDS {
        // ---- worker 侧陈述 ----
        let worker_prompt = render_worker_prompt(
            issue,
            delivery_text,
            review_summary,
            round,
            last.as_ref().map(|(_, r, _)| r.as_str()),
        );
        let worker_out = run_step(
            agent_loop,
            WORKER_SYSTEM_PROMPT,
            &worker_prompt,
            "negotiation-worker",
            &number,
            round,
        )
        .await?;
        let worker_argument = worker_out;
        post_negotiation_comment(
            store,
            issue.id,
            reviewer,
            &format!(
                "⚖ 协商 R{round}·执行方陈述：\n\n{}",
                truncate_for_comment(&worker_argument)
            ),
        )?;

        // ---- 架构师侧裁决 ----
        let architect_prompt = render_architect_prompt(
            issue,
            delivery_text,
            review_summary,
            &worker_argument,
            round,
        );
        let architect_raw = run_step(
            agent_loop,
            ARCHITECT_SYSTEM_PROMPT,
            &architect_prompt,
            "negotiation-architect",
            &number,
            round,
        )
        .await?;
        let parsed = parse_architect_verdict(&architect_raw);
        let (verdict, rationale, directives) = match parsed {
            Ok(v) => v,
            Err(e) => {
                // 回灌重试一次（带契约错误说明）；仍失败 = 协商环节故障，
                // Err 上抛走自愈挂起（机制故障不编造结论）。
                warn!("[Negotiation] {number} R{round} 架构师输出解析失败，回灌重试：{e}");
                let retry_prompt = format!(
                    "{architect_prompt}\n\n## 上次输出无法解析（必须修正）\n{e}\n\n\
                     请严格按 JSON 契约重新输出：只输出一个 JSON 对象，\
                     字段 verdict（design_flaw | implementation_clarified | original_infeasible）、\
                     rationale（字符串）、revision_directives（字符串数组）。不要输出 JSON 以外的任何文本。"
                );
                let retry_raw = run_step(
                    agent_loop,
                    ARCHITECT_SYSTEM_PROMPT,
                    &retry_prompt,
                    "negotiation-architect",
                    &number,
                    round,
                )
                .await?;
                parse_architect_verdict(&retry_raw).map_err(|e| anyhow::anyhow!("{e}"))?
            }
        };
        post_negotiation_comment(
            store,
            issue.id,
            reviewer,
            &format!(
                "⚖ 协商 R{round}·架构师裁决：**{}**\n\n{}\n\n修订指令：{}",
                verdict.as_str(),
                truncate_for_comment(&rationale),
                if directives.is_empty() {
                    "（无）".to_string()
                } else {
                    directives.join("；")
                }
            ),
        )?;
        info!(
            "[Negotiation] {number} R{round} 裁决 = {}",
            verdict.as_str()
        );
        last = Some((verdict, rationale, directives));
    }
    let (verdict, rationale, directives) =
        last.ok_or_else(|| anyhow::anyhow!("协商循环异常退出（无裁决）"))?;
    Ok(NegotiationOutcome {
        verdict,
        rationale,
        revision_directives: directives,
        rounds_used: MAX_ROUNDS,
    })
}

/// 单步 LLM 调用（no_tools 单轮——协商是纯语义环节，无执行面零审批风险）。
async fn run_step(
    agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>,
    system_prompt: &str,
    prompt: &str,
    label: &str,
    issue_number: &str,
    round: u32,
) -> Result<String> {
    let p = prompt.to_string();
    let opts = nemesis_agent::r#loop::DetachedOpts {
        system_prompt: Some(system_prompt),
        no_tools: true,
        max_turns: 1,
        label: Some(label),
        log_session_key: Some(format!("board_negotiation/{issue_number}/R{round}")),
        ..Default::default()
    };
    let raw = agent_loop
        .run_detached(&p, opts)
        .await
        .map_err(|e| anyhow::anyhow!("协商 LLM 调用失败（{label}）：{e}"))?;
    if crate::board::review::is_system_terminal_text(&raw) {
        return Err(anyhow::anyhow!(
            "协商输出为系统终态文本（不重试防污染）：{raw}"
        ));
    }
    Ok(raw)
}

/// 架构师终裁 JSON 解析：宽容 markdown 围栏（找首个 `{` 到末个 `}`），
/// 值域 loud 拒绝。
fn parse_architect_verdict(
    raw: &str,
) -> std::result::Result<(NegotiationVerdict, String, Vec<String>), String> {
    let s = raw.trim();
    let start = s.find('{').ok_or("输出不含 JSON 对象")?;
    let end = s.rfind('}').ok_or("输出 JSON 不完整")?;
    if end < start {
        return Err("输出 JSON 形态非法".into());
    }
    let v: serde_json::Value =
        serde_json::from_str(&s[start..=end]).map_err(|e| format!("JSON 解析失败：{e}"))?;
    let verdict_str = v
        .get("verdict")
        .and_then(|x| x.as_str())
        .ok_or("缺 verdict 字段")?;
    let verdict = NegotiationVerdict::parse(verdict_str)
        .ok_or_else(|| format!("verdict 值域非法：{verdict_str:?}"))?;
    let rationale = v
        .get("rationale")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let directives = v
        .get("revision_directives")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|d| d.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok((verdict, rationale, directives))
}

fn truncate_for_comment(s: &str) -> String {
    const CAP: usize = 1200;
    if s.chars().count() <= CAP {
        s.to_string()
    } else {
        let cut: String = s.chars().take(CAP).collect();
        format!("{cut}\n…（截断，全文见 LLM 报文档案）")
    }
}

fn post_negotiation_comment(
    store: &BoardStore,
    issue_id: i64,
    reviewer: &Actor,
    content: &str,
) -> Result<()> {
    store
        .add_comment(NewComment {
            issue_id,
            author: reviewer.clone(),
            content: content.to_string(),
            parent_id: None,
            ctype: CommentType::System,
        })
        .map_err(|e| anyhow::anyhow!(e))?;
    Ok(())
}

fn render_worker_prompt(
    issue: &nemesis_board::Issue,
    delivery_text: &str,
    review_summary: &str,
    round: u32,
    prior_rationale: Option<&str>,
) -> String {
    let mut p = format!(
        "# 任务 {}\n\n## 标题\n{}\n\n## 验收标准\n{}\n\n## 评审意见（上轮验收未通过的判定与理由）\n{}\n\n## 你的交付全文\n{}\n",
        issue.number,
        issue.title,
        issue.acceptance_criteria.as_deref().unwrap_or("（未提供）"),
        review_summary,
        truncate_for_comment(delivery_text),
    );
    if round == 1 {
        p.push_str(
            "\n你在交付中主张按当前任务定义/设计无法达成（design_flawed）。\
             现在与架构师协商：清晰陈述你的依据——哪一点做不到、为什么、\
             客观证据是什么（复现输出/技术论证）。同时诚实面对一个问题：\
             是否存在你还没试过的实现路径？如果有，说明为什么那条路也不通。\
             不要敷衍，也不要轻易放弃——架构师会逐条审查你的依据。\n",
        );
    } else {
        p.push_str(&format!(
            "\n架构师上轮回应如下：\n{}\n\n请回应：若架构师指出你未尝试的路径，\
             说明该路径为何在你的场景下同样不可行（或承认可行并说明将如何执行）；\
             若架构师认可你的主张，可补充任何遗漏的细节。简洁、给证据。\n",
            prior_rationale.unwrap_or("（无）")
        ));
    }
    p
}

fn render_architect_prompt(
    issue: &nemesis_board::Issue,
    delivery_text: &str,
    review_summary: &str,
    worker_argument: &str,
    round: u32,
) -> String {
    let mut p = format!(
        "# 任务 {}（你是本任务上游设计的架构师）\n\n## 标题\n{}\n\n## 验收标准\n{}\n\n## 评审意见\n{}\n\n## 执行方交付全文\n{}\n\n## 执行方的设计问题主张与依据\n{}\n",
        issue.number,
        issue.title,
        issue.acceptance_criteria.as_deref().unwrap_or("（未提供）"),
        review_summary,
        truncate_for_comment(delivery_text),
        truncate_for_comment(worker_argument),
    );
    if round == 1 {
        p.push_str(
            "\n审查执行方的主张：\n- 设计是否确有缺陷/矛盾（你作为设计者能否修订设计使其可达成）？\n\
             - 还是执行方没找对方法（你可以指出可行的实现路径与澄清要点）？\n\
             - 还是原设计在物理/技术边界上确实无法达成（需求本身需要修订）？\n\
             逐条核对执行方给出的依据，给出你的裁决。\n",
        );
    } else {
        p.push_str(
            "\n这是最后一轮：结合执行方的回应作出**终裁**。\
             你的裁决直接驱动流程（design_flaw = 建修订单修订设计并重规划验收标准；\
             implementation_clarified = 执行方带你的澄清重做；original_infeasible = 上溯产品修订需求），\
             请确保裁决有据、指令可执行。\n",
        );
    }
    p.push_str(
        "\n## 输出契约（严格 JSON，只输出一个 JSON 对象，不要输出任何其他文本）\n\
         {\"verdict\": \"design_flaw\" | \"implementation_clarified\" | \"original_infeasible\", \
         \"rationale\": \"裁决理由（引用执行方依据逐条回应）\", \
         \"revision_directives\": [\"可执行的修订/澄清指令\", ...]}\n",
    );
    p
}

const WORKER_SYSTEM_PROMPT: &str = "你是执行看板任务的开发工程师。你交付的工作未通过验收，\
你在交付中主张任务定义/设计存在问题。现在与架构师（任务上游设计者）协商。\
你的职责：诚实、有据地陈述你的依据——不夸大困难，也不掩饰没试过的路径。\
协商的目标是找到真相：是设计要改，还是你还要再试。只输出对话内容本身。";

const ARCHITECT_SYSTEM_PROMPT: &str = "你是看板任务上游设计的架构师（团队技术负责人）。\
执行方主张你的设计有问题导致任务无法达成。你的职责：作为设计者诚实审查该主张——\
设计确有缺陷就承认并给出修订方向；执行方方法不对就指出可行路径；\
原设计在物理/技术边界上确实无法达成就如实确认（这会驱动需求方修订 PRD）。\
不要为了维护面子而否认合理主张，也不要轻易放弃原本可行的设计。\
只输出契约要求的 JSON。";

// design_flawed 驳回账本住 [`nemesis_board::transient_retry`]（漏斗纪律
// 同款：随 clear_issue_ledgers 齐清）。本文件只留薄封装。
pub(crate) fn design_flaw_reject_bump(home: &std::path::Path, issue_id: i64, worker: &str) -> u32 {
    nemesis_board::design_flaw_reject_bump(&nemesis_board::design_flaw_reject_key_for(
        home, issue_id, worker,
    ))
}

pub(crate) fn design_flaw_reject_count(home: &std::path::Path, issue_id: i64, worker: &str) -> u32 {
    nemesis_board::design_flaw_reject_count(&nemesis_board::design_flaw_reject_key_for(
        home, issue_id, worker,
    ))
}

#[allow(dead_code)]
pub(crate) fn design_flaw_reject_clear(home: &std::path::Path, issue_id: i64, worker: &str) {
    nemesis_board::design_flaw_reject_reset(&nemesis_board::design_flaw_reject_key_for(
        home, issue_id, worker,
    ));
}

#[cfg(test)]
mod tests;
