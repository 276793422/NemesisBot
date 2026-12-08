//! 技术总监（外部强制介入机制，非角色）——技术总监机制计划批 4。
//!
//! **触发者 = 内部流程，不是用户**：修正链穷尽（返工 → 换人 → 协商 →
//! 上溯产品全走完仍不收口）或预算熔断（修正链中断）时，内部流程自动
//! 调用本模块，不可跳过。职责 = 审视整条工作链（PRD → 架构 → 拆解 →
//! 交付 → 评审 → 协商全档案），归因到环节、判定可达性、给出修正方案。
//!
//! **只诊断不执笔**（用户拍板 ③）：方案落地全走主流程既有通道——
//! product → 产品修订单 / architecture → 修订单 / plan → 诚实注记（自动
//! 重排环节已停用，人工重拆解）/ implementation → 返工重派（附总监澄清）/
//! test·review → 澄清 + 复评；判「真做不到」或预算烧尽 → 停车转人工
//! （单子停「验收中」，等人工裁决：改方向 / 终止 / 复评）。
//!
//! 数据流铁律：bot 打包档案（不托付 LLM 找数据），LLM 只产出结论
//! schema；落地由 bot 路由。V1 执行体 = 主模型 + 专属提示词单次深审
//! （档案包含全部命令输出与证据；受控执行面留 V2 接线，档案包契约
//! 不变）。外部 CLI 委派臂：config 默认关，初期不做（接线点 = 本模块
//! `run_director_llm`，未来接入零改流程）。

use crate::board_review::BoardReviewDeps;
use anyhow::Result;
use nemesis_board::models::{CommentType, Issue, NewComment};
use nemesis_board::{Actor, ChallengeBlock, ChallengeConstraint, ChallengeType};
use std::sync::Arc;
use tracing::{info, warn};

/// 总监介入预算（常量硬上限，方案批 4 拍板；第二轮方案与第一轮相同 =
/// 视同穷尽，不许重复开同一方子）。
pub(crate) const DIRECTOR_MAX_ROUNDS: u32 = 2;

/// 总监介入结局。
#[derive(Debug)]
pub(crate) enum DirectorOutcome {
    /// 方案已落地主流程（调用方 return，本轮消费完毕）。
    RemedyDispatched { attribution: String, note: String },
    /// 判真做不到 → 停车转人工（改方向 / 终止 / 复评——用户主权）。
    Infeasible { rationale: String },
    /// 预算烧尽（2 轮用尽 / 方案重复）→ 停车转人工。
    Exhausted { rationale: String },
}

/// 总监结论 schema（LLM 产出的结构化数据）。
#[derive(Debug, Clone)]
pub(crate) struct DirectorVerdict {
    pub attribution: String,
    pub feasible: bool,
    pub remedy: String,
    pub directives: Vec<String>,
    pub evidence: String,
}

