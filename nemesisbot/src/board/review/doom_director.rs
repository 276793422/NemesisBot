//! doom 终级卡前置总监裁决（doom 卡接入技术总监前置裁决计划 批2/批3）。
//!
//! **射程边界（用户 2026-12-10 拍板）**：只装配在 A端主 gateway loop——
//! worker loop / 项目 loop / headless 不装（它们没有卡；集群 doom 停车本
//! 就回流 A端评审链的总监臂，2026-12-09 批5 已闭环）。带 board 任务锚的
//! 会话（`board_dispatch/{task_id}` 斜杠形态，本地自派发）走卡前两轮总监
//! 裁决；A端普通聊天（无锚）跳过总监直达卡（人在场直接答）。
//!
//! **降级链（fail-closed 方向，全部 = 落终级卡退回现状，计划 3.4）**：
//! - 无锚（session_key 非 board_dispatch 形态）/ dispatch 行缺席 /
//!   issue 查询失败 → Unavailable + WARN；
//! - moderator_loop 槽缺席（agent stop→start 重建窗口）/ estop 冻结 →
//!   Unavailable；
//! - 总监 LLM 输出烧完 2 次原始尝试 → 本轮烧掉（= Exhausted，计入
//!   「两轮预算」语义；两轮全烧 = 穷尽弹卡）；
//! - 判不可达成（feasible=false）/ 第 2 轮方案指纹与第 1 轮相同 →
//!   Exhausted。
//!
//! **指纹去重（无桥内存态）**：`doom:` 记录键
//! （[`nemesis_board::doom_key_for`]，与评审链总监键分命名空间互不挤占）
//! ——loop 侧传 `round`（TurnState per-turn 预算计数，0-based），round 0
//! 落档方案指纹、round 1 比对；agent loop 重建零影响，
//! [`nemesis_board::clear_issue_ledgers`] 漏斗齐清。
//!
//! **记账（盖 issue 锚，补 doom 缺口，计划 3.5）**：🎩 介入评论（LLM 前）、
//! 🎩 裁决评论、`record_auto_decide`（`director_dispatch` 派发即记 /
//! `escalate_human` 穷尽）——评审链同漏斗同口径，trigger_arm=`doom_loop`。
//! 卡结局（批准/停止）经 question 通道与 turn WAL 落账；任务最终结局经
//! 既有完成/失败链路落时间线——本模块的 escalate_human 行与后续结局行
//! 共同构成「总监救没救回来」的可查链。

use crate::board::review::BoardReviewDeps;
use nemesis_board::Actor;
use std::sync::Arc;
use tracing::warn;

/// doom 总监 hook 桥（装配面：post_agent board 块在权威闸内构造并经
/// `wire_doom_director_hook` 打进主 loop；无状态——Arc<BoardReviewDeps>
/// 之外零字段，指纹账在 nemesis_board 进程内表）。
pub(crate) struct DoomDirectorBridge {
    deps: Arc<BoardReviewDeps>,
}

impl DoomDirectorBridge {
    pub(crate) fn new(deps: Arc<BoardReviewDeps>) -> Self {
        Self { deps }
    }
}

#[async_trait::async_trait]
impl nemesis_agent::turn_guard::DoomDirectorHook for DoomDirectorBridge {
    async fn adjudicate(
        &self,
        sig: &str,
        count: u32,
        error_tail: Option<&str>,
        round: u32,
        context: &nemesis_agent::RequestContext,
    ) -> nemesis_agent::turn_guard::DoomDirectorVerdict {
        adjudicate_doom_loop(
            &self.deps,
            &context.session_key,
            sig,
            count,
            error_tail,
            round,
        )
        .await
    }
}

