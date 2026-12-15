//! 技术总监（外部强制介入机制，非角色）——技术总监机制计划批 4。
//!
//! **触发者 = 内部流程，不是用户**：修正链穷尽（返工 → 换人 → 协商 →
//! 上溯产品全走完仍不收口）或预算熔断（修正链中断）时，内部流程自动
//! 调用本模块，不可跳过。职责 = 审视整条工作链（PRD → 架构 → 拆解 →
//! 交付 → 评审 → 协商全档案），归因到环节、判定可达性、给出修正方案。
//!
//! **只诊断不执笔**（用户拍板 ③）：方案落地全走主流程既有通道——
//! product → 产品修订单 / architecture → 修订单 / plan → 停车落牌（自动
//! 重排环节已停用，重拆解是人工动作——NB-31 隐形根修：此前返回注记被
//! 包成 RemedyDispatched「不落档案不落牌」，单据零人工信号隐形）/
//! implementation → 返工重派（附总监澄清）/ test·review → 澄清 + 复评；
//! 判「真做不到」或预算烧尽 → 停车转人工（单子停「验收中」，等人工
//! 裁决：改方向 / 终止 / 复评）。
//!
//! 裁决者前置（停车出口接总监修复计划批 1，2026-12-09）：绝境停车臂的
//! 共用前置入口 adjudicate_or_park——先总监后人工（递进梯子：程序化
//! 裁决 → 技术总监 → 人工）；RemedyDispatched 不落档案续转，
//! Infeasible/Exhausted 按调用方 ArmSpec 落档案亮人工牌，环节故障 / loop
//! 缺席走 S 类自愈挂起（不落档案）。返工指令三要素质量闸见
//! parse_director_verdict（诊断证据 + 解决方案 + 验收判据，缺一拒收重出）。
//!
//! 数据流铁律：bot 打包档案（不托付 LLM 找数据），LLM 只产出结论
//! schema；落地由 bot 路由。V1 执行体 = 主模型 + 专属提示词单次深审
//! （档案包含全部命令输出与证据；受控执行面留 V2 接线，档案包契约
//! 不变）。外部 CLI 委派臂：config 默认关，初期不做（接线点 = 本模块
//! `run_director_llm`，未来接入零改流程）。

use crate::board::review::BoardReviewDeps;
use anyhow::Result;
use nemesis_board::models::{CommentType, Issue, IssueStatus, NewComment};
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
    /// 剩余修正动作是人工动作、自动化无通道（plan 归因：重拆解）——
    /// 与穷尽/不可达同级，裁决者落停车档案亮人工牌。**不是**
    /// RemedyDispatched：「流程已续转」对人工动作是谎言（NB-31 实录：
    /// 总监裁决归因 plan 后单据零人工信号隐形停 in_review 7+ 小时）。
    ManualRemedy { note: String },
}

/// 总监结论 schema（LLM 产出的结构化数据）。
#[derive(Debug, Clone)]
pub(crate) struct DirectorVerdict {
    pub attribution: String,
    pub feasible: bool,
    pub remedy: String,
    pub directives: Vec<String>,
    pub evidence: String,
    /// 验收判据（三要素质量闸 2026-12-09）：复评时逐条可核的「怎么算
    /// 修好了」——feasible 裁决必填（闸见 parse_director_verdict），随
    /// 返工 / 复评指令下发，验收链按既有锚点 / AC 闸核验。
    pub acceptance: String,
}