/// 总监轮次账本住 [`nemesis_board::transient_retry`]（漏斗纪律：随
/// [`nemesis_board::clear_issue_ledgers`] 五件套齐清，web 手动重派同清）。
/// 本文件只留薄封装。
/// 技术总监介入单一入口。返回 `Err` = 总监环节自身故障（LLM 不可用 /
/// 连续无法解析）——调用方走 S 类自愈挂起，机制故障不编造结论。
pub(crate) async fn escalate_to_director(
    agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>,
    deps: &BoardReviewDeps,
    issue: &Issue,
    trigger: &str,
    reviewer: &Actor,
) -> Result<DirectorOutcome> {
    let number = &issue.number;
    info!("[Director] {number} 技术总监介入（触发：{trigger}）");
    let store = &deps.store;

    // ---- 预算闸 ----
    let key = nemesis_board::director_key_for(&deps.home, issue.id);
    let (round_used, last_hash) = nemesis_board::director_rounds_get(&key);
    if round_used >= DIRECTOR_MAX_ROUNDS {
        return Ok(DirectorOutcome::Exhausted {
            rationale: format!(
                "技术总监已介入 {round_used}/{DIRECTOR_MAX_ROUNDS} 轮仍未收口——内外全穷尽。"
            ),
        });
    }
    let this_round = round_used + 1;

    // ---- 档案包（bot 打包，不托付 LLM 找数据）----
    let anchor_root = crate::board_review::resolve_anchor_root(deps).to_path_buf();
    let dossier = build_workchain_dossier(deps, issue, trigger, &anchor_root);
    post_review_comment_by(
        store,
        issue.id,
        reviewer,
        &format!(
            "🎩 技术总监介入（第 {this_round}/{DIRECTOR_MAX_ROUNDS} 轮，触发：{trigger}）——审视整条工作链…"
        ),
    )?;

    // ---- LLM 深审 ----
    let mut prompt = format!(
        "{dossier}\n\n## 你的任务\n\
你是技术总监：外部独立评估方，不在这条工作链的任何环节上。内部团队已经穷尽了\
返工、换人、双端协商、架构修订、产品修订全部手段，这张底层单据仍无法收口。\
现在由你审视**整条工作链是否正确**：问题出在哪个环节（PRD 本身？架构设计？\
任务拆解？执行方法？测试口径？评审判据？），是「真的做不到」还是「中间环节\
的问题」。给出可执行的修正方案——方案将由流程落回对应环节执行。\n\n\
## 输出契约（严格 JSON，只输出一个 JSON 对象，不要输出任何其他文本）\n\
{{\"attribution\": \"product\" | \"architecture\" | \"plan\" | \"implementation\" | \"test\" | \"review\", \
\"feasible\": true | false, \
\"remedy\": \"一句话方案（落回哪个环节、改什么）\", \
\"directives\": [\"可执行指令\", ...], \
\"evidence\": \"归因依据（引用档案中的具体事实）\"}}\n\n\
feasible=false 仅用于物理/需求层面确实无法达成的情况（技术上有路径就不许放弃）。"
    );
    let verdict = run_director_llm(agent_loop, &mut prompt, issue).await?;

    // ---- 方案去重（第二轮同一方子 = 视同穷尽）----
    let remedy_hash = nemesis_board::fnv1a64_of(&verdict.remedy);
    if this_round > 1 && remedy_hash == last_hash {
        nemesis_board::director_rounds_set(&key, this_round, remedy_hash);
        return Ok(DirectorOutcome::Exhausted {
            rationale: format!(
                "技术总监第 {this_round} 轮方案与上轮相同（不许重复开同一方子）——内外全穷尽。"
            ),
        });
    }
    nemesis_board::director_rounds_set(&key, this_round, remedy_hash);

    // ---- 结论落评论（审计可见）----
    let verdict_note = format!(
        "🎩 技术总监裁决（第 {this_round} 轮）：归因 **{}**；{}；方案：{}\n\n依据：{}\n指令：{}",
        verdict.attribution,
        if verdict.feasible {
            "可达成"
        } else {
            "判定不可达成"
        },
        verdict.remedy,
        truncate(&verdict.evidence, 600),
        if verdict.directives.is_empty() {
            "（无）".to_string()
        } else {
            verdict
                .directives
                .iter()
                .map(|d| format!("- {d}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
    );
    post_review_comment_by(store, issue.id, reviewer, &verdict_note)?;

    // ---- 判真做不到 → 终局 ----
    if !verdict.feasible {
        return Ok(DirectorOutcome::Infeasible {
            rationale: format!(
                "技术总监判定：{}（依据：{}）",
                verdict.remedy,
                truncate(&verdict.evidence, 300)
            ),
        });
    }

    // ---- 落地映射（全走主流程既有通道）----
    let route = dispatch_director_remedy(deps, issue, &verdict, reviewer)?;
    Ok(DirectorOutcome::RemedyDispatched {
        attribution: verdict.attribution.clone(),
        note: route,
    })
}

/// 总监方案 → 主流程路由。返回落点描述（审计/评论用）。
fn dispatch_director_remedy(
    deps: &BoardReviewDeps,
    issue: &Issue,
    verdict: &DirectorVerdict,
    reviewer: &Actor,
) -> Result<String> {
    match verdict.attribution.as_str() {
        // product → 产品修订单（批 3 通道）
        "product" => {
            let diagnosis = format!(
                "技术总监归因 product：{}\n\n依据：{}",
                verdict.remedy, verdict.evidence
            );
            let order = crate::board_review::amendment::create_product_escalation_order(
                deps,
                issue,
                &diagnosis,
                &verdict.directives,
            )
            .map_err(|e| anyhow::anyhow!(e))?;
            Ok(format!("产品修订单 {order} 已建并派发"))
        }
        // architecture → 修订单（挑战链通道，合成受理块）
        "architecture" => {
            let block = ChallengeBlock {
                challenge_type: ChallengeType::RequirementConflict,
                constraints: Vec::<ChallengeConstraint>::new(),
                proposal: truncate(
                    &format!(
                        "技术总监归因 architecture：{}（指令：{}）",
                        verdict.remedy,
                        verdict.directives.join("；")
                    ),
                    200,
                ),
            };
            let order = crate::board_review::amendment::accept_and_create_amendment_order(
                deps, issue, &block,
            )
            .map_err(|e| anyhow::anyhow!(e))?;
            Ok(format!("架构修订单 {order} 已建并派发"))
        }
        // plan → 诚实注记（自动重排环节已停用）：总监判据/方案已随裁决
        // 评论落板（verdict_note），重拆解是人工动作——按总监指令重拆解
        // 后复评/重派。
        "plan" => Ok(
            "总监归因 plan：自动重排环节已停用——总监指令已落评论，请人工按指令重拆解后复评/重派"
                .to_string(),
        ),
        // test / review → 澄清 + 复评（AC/评审判据修订指令随评论下发）
        "test" | "review" => {
            let note = format!(
                "🎩 总监指令（{} 归因）：{}\n\n{}",
                verdict.attribution,
                verdict.remedy,
                verdict
                    .directives
                    .iter()
                    .map(|d| format!("- {d}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            post_review_comment_by(&deps.store, issue.id, reviewer, &note)?;
            let _ = nemesis_web::handlers::board::retrigger_issue_review(
                &deps.store,
                issue.clone(),
                reviewer.clone(),
            );
            Ok("澄清评论已落并触发复评".to_string())
        }
        // implementation → 返工重派（总监澄清随差距评论下发，由调用方
        // 的常规重派波带走——返回注记即可，重派臂消费本评论文本）
        _ => {
            let note = format!(
                "🎩 总监指令（实现归因）：{}\n\n{}",
                verdict.remedy,
                verdict
                    .directives
                    .iter()
                    .map(|d| format!("- {d}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            post_review_comment_by(&deps.store, issue.id, reviewer, &note)?;
            Ok("总监澄清已落（随返工重派下发）".to_string())
        }
    }
}

/// 总监穷尽停车（Infeasible / Exhausted 共用；内外全穷尽的如实记账）：
/// 单子停「验收中」转人工（流程恢复）——落停车档案与 ⛔ 评论，等人工
/// 裁决（改方向 / 终止 / 复评），不终局取消。
pub(crate) fn director_terminal_close(
    deps: &BoardReviewDeps,
    issue: &Issue,
    reason: &str,
    trigger: &str,
    human_mention: &str,
) -> bool {
    // 总监轮次记忆清（穷尽后人工处置，计数作废）。
    nemesis_board::director_rounds_set(
        &nemesis_board::director_key_for(&deps.home, issue.id),
        0,
        0,
    );
    // 底层失败证据随停车下发（数据流铁律：bot 摆证据，不托付 LLM 回忆）：
    // 评论必须自带「为什么会走到这一步」的原文证据——优先收割最新
    // 一条锚点客观检查失败评论（含锚点逐条差距），回落最新验收差距评论；
    // 都缺席（如预算熔断先于任何评审差距落评论）则诚实省略证据段。
    let evidence = {
        let comments = deps.store.list_comments(issue.id).unwrap_or_default();
        let pick = |needle: &str| {
            comments
                .iter()
                .rev()
                .find(|c| c.content.contains(needle))
                .map(|c| truncate(&c.content, 600))
        };
        pick("客观锚点检查失败").or_else(|| pick("验收未通过"))
    };
    let evidence_seg = match evidence {
        Some(ev) => format!("\n\n## 底层失败证据（最新差距摘录）\n{ev}"),
        None => String::new(),
    };
    // U-A：停车现场落盘（verdict_chain 全程链）。
    let dispatches = deps.store.list_dispatches(issue.id).unwrap_or_default();
    let handoff_note = super::park_with_handoff(
        deps,
        &issue.number,
        issue.id,
        nemesis_board::handoff::HandoffSpec {
            stop_kind: "director_exhausted",
            suggested_action: "manual_check",
            hint: format!(
                "内部修正链（返工→换人→协商→架构修订→产品修订）与外部技术总监全部穷尽后仍无法收口。触发：{trigger}。{reason}\n\n此时需要人裁决：项目改方向，或终止本单。"
            ),
            resume_entry: "issue.dispatch（修订后重派）/ review.retrigger（number=NB-x）复评"
                .into(),
            environment: super::last_dispatch_env(&dispatches),
            attempted: vec![serde_json::json!({
                "action": "director",
                "result": format!(
                    "技术总监介入预算 {DIRECTOR_MAX_ROUNDS} 轮已按方案去重规则用尽/判定不可达成"
                ),
            })],
        },
    );
    let msg = format!(
        "{}🎩 技术总监穷尽：内外全穷尽仍无法收口，已停止自动处理，请人工裁决（改方向：修单据/PRD 后重派；终止：人工处理；不同意见：复评）。{handoff_note}{evidence_seg}",
        human_mention
    );
    let _ = deps.store.add_comment(NewComment {
        issue_id: issue.id,
        author: Actor::system("board-review"),
        content: msg,
        parent_id: None,
        ctype: CommentType::Comment,
    });
    crate::mail_notify::try_notify(
        "board_upgrade",
        "🎩 看板技术总监穷尽停车",
        &format!(
            "看板单 {} 技术总监穷尽（内外全穷尽仍无法收口），已停车转人工。\n\n触发：{trigger}\n{reason}",
            issue.number
        ),
    );
    super::record_auto_decide(
        deps,
        issue.id,
        "escalate_human",
        "director_exhausted",
        serde_json::json!({
            "trigger": trigger,
            "reason": reason,
        }),
    );
    warn!(
        "[BoardReview] 单 {} 总监穷尽（{trigger}）→ 停车转人工（保持 in_review）",
        issue.number
    );
    true
}

// ---- LLM 调用与解析 ----

async fn run_director_llm(
    agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>,
    prompt: &mut String,
    issue: &Issue,
) -> Result<DirectorVerdict> {
    const SYSTEM: &str = "你是技术总监：外部独立评估方，不在这条工作链的任何环节上，\
与团队无利害关系。你的职责是审视整条工作链找出问题真正所在——归因到具体环节\
（产品需求 / 架构设计 / 任务拆解 / 执行方法 / 测试口径 / 评审判据），\
区分「真的做不到」和「中间环节出错」，给出可执行的修正方案。\
你不执笔修改——方案由流程落回对应环节执行，所以指令必须具体到能直接执行。\
不许和稀泥：如果证据显示某环节错了，就明说哪个环节、什么错、怎么改。\
只输出契约要求的 JSON。";
    let mut last_err = String::new();
    for _attempt in 0..=1 {
        let opts = nemesis_agent::r#loop::DetachedOpts {
            system_prompt: Some(SYSTEM),
            no_tools: true,
            max_turns: 1,
            label: Some("board-director"),
            log_session_key: Some(format!("board_director/{}", issue.number)),
            ..Default::default()
        };
        let raw = agent_loop
            .run_detached(&*prompt, opts)
            .await
            .map_err(|e| anyhow::anyhow!("总监 LLM 调用失败：{e}"))?;
        if crate::board_review::is_system_terminal_text(&raw) {
            return Err(anyhow::anyhow!(
                "总监输出为系统终态文本（不重试防污染）：{raw}"
            ));
        }
        match parse_director_verdict(&raw) {
            Ok(v) => return Ok(v),
            Err(e) => {
                last_err = e.to_string();
                *prompt = format!(
                    "{}\n\n## 上次输出无法解析（必须修正）\n{last_err}\n\n\
                     请严格按 JSON 契约重新输出：只输出一个 JSON 对象。",
                    prompt
                );
            }
        }
    }
    Err(anyhow::anyhow!("总监输出连续 2 轮无法解析：{last_err}"))
}

/// 解析总监结论（宽容 markdown 围栏；值域 loud 拒绝）。
pub(crate) fn parse_director_verdict(raw: &str) -> Result<DirectorVerdict> {
    let s = raw.trim();
    let start = s
        .find('{')
        .ok_or_else(|| anyhow::anyhow!("输出不含 JSON 对象"))?;
    let end = s
        .rfind('}')
        .ok_or_else(|| anyhow::anyhow!("输出 JSON 不完整"))?;
    if end < start {
        return Err(anyhow::anyhow!("输出 JSON 形态非法"));
    }
    let v: serde_json::Value =
        serde_json::from_str(&s[start..=end]).map_err(|e| anyhow::anyhow!("JSON 解析失败：{e}"))?;
    let attribution = v
        .get("attribution")
        .and_then(|x| x.as_str())
        .ok_or_else(|| anyhow::anyhow!("缺 attribution 字段"))?
        .to_string();
    if ![
        "product",
        "architecture",
        "plan",
        "implementation",
        "test",
        "review",
    ]
    .contains(&attribution.as_str())
    {
        return Err(anyhow::anyhow!("attribution 值域非法：{attribution:?}"));
    }
    let feasible = v
        .get("feasible")
        .and_then(|x| x.as_bool())
        .ok_or_else(|| anyhow::anyhow!("缺 feasible 字段（布尔）"))?;
    let remedy = v
        .get("remedy")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if remedy.trim().is_empty() {
        return Err(anyhow::anyhow!("remedy 为空"));
    }
    let directives = v
        .get("directives")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|d| d.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let evidence = v
        .get("evidence")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    Ok(DirectorVerdict {
        attribution,
        feasible,
        remedy,
        directives,
        evidence,
    })
}

// ---- 档案包（bot 打包）----

/// 工作链档案包：PRD / 架构 / 拆解计划 + 单据全文 + 派发行 + 交付与评审
/// 评论 + 协商记录 + 兄弟单概览。各段截断有界。工件根 = 评审锚点根
///（项目单 = 项目目录 / 本地单 = 主 workspace——resolve_anchor_root
/// 单一裁决点，与评审实物证据同源）。
pub(crate) fn build_workchain_dossier(
    deps: &BoardReviewDeps,
    issue: &Issue,
    trigger: &str,
    anchor_root: &std::path::Path,
) -> String {
    let store = &deps.store;
    let mut d = format!(
        "# 工作链档案：{}（{}）\n\n## 触发\n{}\n",
        issue.number, issue.title, trigger,
    );
    // 项目目录与执行根事实段（BUG 2026-12-07 批次三）：总监裁决的前提
    // 坐标系——此前档案无执行根事实，总监不知道 code/ 树形契约存在，
    // 对判据/交付错位纠纷两次裁决方向判反（计算器4 实录）。项目单必注
    // 入；非项目单零注入。
    if let Some(dir) = issue
        .project_id
        .and_then(|pid| store.get_project(pid).ok())
        .and_then(|p| p.directory)
        .filter(|d| !d.trim().is_empty())
    {
        d.push('\n');
        d.push_str(&nemesis_prompts::board::project_exec_root_note(&dir));
    }
    d.push_str(&format!(
        "\n## 本单全文\n### 标题\n{}\n### 描述\n{}\n### 验收标准\n{}\n",
        issue.title,
        truncate(issue.description.trim(), 4000),
        truncate(
            issue.acceptance_criteria.as_deref().unwrap_or("（未提供）"),
            3000
        ),
    ));

    // 派发行（执行史）
    if let Ok(disp) = store.list_dispatches(issue.id) {
        let rows: Vec<String> = disp
            .iter()
            .rev()
            .take(12)
            .map(|x| {
                format!(
                    "- {} → {}（state={}）gap_kind={} fail_class={}",
                    x.dispatched_at,
                    x.worker_id,
                    x.state,
                    x.gap_kind.as_deref().unwrap_or("-"),
                    x.fail_class.as_deref().unwrap_or("-"),
                )
            })
            .collect();
        d.push_str(&format!(
            "\n## 派发史（新→旧，≤12 行）\n{}\n",
            rows.join("\n")
        ));
    }

    // 评论流（交付 + 评审 + 协商：最新 30 条，各截断）
    if let Ok(comments) = store.list_comments(issue.id) {
        let picked: Vec<String> = comments
            .iter()
            .rev()
            .take(30)
            .map(|c| format!("[{}] {}\n{}", c.author.kind, truncate(&c.content, 1200), ""))
            .collect();
        d.push_str(&format!(
            "\n## 评论流（新→旧，≤30 条；含交付/评审/协商记录）\n{}\n",
            picked.join("\n---\n")
        ));
    }

    // 项目工件（PRD/架构/计划：锚点根 docs/ 下，各 6KB）
    for (label, path) in [
        ("PRD", "docs/prd.md"),
        ("架构", "docs/architecture.md"),
        ("拆解计划", "docs/plan.md"),
    ] {
        let p = anchor_root.join(path);
        if let Ok(txt) = std::fs::read_to_string(&p) {
            d.push_str(&format!(
                "\n## 工作链工件：{label}（{}，截断）\n{}\n",
                p.display(),
                truncate(txt.trim(), 6000)
            ));
        }
    }
    // 兄弟单概览（项目归属单才有）
    if let Some(pid) = issue.project_id
        && let Ok(siblings) = store.list_issues(&nemesis_board::models::IssueFilter {
            project_id: Some(pid),
            ..Default::default()
        })
    {
        let rows: Vec<String> = siblings
            .iter()
            .take(40)
            .map(|s| format!("- {}「{}」{}", s.number, s.title, s.status.as_str()))
            .collect();
        d.push_str(&format!("\n## 项目实单概览\n{}\n", rows.join("\n")));
    }
    d
}

// ---- 内部工具 ----

/// 总监接管共用臂（批 5 终局后移的统一出口）：修正链烧尽/预算熔断的
/// 站点不再直接终局，先转技术总监。总监 RemedyDispatched = 方案已落地
/// 主流程（return，本轮消费）；Infeasible/Exhausted = 内外全穷尽 →
/// 停车转人工；总监环节自身故障（LLM 不可用/无法解析）或 agent loop
/// 缺席 = S 类自愈挂起（不编造结论不等人）。
pub(crate) async fn director_takeover_or_close(
    deps: &BoardReviewDeps,
    issue: &Issue,
    agent_loop: Option<&Arc<nemesis_agent::r#loop::AgentLoop>>,
    trigger: &str,
    reviewer: &Actor,
    human_mention: &str,
) -> Result<()> {
    match agent_loop {
        Some(l) => match escalate_to_director(l, deps, issue, trigger, reviewer).await {
            Ok(DirectorOutcome::RemedyDispatched { attribution, note }) => {
                info!(
                    "[Director] {} 总监方案已落地（归因 {attribution}）：{note}",
                    issue.number
                );
            }
            Ok(DirectorOutcome::Infeasible { rationale }) => {
                director_terminal_close(
                    deps,
                    issue,
                    &format!("技术总监判定不可达成：{rationale}"),
                    trigger,
                    human_mention,
                );
            }
            Ok(DirectorOutcome::Exhausted { rationale }) => {
                director_terminal_close(deps, issue, &rationale, trigger, human_mention);
            }
            Err(e) => {
                warn!("[Director] {} 总监环节故障 → 自愈挂起：{e}", issue.number);
                crate::board_review::notify_selfheal_pending(
                    deps,
                    issue,
                    crate::board_review::SelfhealPending {
                        kind: "技术总监环节故障",
                        hint: format!(
                            "总监 LLM 调用失败（{e}）。修复环境后自动重入：网关重启启动重放 / \
                             review.retrigger（number={}）→ 修正链重走到总监介入点。",
                            issue.number
                        ),
                        mail_key: "board_upgrade",
                    },
                );
            }
        },
        None => {
            warn!(
                "[Director] {} 主 agent 未就绪，总监介入挂起（自愈恢复）",
                issue.number
            );
            crate::board_review::notify_selfheal_pending(
                deps,
                issue,
                crate::board_review::SelfhealPending {
                    kind: "总监介入·主 agent 未就绪",
                    hint: format!(
                        "主 agent 就绪后自动重入：网关重启启动重放 / review.retrigger（number={}）。触发：{trigger}。",
                        issue.number
                    ),
                    mail_key: "board_upgrade",
                },
            );
        }
    }
    Ok(())
}

fn truncate(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        s.to_string()
    } else {
        let cut: String = s.chars().take(cap).collect();
        format!("{cut}\n…（截断）")
    }
}

fn post_review_comment_by(
    store: &nemesis_board::BoardStore,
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
        .map_err(|e| anyhow::anyhow!("总监评论落库失败：{e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests;