/// doom 总监裁决单一入口。返回值直接喂 loop 前置臂（Remedy = 指令注入续
/// 跑；Exhausted/Unavailable = 落终级卡）。
pub(crate) async fn adjudicate_doom_loop(
    deps: &BoardReviewDeps,
    session_key: &str,
    sig: &str,
    count: u32,
    error_tail: Option<&str>,
    round: u32,
) -> nemesis_agent::turn_guard::DoomDirectorVerdict {
    use nemesis_agent::turn_guard::DoomDirectorVerdict;

    // estop 让位（计划 3.4）：急停冻结一切前置——总监裁决也是 agent 活动。
    if deps.estop.is_engaged() {
        return DoomDirectorVerdict::Unavailable;
    }
    // 防御闸（loop 侧预算已挡；这里按同教义兜底）。
    if round >= nemesis_agent::turn_guard::DOOM_DIRECTOR_MAX_ROUNDS {
        return DoomDirectorVerdict::Exhausted;
    }
    // issue 锚解析（零新增真相源）：session_key = board_dispatch/{task_id}
    // → get_dispatch → DispatchRecord.issue_id → get_issue。
    let Some(issue) = resolve_doom_issue(&deps.store, session_key) else {
        warn!(
            "[DoomDirector] session {session_key} 无 board 任务锚（普通聊天或 dispatch 行缺席）——跳过总监直达卡"
        );
        return DoomDirectorVerdict::Unavailable;
    };
    // 总监 caller：主 loop 动态槽（agent 重建窗口缺席 = 诚实 Unavailable）。
    let Some(director_loop) = deps.moderator_loop.read().clone() else {
        warn!(
            "[DoomDirector] {} 总监 caller 缺席（agent loop 重建窗口）——跳过直达卡",
            issue.number
        );
        return DoomDirectorVerdict::Unavailable;
    };

    let this_round = round + 1;
    let key = nemesis_board::doom_key_for(&deps.home, issue.id);
    // round 0 = 本 turn 首次介入：清上 turn 残档开新对（记录键只随当前
    // 对话有效，跨 turn 的旧指纹不参与比对——loop 侧预算 per-turn 刷新，
    // 这里同生命周期对齐）。
    if round == 0 {
        nemesis_board::director_rounds_set(&key, 0, 0);
    }

    // 🎩 介入评论（LLM 前，评审链同口径——介入事实先行落板）。
    let _ = super::director::post_review_comment_by(
        &deps.store,
        issue.id,
        &doom_actor(),
        &format!(
            "🎩 doom 总监介入（第 {this_round}/{} 轮，触发：doom_loop）——执行现场同签名连败 {count} 次，审视卡点…",
            nemesis_agent::turn_guard::DOOM_DIRECTOR_MAX_ROUNDS
        ),
    );

    // ---- 档案包（复用工作链档案单一真相源）+ doom 执行现场段 ----
    let anchor_root = super::resolve_anchor_root(deps).to_path_buf();
    let mut prompt = super::director::build_workchain_dossier(
        deps,
        &issue,
        &format!(
            "doom_loop：agent 执行循环同签名连败 {count} 次（工具：{}）",
            doom_sig_tool(sig)
        ),
        &anchor_root,
    );
    prompt.push_str(&doom_scene_section(sig, count, error_tail, this_round));
    // 输出契约（与评审链总监同源常量——run_director_llm 不代拼，调用方拼）。
    prompt.push_str(super::director::DIRECTOR_OUTPUT_CONTRACT);

    // ---- LLM 裁决（共用管线，doom 画像）----
    let verdict = match super::director::run_director_llm(
        &director_loop,
        &mut prompt,
        &issue,
        &doom_profile(),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            // 解析烧完 = 本轮烧掉 → 穷尽落卡（计划 3.4：计入两轮预算语义）。
            warn!(
                "[DoomDirector] {} 总监输出连续无法解析：{e}——本轮烧掉，穷尽落卡",
                issue.number
            );
            doom_exhaust(
                deps,
                &issue,
                session_key,
                sig,
                count,
                &format!("总监输出连续无法解析：{e}"),
            );
            return DoomDirectorVerdict::Exhausted;
        }
    };

    // ---- 判真做不到 → 穷尽落卡 ----
    // 归因优先级：feasible=false 先于指纹去重——输出契约教 director 用
    // feasible=false 表达「只能给同一方案」（第 2 轮现场段注记），穷尽
    // 原因如实记「判不可达成」，不冒充「重复开方」（审计复盘读这行定性）。
    if !verdict.feasible {
        warn!("[DoomDirector] {} 判不可达成——穷尽落卡", issue.number);
        doom_exhaust(
            deps,
            &issue,
            session_key,
            sig,
            count,
            &format!(
                "技术总监判定不可达成：{}",
                super::director::truncate(&verdict.remedy, 300)
            ),
        );
        return DoomDirectorVerdict::Exhausted;
    }

    // ---- 指纹去重（round 1 比对 round 0 落档；同一方子不许开两次）----
    // 跨签名共键边界：doom.rounds 是 per-turn 共享预算——round 0 重置每
    // turn 至多发生一次（本 turn 首个裁决），第二个卡点签名只会落在
    // round 1，比对锚是首个签名的方案指纹。不同方案永不会假去重；同方案
    // （两签名同根因）时该方案本 turn 已派发过且已被执行失败证伪，穷尽
    // 落卡是正确升级而非误伤。
    let remedy_hash = nemesis_board::fnv1a64_of(&verdict.remedy);
    if round > 0 {
        let (_, last_hash) = nemesis_board::director_rounds_get(&key);
        if last_hash != 0 && remedy_hash == last_hash {
            warn!(
                "[DoomDirector] {} 第 {this_round} 轮方案与上轮相同——穷尽落卡",
                issue.number
            );
            doom_exhaust(
                deps,
                &issue,
                session_key,
                sig,
                count,
                &format!("总监第 {this_round} 轮方案与上轮相同（不许重复开同一方子）"),
            );
            return DoomDirectorVerdict::Exhausted;
        }
    }
    nemesis_board::director_rounds_set(&key, this_round, remedy_hash);

    // ---- 🎩 裁决评论（审计可见，评审链同口径）----
    let verdict_note = format!(
        "🎩 doom 总监裁决（第 {this_round} 轮）：归因 **{}**；可达成；方案：{}\n\n依据：{}\n指令：{}\n修好判据：{}\n\n（指令已注入执行 loop，重臂 {} 次尝试窗口；若窗口内同签名仍连败将再次裁决。）",
        verdict.attribution,
        verdict.remedy,
        super::director::truncate(&verdict.evidence, 600),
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
        verdict.acceptance,
        rearm_window_attempts(),
    );
    let _ = super::director::post_review_comment_by(
        &deps.store,
        issue.id,
        &doom_actor(),
        &verdict_note,
    );

    // ---- 派发即记（评审链 director_dispatch 同口径）----
    super::record_auto_decide(
        deps,
        issue.id,
        "director_dispatch",
        "doom_loop",
        serde_json::json!({
            "round": this_round,
            "trigger_arm": "doom_loop",
            "attribution": verdict.attribution,
            "note": format!("破局指令已注入执行 loop（签名重臂，{} 次尝试窗口）", rearm_window_attempts()),
            "session_key": session_key,
            "fail_count": count,
        }),
    );
    warn!(
        "[DoomDirector] {} 第 {this_round} 轮破局指令已注入（归因 {}）",
        issue.number, verdict.attribution
    );

    // 指令组装（三要素全带上——执行 loop 的模型读得到依据与判据）。
    let directive = format_doom_directive(&verdict);
    nemesis_agent::turn_guard::DoomDirectorVerdict::Remedy { directive }
}