/// 总监轮次账本住 [`nemesis_board::transient_retry`]。清零归属（BUG
/// 2026-12-12 拆分后）：① [`director_terminal_close`] 穷尽收口单点（下方
/// ：289 处置零）；② 人工真正接手终态点的全量漏斗
/// [`nemesis_board::clear_issue_ledgers`]（真停车 / ⛔ 转人工 / 收货 /
/// web 手动重派）；③ **绝不**在总监前置裁决臂进臂清账里清（全量漏斗会
/// 把介入预算每轮归零 → 无限介入；那些时刻走
/// [`nemesis_board::clear_failure_ledgers`]）。本文件只留薄封装。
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
    let anchor_root = crate::board::review::resolve_anchor_root(deps).to_path_buf();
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
{DIRECTOR_OUTPUT_CONTRACT}"
    );
    let verdict = run_director_llm(agent_loop, &mut prompt, issue, &review_chain_profile()).await?;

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
    let acceptance_line = if verdict.acceptance.trim().is_empty() {
        "（无——判定不可达成，无返工发生）".to_string()
    } else {
        verdict.acceptance.clone()
    };
    let verdict_note = format!(
        "🎩 技术总监裁决（第 {this_round} 轮）：归因 **{}**；{}；方案：{}\n\n依据：{}\n指令：{}\n验收判据：{}",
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
        },
        acceptance_line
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

    // ---- 终态单方案落地结构性不可用 → 诚实穷尽（BUG 2026-12-12 同批）----
    // 修订单/产品通道第一步 = 源单 Blocked 挂起转移，done/cancelled 终态
    // 转移非法（state_machine 恒 false）；项目收口等裁决臂的载体单常是
    // 已 done 父单——若放行会在 dispatch 半路 Err → 上层误报 S 类自愈
    // （那是总监环节自身故障语义：LLM 不可用/解析失败），档案/停车牌
    // 永不落。裁决与指令已随上方裁决评论落板，自动化选项已尽 → 按
    // Exhausted 走 director_terminal_close（带调用方 arm 停车档案亮人工
    // 牌），且不创建挂不上源单的浮动修订单。
    if matches!(issue.status, IssueStatus::Done | IssueStatus::Cancelled) {
        return Ok(DirectorOutcome::Exhausted {
            rationale: format!(
                "总监方案在本单终态（{}）无法自动落地（修订单通道需挂起源单）——裁决与指令已落评论，请人工按总监指令处置。",
                issue.status.as_str()
            ),
        });
    }

    // ---- 落地映射（全走主流程既有通道）----
    // plan 归因提前分岔：重拆解是人工动作，自动化无通道（自动重排环节
    // 已停用）——不走 RemedyDispatched（「流程已续转不落牌」对人工动作
    // 是谎言），上抛 ManualRemedy 由裁决者落停车档案亮人工牌。
    if verdict.attribution == "plan" {
        return Ok(DirectorOutcome::ManualRemedy {
            note: format!(
                "总监归因 plan：自动重排环节已停用，重拆解是人工动作——按总监指令重拆解后复评/重派。指令：{}",
                truncate(&verdict.remedy, 300)
            ),
        });
    }
    let route = dispatch_director_remedy(deps, issue, &verdict, reviewer)?;
    Ok(DirectorOutcome::RemedyDispatched {
        attribution: verdict.attribution.clone(),
        note: route,
    })
}