/// issue 锚解析（批2 计划钦定链路，零新增真相源）：
/// `board_dispatch/{task_id}` → get_dispatch → DispatchRecord.issue_id →
/// get_issue。任何一环缺席 = None（无锚直达卡）。
fn resolve_doom_issue(
    store: &nemesis_board::BoardStore,
    session_key: &str,
) -> Option<nemesis_board::models::Issue> {
    let task_id = session_key.strip_prefix("board_dispatch/")?;
    let disp = store.get_dispatch(task_id).ok()??;
    store.get_issue(disp.issue_id).ok()
}

/// doom 总监 LLM 画像（与评审链总监同管线，换 system/标签/日志键前缀）。
fn doom_profile() -> super::director::DirectorLlmProfile {
    super::director::DirectorLlmProfile {
        system: DOOM_DIRECTOR_SYSTEM,
        label: "board-doom-director",
        log_key_prefix: "board_doom_director",
    }
}

const DOOM_DIRECTOR_SYSTEM: &str = "你是技术总监：A端看板任务执行现场的独立破局评估方。\
执行中的 agent 对同一操作（同工具+同错误）连续失败触发硬停，内部四级干预阶梯\
已走完。你的职责：读任务档案与执行现场，判断这个卡点**有没有可执行的破局指令**\
——换工具 / 换路径 / 改参数 / 先修环境 / 拆步骤绕行；指令将原样注入执行 loop \
续跑。指令必须具体到能直接执行，不许给「再试一次」式模糊指令（会被拒收重出）。\
如果档案显示卡点在执行层无解（需求自相矛盾 / 环境物理缺失 / 做的是错误的事\
——该退回上游环节），判 feasible=false。只输出契约要求的 JSON。";