/// 总监方案 → 主流程路由。返回落点描述（审计/评论用）。
/// plan 归因不会到达本函数——`escalate_to_director` 已提前分岔为
/// `DirectorOutcome::ManualRemedy`（重拆解是人工动作，落牌不续转）。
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
                "技术总监归因 product：{}\n\n依据：{}\n验收判据：{}",
                verdict.remedy, verdict.evidence, verdict.acceptance
            );
            let order = crate::board::review::amendment::create_product_escalation_order(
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
                        "技术总监归因 architecture：{}（指令：{}；验收判据：{}）",
                        verdict.remedy,
                        verdict.directives.join("；"),
                        verdict.acceptance
                    ),
                    200,
                ),
            };
            let order = crate::board::review::amendment::accept_and_create_amendment_order(
                deps, issue, &block,
            )
            .map_err(|e| anyhow::anyhow!(e))?;
            Ok(format!("架构修订单 {order} 已建并派发"))
        }
        // plan → 不会到达（escalate_to_director 提前分岔 ManualRemedy）；
        // 防御性兜底：真到达 = 按人工动作语义走停车（不静默续转）。
        "plan" => Ok(
            "总监归因 plan：自动重排环节已停用——总监指令已落评论，请人工按指令重拆解后复评/重派"
                .to_string(),
        ),
        // test / review → 澄清 + 复评（AC/评审判据修订指令随评论下发）
        "test" | "review" => {
            let note = format!(
                "🎩 总监指令（{} 归因）：{}\n\n{}\n\n依据：{}\n验收判据：{}",
                verdict.attribution,
                verdict.remedy,
                verdict
                    .directives
                    .iter()
                    .map(|d| format!("- {d}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                truncate(&verdict.evidence, 600),
                verdict.acceptance
            );
            post_review_comment_by(&deps.store, issue.id, reviewer, &note)?;
            // 复评触发结果如实并入落点注记（BUG-20261217-009）：retrigger
            // 前置闸只放行 in_review 载体单——父单/项目收口裁决臂的载体单
            // 非该状态时 Err；旧形态 `let _ =` 吞错 + 注记谎称「已触发复评」
            //（看板/人工被骗，复评实际没发生）。总监环节自身无故障（LLM 已
            // 裁决、澄清已落板），不返 Err 走 S 类自愈——那会重入整条总监
            // 臂烧介入预算 + 重复介入评论；失败事实并入注记，等评审触发器
            // 周期重入后按澄清复评。
            let retriggered = nemesis_web::handlers::board::retrigger_issue_review(
                &deps.store,
                issue.clone(),
                reviewer.clone(),
            );
            match retriggered {
                Ok(_) => Ok("澄清评论已落并触发复评".to_string()),
                Err(e) => {
                    warn!(
                        "[Director] {} 复评触发未生效（{e}）——澄清已落，等评审触发器周期重入",
                        issue.number
                    );
                    Ok(format!(
                        "澄清评论已落；复评触发未生效（{e}）——等评审触发器周期重入后按澄清复评"
                    ))
                }
            }
        }
        // implementation → 返工重派（总监澄清随差距评论下发，由调用方
        // 的常规重派波带走——返回注记即可，重派臂消费本评论文本）
        _ => {
            let note = format!(
                "🎩 总监指令（实现归因）：{}\n\n{}\n\n依据：{}\n验收判据：{}",
                verdict.remedy,
                verdict
                    .directives
                    .iter()
                    .map(|d| format!("- {d}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                truncate(&verdict.evidence, 600),
                verdict.acceptance
            );
            post_review_comment_by(&deps.store, issue.id, reviewer, &note)?;
            Ok("总监澄清已落（随返工重派下发）".to_string())
        }
    }
}

/// 总监穷尽停车（Infeasible / Exhausted 共用；内外全穷尽的如实记账）：
/// 单子停「验收中」转人工（流程恢复）——落停车档案与 ⛔ 评论，等人工
/// 裁决（改方向 / 终止 / 复评），不终局取消。`arm` = 调用方带来的本臂
/// 停车语境（停车出口接总监修复计划批 1）：Some 时档案沿用原臂现场
/// （stop_kind / suggested_action / resume_entry / environment / attempted
/// 保原臂语义，总监介入记录追加 attempted 末尾，hint = 总监结论 + 原臂
/// 现场双段）；None = 内置 director_exhausted 档案（修正链烧尽型站点
/// ——总监现场即原臂现场）。返回人可读停车档案注记尾巴（调用方评论
/// 拼接用）。
pub(crate) fn director_terminal_close(
    deps: &BoardReviewDeps,
    issue: &Issue,
    reason: &str,
    trigger: &str,
    human_mention: &str,
    arm: Option<nemesis_board::handoff::HandoffSpec>,
) -> String {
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
    let mut spec = nemesis_board::handoff::HandoffSpec {
        stop_kind: "director_exhausted",
        suggested_action: "manual_check",
        hint: format!(
            "内部修正链（返工→换人→协商→架构修订→产品修订）与外部技术总监全部穷尽后仍无法收口。触发：{trigger}。{reason}\n\n此时需要人裁决：项目改方向，或终止本单。"
        ),
        resume_entry: "issue.dispatch（修订后重派）/ review.retrigger（number=NB-x）复评".into(),
        environment: super::last_dispatch_env(&dispatches),
        attempted: Vec::new(),
    };
    // 调用方本臂停车语境（停车出口接总监修复计划批 1）：Some = 沿用原臂
    // 现场（stop_kind / 续做入口 / 环境 / 已试动作保原臂语义），hint 双段
    // （总监结论 + 原臂现场）；None = 内置 director_exhausted 档案。总监
    // 介入记录两态都追加 attempted 末尾——人工牌既知道卡在哪、也知道总监
    // 试过什么。
    if let Some(a) = arm {
        spec.stop_kind = a.stop_kind;
        spec.suggested_action = a.suggested_action;
        spec.resume_entry = a.resume_entry;
        spec.environment = a.environment;
        spec.hint = format!(
            "{reason}\n\n[总监穷尽·原臂现场] {}\n\n此时需要人裁决：项目改方向，或终止本单。",
            a.hint
        );
        spec.attempted = a.attempted;
    }
    spec.attempted.push(serde_json::json!({
        "action": "director",
        "result": format!(
            "技术总监介入预算 {DIRECTOR_MAX_ROUNDS} 轮已按方案去重规则用尽/判定不可达成"
        ),
    }));
    let handoff_note = super::park_with_handoff(deps, &issue.number, issue.id, spec);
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
    crate::mail::mail_notify::try_notify(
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
    handoff_note
}

/// 总监归因 plan 停车落牌（NB-31 隐形根修）：plan 修正 = 人工重拆解，
/// 自动化无通道（自动重排环节已停用）——剩余动作只有人工能做，与穷尽
/// /判不可达同级，必须落停车档案亮人工牌。此前 plan 臂返回 Ok(note) 被
/// 包成 RemedyDispatched（「流程已续转，不落档案不落牌」契约）→ 单据
/// 零人工信号（无触点 / 无 needs_user / 无停车档案），列表只见「评审中」
/// 三个字（NB-31 实录：总监裁决后隐形停 in_review 7+ 小时）。单据保持
/// in_review（流程恢复语义），落 director_plan 档案 + 🎩 评论 + 邮件 +
/// escalate_human 台账（评审重放台账守卫随之生效，防重发钩子再触）。
/// 注意与 [`director_terminal_close`] 分立：穷尽文案（「预算用尽/判定
/// 不可达成」）对 plan 归因是事实性谎言，attempted/hint/⛔ 措辞各按本相。
/// 返回人可读停车档案注记（调用方日志用）。
pub(crate) fn director_plan_park(
    deps: &BoardReviewDeps,
    issue: &Issue,
    note: &str,
    trigger: &str,
    human_mention: &str,
) -> String {
    // 总监轮次记忆清（人工接手重拆解，介入计数作废——同穷尽收口）。
    nemesis_board::director_rounds_set(
        &nemesis_board::director_key_for(&deps.home, issue.id),
        0,
        0,
    );
    let dispatches = deps.store.list_dispatches(issue.id).unwrap_or_default();
    let spec = nemesis_board::handoff::HandoffSpec {
        stop_kind: "director_plan",
        suggested_action: "manual_check",
        hint: format!(
            "技术总监裁决归因 plan：修正动作是人工重拆解，自动化已无可续转通道（自动重排环节已停用）。{note}\n\n此时需要人裁决：按总监指令重拆解后复评/重派，或终止本单。"
        ),
        resume_entry:
            "按总监指令重拆解后 review.retrigger（number=NB-x）复评 / issue.dispatch 修订后重派"
                .into(),
        environment: super::last_dispatch_env(&dispatches),
        attempted: Vec::new(),
    };
    let handoff_note = super::park_with_handoff(deps, &issue.number, issue.id, spec);
    let msg = format!(
        "{human_mention}🎩 技术总监裁决归因 plan：重拆解是人工动作，自动化已无可续转通道，已停止自动处理，请人工按总监指令重拆解后复评/重派（或终止本单）。{handoff_note}"
    );
    let _ = deps.store.add_comment(NewComment {
        issue_id: issue.id,
        author: Actor::system("board-review"),
        content: msg,
        parent_id: None,
        ctype: CommentType::Comment,
    });
    crate::mail::mail_notify::try_notify(
        "board_upgrade",
        "🎩 看板总监裁决归因 plan——停车待人工重拆解",
        &format!(
            "看板单 {} 总监裁决归因 plan（重拆解是人工动作），已停车转人工。\n\n触发：{trigger}\n{note}",
            issue.number
        ),
    );
    super::record_auto_decide(
        deps,
        issue.id,
        "escalate_human",
        "director_plan",
        serde_json::json!({
            "trigger": trigger,
            "note": note,
        }),
    );
    warn!(
        "[BoardReview] 单 {} 总监归因 plan（{trigger}）→ 停车待人工重拆解（保持 in_review）",
        issue.number
    );
    handoff_note
}

// ---- LLM 调用与解析 ----

/// 总监 LLM 调用画像（2026-12-10 doom 卡前置裁决计划 批2/批3 参数化）：
/// 评审链总监与 doom 总监共用同一条执行管线（run_detached 无工具单轮 +
/// 2 次原始尝试 + 三要素解析重出），只换 system 提示词 / 日志标签 /
/// 日志会话键前缀——管线单一真相源，画像随调用方注入。
pub(crate) struct DirectorLlmProfile {
    pub system: &'static str,
    pub label: &'static str,
    pub log_key_prefix: &'static str,
}

/// 评审链总监画像（现行行为逐字节保留）。
pub(crate) fn review_chain_profile() -> DirectorLlmProfile {
    DirectorLlmProfile {
        system: DIRECTOR_REVIEW_SYSTEM,
        label: "board-director",
        log_key_prefix: "board_director",
    }
}

const DIRECTOR_REVIEW_SYSTEM: &str = "你是技术总监：外部独立评估方，不在这条工作链的任何环节上，\
与团队无利害关系。你的职责是审视整条工作链找出问题真正所在——归因到具体环节\
（产品需求 / 架构设计 / 任务拆解 / 执行方法 / 测试口径 / 评审判据），\
区分「真的做不到」和「中间环节出错」，给出可执行的修正方案。\
你不执笔修改——方案由流程落回对应环节执行，所以指令必须具体到能直接执行。\
裁决必须三要素齐全：诊断证据（引用档案具体事实）、解决方案指令（具体到能执行）、\
验收判据（复评时逐条可核怎么算修好了）——缺任一会被流程拒收重出。\
不许和稀泥：如果证据显示某环节错了，就明说哪个环节、什么错、怎么改。\
只输出契约要求的 JSON。";

/// 总监结论输出契约（评审链与 doom 总监共用单一真相源，2026-12-10 批2
/// 抽取；字节即原 escalate_to_director prompt 契约段，解析端
/// parse_director_verdict 按此消费）。
pub(crate) const DIRECTOR_OUTPUT_CONTRACT: &str = "## 输出契约（严格 JSON，只输出一个 JSON 对象，不要输出任何其他文本）\n\
{\"attribution\": \"product\" | \"architecture\" | \"plan\" | \"implementation\" | \"test\" | \"review\", \
\"feasible\": true | false, \
\"remedy\": \"一句话方案（落回哪个环节、改什么）\", \
\"directives\": [\"可执行指令\", ...], \
\"evidence\": \"归因依据（引用档案中的具体事实）\", \
\"acceptance\": \"验收判据（复评时逐条可核：怎么算修好了）\"}\n\n\
三要素缺一将被拒收重出：诊断证据（evidence 引用档案具体事实）、解决方案\
（remedy+directives 具体到能执行）、验收判据（acceptance）——不许模糊打回\
（「再试一次」式指令 = 退化成重派按钮）。\n\
feasible=false 仅用于物理/需求层面确实无法达成的情况（技术上有路径就不许放弃）。";

pub(crate) async fn run_director_llm(
    agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>,
    prompt: &mut String,
    issue: &Issue,
    profile: &DirectorLlmProfile,
) -> Result<DirectorVerdict> {
    let mut last_err = String::new();
    for _attempt in 0..=1 {
        let opts = nemesis_agent::r#loop::DetachedOpts {
            system_prompt: Some(profile.system),
            no_tools: true,
            max_turns: 1,
            label: Some(profile.label),
            log_session_key: Some(format!("{}/{}", profile.log_key_prefix, issue.number)),
            ..Default::default()
        };
        let raw = agent_loop
            .run_detached(&*prompt, opts)
            .await
            .map_err(|e| anyhow::anyhow!("总监 LLM 调用失败：{e}"))?;
        if crate::board::review::is_system_terminal_text(&raw) {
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

/// 解析总监结论（宽容 markdown 围栏；值域 loud 拒绝；三要素质量闸——
/// 诊断证据恒必填，feasible 裁决另需解决方案指令 + 验收判据）。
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
    let directives: Vec<String> = v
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
    // 三要素质量闸（停车出口接总监修复计划批 1 骨架）：诊断证据恒必填；
    // feasible 裁决另需解决方案指令 + 验收判据——不许模糊打回（缺任一
    // 返工要素 = Err，走 run_director_llm 修正重出循环）。feasible=false
    // = 判不可达成、无返工发生，指令 / 判据豁免。
    if evidence.trim().is_empty() {
        return Err(anyhow::anyhow!(
            "缺诊断证据：evidence 为空——必须引用档案中的具体事实"
        ));
    }
    let acceptance = v
        .get("acceptance")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if feasible {
        if directives.is_empty() {
            return Err(anyhow::anyhow!(
                "缺解决方案指令：directives 为空——可达成裁决必须给出可执行指令（「再试一次」式模糊打回会被拒收）"
            ));
        }
        if acceptance.trim().is_empty() {
            return Err(anyhow::anyhow!(
                "缺验收判据：acceptance 为空——必须给出复评时逐条可核的「怎么算修好了」"
            ));
        }
    }
    Ok(DirectorVerdict {
        attribution,
        feasible,
        remedy,
        directives,
        evidence,
        acceptance,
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

/// 裁决者前置出口（停车出口接总监修复计划批 1）：adjudicate_or_park 的
/// 返回值——调用方据此决定续转（不停车）还是收尾（已停车 / 挂起）。
#[derive(Debug)]
pub(crate) enum AdjudicatedExit {
    /// 总监方案已落地主流程（产品 / 架构修订单已建、澄清已落、复评已触发）：
    /// 单据**不停车**，调用方终止本轮（总监路由已续转，结果走既有链）。
    RemedyDispatched { attribution: String, note: String },
    /// 总监穷尽 / 判不可达成——已按调用方 ArmSpec（缺省内置
    /// director_exhausted）落停车档案亮人工牌（档案 + 🎩 评论 + 邮件 +
    /// escalate_human 审计均由收口统一落，调用方无需重复）。
    Parked,
    /// 总监环节自身故障 / 主 agent 未就绪——S 类自愈挂起（三通道通知，
    /// **不落档案不落牌**：挂起不是决策，decision.rs S 类纪律）。恢复链路
    /// = 网关重启启动重放 / review.retrigger 自动重入。
    PendingSelfheal,
}

/// 绝境收口裁决者前置统一入口（停车出口接总监修复计划批 1）：A 组裁决类
/// 停车臂的共用前置——先总监后人工（递进梯子：程序化裁决 → 技术总监 →
/// 人工，人工只保留总监穷尽与用户主动两类入口）。`arm` = 调用方本臂停车
/// 语境（总监穷尽时按它落档案，保原臂 stop_kind / 续做入口 / 现场；None
/// = 内置 director_exhausted 档案）。RemedyDispatched = 流程续转**不落
/// 停车档案**；Infeasible / Exhausted / ManualRemedy（plan 归因——重拆解
/// 是人工动作，[`director_plan_park`] 落牌）= 落档案亮人工牌；总监环节
/// 故障 / loop 缺席 = S 类自愈挂起（不编造结论不落牌，自动重入）。
pub(crate) async fn adjudicate_or_park(
    deps: &BoardReviewDeps,
    issue: &Issue,
    agent_loop: Option<&Arc<nemesis_agent::r#loop::AgentLoop>>,
    trigger: &str,
    reviewer: &Actor,
    human_mention: &str,
    arm: Option<nemesis_board::handoff::HandoffSpec>,
) -> AdjudicatedExit {
    let selfheal = |kind: &'static str, hint: String| {
        warn!("[Director] {} {kind}", issue.number);
        crate::board::review::notify_selfheal_pending(
            deps,
            issue,
            crate::board::review::SelfhealPending {
                kind,
                hint,
                mail_key: "board_upgrade",
            },
        );
    };
    let Some(l) = agent_loop else {
        selfheal(
            "总监前置·主 agent 未就绪",
            format!(
                "主 agent 就绪后自动重入：网关重启启动重放 / review.retrigger（number={}）。触发：{trigger}。",
                issue.number
            ),
        );
        return AdjudicatedExit::PendingSelfheal;
    };
    match escalate_to_director(l, deps, issue, trigger, reviewer).await {
        Ok(DirectorOutcome::RemedyDispatched { attribution, note }) => {
            info!(
                "[Director] {} 总监方案已落地（归因 {attribution}）：{note}",
                issue.number
            );
            AdjudicatedExit::RemedyDispatched { attribution, note }
        }
        Ok(DirectorOutcome::Infeasible { rationale }) => {
            director_terminal_close(
                deps,
                issue,
                &format!("技术总监判定不可达成：{rationale}"),
                trigger,
                human_mention,
                arm,
            );
            AdjudicatedExit::Parked
        }
        Ok(DirectorOutcome::Exhausted { rationale }) => {
            director_terminal_close(deps, issue, &rationale, trigger, human_mention, arm);
            AdjudicatedExit::Parked
        }
        Ok(DirectorOutcome::ManualRemedy { note }) => {
            // plan 归因 = 剩余动作是人工重拆解：落牌不续转（NB-31 隐形
            // 根修——此前被包成 RemedyDispatched 单据零人工信号）。
            director_plan_park(deps, issue, &note, trigger, human_mention);
            AdjudicatedExit::Parked
        }
        Err(e) => {
            selfheal(
                "技术总监环节故障",
                format!(
                    "总监 LLM 调用失败（{e}）。修复环境后自动重入：网关重启启动重放 / \
                     review.retrigger（number={}）→ 本停车臂重走到总监介入点。",
                    issue.number
                ),
            );
            AdjudicatedExit::PendingSelfheal
        }
    }
}

/// 总监接管共用臂（批 5 终局后移的统一出口）：修正链烧尽/预算熔断的
/// 站点不再直接终局，先转技术总监。内部穷尽型站点无独立原臂停车语境
/// （修正链烧尽即总监现场），档案用内置 director_exhausted 形态——
/// 即 [`adjudicate_or_park`] 的 None-Arm 封装面。
pub(crate) async fn director_takeover_or_close(
    deps: &BoardReviewDeps,
    issue: &Issue,
    agent_loop: Option<&Arc<nemesis_agent::r#loop::AgentLoop>>,
    trigger: &str,
    reviewer: &Actor,
    human_mention: &str,
) -> Result<()> {
    let _ = adjudicate_or_park(
        deps,
        issue,
        agent_loop,
        trigger,
        reviewer,
        human_mention,
        None,
    )
    .await;
    Ok(())
}

pub(crate) fn truncate(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        s.to_string()
    } else {
        let cut: String = s.chars().take(cap).collect();
        format!("{cut}\n…（截断）")
    }
}

pub(crate) fn post_review_comment_by(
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