/// doom 执行现场段（拼在工作链档案之后）：卡点签名 / 连败计数 / 本轮序号
/// / 错误摘录——总监读现场的材料。
fn doom_scene_section(sig: &str, count: u32, error_tail: Option<&str>, this_round: u32) -> String {
    let (tool, err_first) = split_sig(sig);
    let mut s = format!(
        "\n## doom 执行现场\n- 卡点签名：工具 `{tool}`，错误首行：`{err_first}`\n- 同签名累计失败：{count} 次（≥ {} = 硬停阈值；四级干预阶梯已走完）\n- 本轮为总监第 {this_round}/{} 轮\n- 末次失败错误摘录（≤ {} 字符）：\n{}\n",
        nemesis_agent::turn_guard::ALTERNATING_LOOP_HARD_STOP,
        nemesis_agent::turn_guard::DOOM_DIRECTOR_MAX_ROUNDS,
        nemesis_agent::turn_guard::DOOM_ERROR_TAIL_CAP,
        match error_tail {
            Some(t) => format!("```\n{}\n```", t.trim()),
            None => "（无——末次失败无错误文本）".to_string(),
        },
    );
    if this_round > 1 {
        s.push_str(
            "- 注：这是第 2 轮裁决——你第 1 轮的方案未能打破循环。若你对同一卡点只能给出相同方案，请判 feasible=false（相同方案会被指纹去重判穷尽）。\n",
        );
    }
    s
}

/// 重臂窗口次数（18→24 恰 6 次，批1 常量推导——提示词/评论里引用同源
/// 数值，不许散落魔数）。
fn rearm_window_attempts() -> u32 {
    nemesis_agent::turn_guard::ALTERNATING_LOOP_HARD_STOP
        - nemesis_agent::turn_guard::DOOM_REARM_TARGET
}

/// 破局指令组装（注入 loop 的正文）：方案 + 指令 + 判据三要素全带。
fn format_doom_directive(v: &super::director::DirectorVerdict) -> String {
    let mut d = format!("总监破局指令（归因 {}）：{}", v.attribution, v.remedy);
    if !v.directives.is_empty() {
        d.push_str("\n执行指令：");
        for x in &v.directives {
            d.push_str(&format!("\n- {x}"));
        }
    }
    if !v.acceptance.trim().is_empty() {
        d.push_str(&format!("\n修好判据：{}", v.acceptance));
    }
    d
}

/// 穷尽落卡记账（Exhausted 三臂共用：解析烧完 / 指纹同 / 判不可达成）——
/// 穷尽评论盖 issue 锚 + escalate_human 审计行（评审链 director_exhausted
/// 同口径）+ doom 记录键清档（下一 turn round 0 重开新对）。
fn doom_exhaust(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::models::Issue,
    session_key: &str,
    sig: &str,
    count: u32,
    reason: &str,
) {
    let msg = format!(
        "🎩 doom 总监穷尽：两轮裁决未能打破执行循环（同签名连败 {count} 次），转人工终级卡。\n\n依据：{reason}\n\n（终级卡弹于本单会话 {session_key}；批准/停止经 question 通道落账，任务最终结局经完成/失败链路落时间线——本行与其共同构成「总监救没救回来」的可查链。）"
    );
    let _ = deps.store.add_comment(nemesis_board::models::NewComment {
        issue_id: issue.id,
        author: doom_actor(),
        content: msg,
        parent_id: None,
        ctype: nemesis_board::models::CommentType::System,
    });
    super::record_auto_decide(
        deps,
        issue.id,
        "escalate_human",
        "director_exhausted",
        serde_json::json!({
            "trigger": "doom_loop",
            "reason": reason,
            "session_key": session_key,
            "sig_tool": doom_sig_tool(sig),
            "fail_count": count,
        }),
    );
    nemesis_board::director_rounds_set(&nemesis_board::doom_key_for(&deps.home, issue.id), 0, 0);
}

/// doom 链评论署名（评审链 system("board-review") 分名——时间线上两种
/// 总监介入一眼可分）。
fn doom_actor() -> Actor {
    Actor::system("board-doom-director")
}

/// 签名拆段：`(tool, 错误首行)` 的 `\x00` 键形态 → 人读两段（异常形态
/// 诚实整段回落）。
fn split_sig(sig: &str) -> (String, String) {
    match sig.split_once('\x00') {
        Some((t, e)) => (t.to_string(), e.to_string()),
        None => (sig.to_string(), String::new()),
    }
}

fn doom_sig_tool(sig: &str) -> String {
    split_sig(sig).0
}

#[cfg(test)]
mod tests;
