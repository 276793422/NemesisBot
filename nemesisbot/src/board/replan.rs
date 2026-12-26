//! 重规划器（replanner）编排层。
//!
//! 纯逻辑层（schema/解析/校验/渲染）在 `nemesis_board::replan`（与
//! planner/review 同构）；本模块负责 LLM 调用编排、触发点挂接与
//! autonomous 执行：
//!
//! - **触发点**（事件驱动四类，全部 fire-and-forget 起草）：
//!   ① 评审链重派无意义停车（fail_class 冻结 / 能力类 / 预算超限 /
//!      EscalateHuman——`board_review.rs` 四挂点）；
//!   ② 父单收口评审 FAIL 转人工（`review_parent_issue`）；
//!   ③ sweep 冻结类停车（`sweep_freeze_park`，unknown_side_effect 等）；
//!   ④ 子树全终态但 FINISH 谓词被未裁决 unknown 阻塞超时（sweep ticker
//!      周期体检兜底——终态后无事件可挂，[`sweep_unknown_block_candidates`]）。
//! - **建议 ≠ 授权**：assisted（默认）只落看板系统评论 @创建者审批；
//!   autonomous 过策略闸（动作数/取消在途/目标解析三闸，任一不过 =
//!   冻结 + 审计评论 + 站内通知——宁可停不可闯）后才执行。
//! - **执行单一真相源**：cancel 走 store 状态机 + `spawn_task_cancel` /
//!   `on_issue_settled`（级联阻塞/补派/父单联动同款）；modify 走
//!   `update_issue`；add 走 `confirm_plan`（依赖映射/发波/父单 sync 全
//!   复用）——不另搓第二套。
//!
//! LLM 调用形态与 `run_review_llm` 同构：裸提示词 detached（no_tools +
//! max_turns 1）、传输失败即时 Err 不重试、系统终态文本不重试防污染、
//! 解析失败回灌自纠 ≤2 次（共 3 轮）。

use std::sync::Arc;

use tracing::{info, warn};

use crate::board::review::{BoardReviewDeps, is_system_terminal_text};
// B1.5b ⑦ 接缝化：起草 in-flight 去重闸（REPLAN_INFLIGHT + guard + claim）
// 物理迁 nemesis-workflow-core plan_chain（裁定 ⑦ 入核心，零 cfg）——
// B2.4 起直连核心 import（不再经 handlers::board:: 再导出路径）。
use nemesis_workflow_core::plan_chain::claim_replan_inflight;

/// 策略闸拒绝的审计评论前缀（系统评论识别标记）：与建议评论同为
/// 「重规划在声」标记——人工评论其后出现即接管（去重闸放行下一轮）。
const BLOCKED_COMMENT_PREFIX: &str = "🛑 重规划建议被拒绝：";

/// 差距评论正文截取上限（证据材料里逐单差距引用的截断）。
const GAP_EXCERPT_BYTES: usize = 1200;
/// 根任务背景/验收标准截断。
const FIELD_EXCERPT_BYTES: usize = 2000;

/// 重规划审计评论作者。
fn replan_actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("board-replan")
}

fn op_label(op: Option<nemesis_board::replan::ReplanOp>) -> &'static str {
    match op {
        Some(nemesis_board::replan::ReplanOp::Cancel) => "取消",
        Some(nemesis_board::replan::ReplanOp::Modify) => "修改",
        Some(nemesis_board::replan::ReplanOp::Add) => "新增",
        None => "?",
    }
}

/// 建议评论在声状态（去重闸 + 版本号单一出处）。
struct ProposalState {
    /// 最新建议/拒绝类系统评论比最新人工评论新 = 建议仍在等人工表态
    /// （或已被闸拒绝待人工接管）→ 跳过起草。
    pending: bool,
    /// 下一个建议版本号 = 既有建议评论数 + 1。
    version: u64,
}

/// 剥离 assisted 建议评论的 @提及前缀：assisted 模式
/// 落盘形态是 `@<creator> {PROPOSAL_COMMENT_PREFIX}…`（mention 必须在
/// 开头才有提醒语义），识别处 `starts_with` 对其直接失配 → 去重闸永久
/// 失效 + 版本号恒 v1。只剥一次 `@<id> ` 形态，无前缀原样返回。
fn strip_assisted_mention(content: &str) -> &str {
    if let Some((_, rest)) = content.strip_prefix('@').and_then(|s| s.split_once(' ')) {
        return rest;
    }
    content
}

/// 扫描根单评论得出建议在声状态。两类识别标记：建议评论
///（`PROPOSAL_COMMENT_PREFIX`）与策略闸拒绝评论（[`BLOCKED_COMMENT_PREFIX`]），
/// 都是 system 评论（建议评论允许带 assisted @提及前缀，剥掉后比对）；
/// admin 评论（按插入序）出现即接管。
fn proposal_state(
    store: &nemesis_board::BoardStore,
    root_id: i64,
) -> Result<ProposalState, String> {
    let comments = store.list_comments(root_id)?;
    let mut last_replan: Option<i64> = None;
    let mut last_admin: Option<i64> = None;
    let mut proposal_count: u64 = 0;
    for c in &comments {
        let body = strip_assisted_mention(&c.content);
        let is_replan = c.ctype == nemesis_board::CommentType::System
            && (body.starts_with(nemesis_board::replan::PROPOSAL_COMMENT_PREFIX)
                || body.starts_with(BLOCKED_COMMENT_PREFIX));
        if is_replan {
            last_replan = Some(c.id);
            if body.starts_with(nemesis_board::replan::PROPOSAL_COMMENT_PREFIX) {
                proposal_count += 1;
            }
        }
        if c.author.kind == "admin" {
            last_admin = Some(c.id);
        }
    }
    let pending = match (last_replan, last_admin) {
        (Some(r), Some(a)) => r > a,
        (Some(_), None) => true,
        (None, _) => false,
    };
    Ok(ProposalState {
        pending,
        version: proposal_count + 1,
    })
}

// ---------- 起草 in-flight 去重----------
//
// B1.5b ⑦ 接缝化：去重闸本体（REPLAN_INFLIGHT 静态槽 + ReplanInflightGuard
// RAII + claim_replan_inflight）已迁 nemesis-web core_state（裁定 ⑦ 入
// 核心，零 cfg）。claim 在 root 解析后立刻占位（spawn 层只有
// trigger_issue_id 拿不到 root.id，必须放 draft 主体内），guard RAII
// 释放（`?` 早退路径覆盖）——消费点 `claim_replan_inflight` 按名导入
// 语义零变更。

/// 触发点④ 候选扫描（sweep ticker 周期体检）：非终态单满足「直接子单
/// 全终态 + 子单存在未裁决 unknown 批 + 最老批龄 ≥ timeout」→ 返回该单
/// id（起草路径内还有去重/开关/评审引擎闸，此处只做粗筛）。estop 生效中 /
/// timeout=0 恒空。
pub(crate) fn sweep_unknown_block_candidates(
    deps: &BoardReviewDeps,
    timeout_secs: u64,
) -> Vec<i64> {
    if timeout_secs == 0 || deps.estop.is_engaged() {
        return Vec::new();
    }
    let store = &deps.store;
    let issues = match store.list_issues(&nemesis_board::IssueFilter::default()) {
        Ok(v) => v,
        Err(e) => {
            warn!("[BoardReplan] 候选扫描 list_issues 失败：{e}");
            return Vec::new();
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut out = Vec::new();
    for issue in &issues {
        if issue.status.is_terminal() {
            continue;
        }
        let children = match store.list_children(issue.id) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if children.is_empty() {
            continue;
        }
        // 直接子单层全终态——在途子单有事件链兜底，不需要本扫描。
        if children.iter().any(|c| !c.status.is_terminal()) {
            continue;
        }
        let batches = nemesis_board::finish::pending_unknown_batches(store, &children);
        if batches.is_empty() {
            continue;
        }
        let oldest = batches
            .iter()
            .map(|b| b.oldest_created_at.max(0) as u64)
            .min()
            .unwrap_or(0);
        if oldest == 0 || now.saturating_sub(oldest) < timeout_secs {
            continue;
        }
        out.push(issue.id);
    }
    out
}

/// 证据材料：根任务 + 子单现状（失败分类/差距/未裁决 unknown/[TOUCH]）与
/// 资源冲突（同一 [TOUCH] 声明被多单重复声明）。`host_env_context` =
/// `# 宿主执行环境事实` 段（标准有效性闸批 1：改判据的 replan 与首拆
/// 同硬约束）；None = 零注入。
fn build_replan_user_prompt(
    root: &nemesis_board::Issue,
    children: &[nemesis_board::Issue],
    store: &nemesis_board::BoardStore,
    trigger_note: &str,
    host_env_context: Option<&str>,
) -> String {
    use nemesis_board::review::truncate_bytes;
    let mut p = String::new();
    p.push_str(&format!(
        "{} {}\n",
        nemesis_board::report::TASK_CARD_HEADER,
        root.number
    ));
    p.push_str(&format!("触发源：{trigger_note}\n"));
    p.push_str(&format!("标题：{}\n", root.title));
    p.push_str(&format!(
        "\n## 根任务背景\n{}\n",
        if root.description.trim().is_empty() {
            "（未提供）".to_string()
        } else {
            truncate_bytes(root.description.trim(), FIELD_EXCERPT_BYTES)
        }
    ));
    let ac = root
        .acceptance_criteria
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_bytes(s, FIELD_EXCERPT_BYTES))
        .unwrap_or_else(|| "（未提供）".to_string());
    p.push_str(&format!("\n## 根任务验收标准\n{ac}\n"));
    // 判据编写链执行根适配（BUG 2026-12-07 批次二）：项目单注入执行根
    // 事实段——replan 改判据时不再复刻「项目根目录」错误世界观（计算器4
    // 23 轮死结的直接成因之一：重规划改写 AC 后判据依旧与 worker 执行根
    // 错位）。非项目单 / 目录空 = 零注入字节（prompt 形态与历史一致）。
    if let Some(dir) = root
        .project_id
        .and_then(|pid| store.get_project(pid).ok())
        .and_then(|p| p.directory)
        .filter(|d| !d.trim().is_empty())
    {
        p.push('\n');
        p.push_str(&nemesis_prompts::board::project_exec_root_note(&dir));
    }
    // 宿主环境事实段（标准有效性闸批 1）：改判据的硬约束与首拆同源。
    if let Some(ctx) = host_env_context
        && !ctx.trim().is_empty()
    {
        p.push('\n');
        p.push_str(ctx);
    }

    p.push_str("\n## 子单现状\n");
    for c in children {
        p.push_str(&format!(
            "\n### {}「{}」— 状态 {}\n",
            c.number,
            c.title,
            c.status.as_str()
        ));
        let comments = store.list_comments(c.id).unwrap_or_default();
        let dispatches = store.list_dispatches(c.id).unwrap_or_default();
        if let Some(fc) = crate::board::review::resolve_latest_fail_class(&dispatches, &comments) {
            p.push_str(&format!("- 最近失败分类：{fc}\n"));
        }
        // 最新差距引用（评审 FAIL 评论的「## 差距」段取尾；`Split<&str>`
        // 非 DoubleEnded，取尾段用 rsplit 正向 first）。
        if let Some(gap) = comments
            .iter()
            .rev()
            .find(|cm| cm.content.contains("## 差距"))
            .and_then(|cm| {
                cm.content
                    .rsplit("## 差距")
                    .next()
                    .map(|s| s.trim().to_string())
            })
            .filter(|s| !s.is_empty())
        {
            p.push_str(&format!(
                "- 最新差距：{}\n",
                truncate_bytes(&gap, GAP_EXCERPT_BYTES)
            ));
        }
        // 未裁决 unknown 批次（触发点④素材）。
        for b in nemesis_board::finish::pending_unknown_batches(store, std::slice::from_ref(c)) {
            p.push_str(&format!("- 未裁决 unknown：{}\n", b.items.join("；")));
        }
        // [TOUCH] 资源声明。
        if let Some(ac) = c.acceptance_criteria.as_deref() {
            let touches = nemesis_board::planner::parse_touch_paths(ac);
            if !touches.is_empty() {
                p.push_str(&format!("- [TOUCH] 声明：{}\n", touches.join(", ")));
            }
        }
    }

    // [TOUCH] 冲突：同一声明出现在多个子单。
    let mut touch_owners: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for c in children {
        if let Some(ac) = c.acceptance_criteria.as_deref() {
            for t in nemesis_board::planner::parse_touch_paths(ac) {
                touch_owners.entry(t).or_default().push(c.number.clone());
            }
        }
    }
    let conflicts: Vec<String> = touch_owners
        .into_iter()
        .filter(|(_, owners)| owners.len() > 1)
        .map(|(path, owners)| format!("- {path}：{}", owners.join("、")))
        .collect();
    if !conflicts.is_empty() {
        p.push_str("\n## [TOUCH] 资源冲突（同一写资源被多单声明）\n");
        p.push_str(&conflicts.join("\n"));
        p.push('\n');
    }

    p.push_str(
        "\n请对照上述证据评估当前计划是否需要调整（保已验证工作、只增删/改证据必要的部分、\
         修依赖与 Touch、每项建议附证据引用），只输出 JSON 对象。",
    );
    p
}

/// 裸提示词 detached 重规划调用：首跑 + `parse_replan` 失败回灌重试 ≤2 次
/// （共 3 轮）。传输失败即时 Err 不重试；系统终态文本直接 Err 不重试防
/// 污染（与 `run_review_llm` 同款纪律）。
async fn run_replan_llm(
    agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>,
    prompt: &mut String,
    log_session_key: Option<&str>,
) -> Result<nemesis_board::replan::ReplanOutput, String> {
    let system_prompt = nemesis_board::replan::replan_system_prompt();
    let mut last_err = String::new();
    for _ in 0..=2 {
        let opts = nemesis_agent::r#loop::DetachedOpts {
            system_prompt: Some(system_prompt),
            no_tools: true,
            max_turns: 1,
            label: Some("board-replan"),
            // 看板项目会话化（2026-12-01 批次 2）：重规划轮报文随项目
            // 会话 home（物化兜底后落 home/llm/；无归属维持现状）。
            log_session_key: log_session_key.map(str::to_string),
            ..Default::default()
        };
        let raw = match agent_loop.run_detached(prompt, opts).await {
            Ok(raw) => raw,
            Err(e) => return Err(format!("LLM 调用失败：{e}")),
        };
        if is_system_terminal_text(&raw) {
            return Err(format!(
                "重规划输出为系统终态文本（非评审结论，不重试防污染）：{raw}"
            ));
        }
        match nemesis_board::replan::parse_replan(&raw) {
            Ok(out) => return Ok(out),
            Err(e) => {
                *prompt = nemesis_board::replan::build_replan_retry_prompt(&raw, &e);
                last_err = e.message;
            }
        }
    }
    Err(format!("重规划输出连续 3 轮无法解析：{last_err}"))
}

/// 触发点挂点（fire-and-forget 起草）：panic 看护 + 失败 warn（人工兜底
/// ——重规划是增强件，起草失败不阻塞主流程）。无活动 tokio runtime 的
/// 同步调用方（sweep_freeze_park 直调测试等）诚实跳过——spawn panic
/// 反而炸测试进程，宁可静默降级。
pub(crate) fn spawn_replan_draft(
    deps: BoardReviewDeps,
    trigger_issue_id: i64,
    trigger_source: &'static str,
) {
    if tokio::runtime::Handle::try_current().is_err() {
        warn!(
            "[BoardReplan] 无活动 runtime，跳过起草（issue {trigger_issue_id}，{trigger_source}）"
        );
        return;
    }
    let store = deps.store.clone();
    let node_id = deps.identity.node_id().to_string();
    crate::board::review::spawn_watched(
        store,
        node_id,
        Some(trigger_issue_id),
        "重规划起草",
        async move {
            match draft_replan_proposal(&deps, trigger_issue_id, trigger_source).await {
                Ok(_) => {} // 跳过/闭环结果已在 draft_replan_proposal 内记日志
                Err(e) => warn!(
                    "[BoardReplan] issue {trigger_issue_id} 起草失败（{trigger_source}）：{e}（人工兜底）"
                ),
            }
        },
    );
}

/// 起草一次重规划建议（触发点①②③④ 共用主体）。返回 `Ok(false)` =
/// 条件不满足跳过（开关关/estop/去重闸/无评审引擎），`Ok(true)` = 建议
/// 已落盘或自治链已闭环。
pub(crate) async fn draft_replan_proposal(
    deps: &BoardReviewDeps,
    trigger_issue_id: i64,
    trigger_source: &str,
) -> Result<bool, String> {
    // estop 不变量：急停生效中不做任何自治动作。
    if deps.estop.is_engaged() {
        info!("[BoardReplan] estop 生效中，跳过起草（issue {trigger_issue_id}）");
        return Ok(false);
    }
    // 开关与模式：board.replan.* + board.autonomy（fail-closed 读失败 =
    // 关 + assisted）。
    let flags = match crate::board::review::load_board_flags(&deps.home) {
        Ok(f) => f,
        Err(e) => {
            info!("[BoardReplan] 配置读取失败（视为关闭）：{e}");
            return Ok(false);
        }
    };
    if !flags.replan.enabled {
        return Ok(false);
    }
    let cfg = &flags.replan;
    let assisted = flags.autonomy != nemesis_config::BoardAutonomy::Autonomous;
    // 评审引擎（主 loop 后置装配桥）：未就绪诚实跳过。
    let Some(agent_loop) = deps.moderator_loop.read().clone() else {
        info!("[BoardReplan] 评审引擎未就绪，跳过起草（issue {trigger_issue_id}）");
        return Ok(false);
    };
    let store = &deps.store;
    let trigger = store.get_issue(trigger_issue_id)?;
    // 根 = 触发单的父单（子单触发）/ 触发单自身（父单触发）。
    let root = match trigger.parent_issue_id {
        Some(pid) => store.get_issue(pid)?,
        None => trigger.clone(),
    };
    // 去重闸：最新建议/拒绝类系统评论比最新人工评论新 = 建议仍在声，
    // 不重复起草（人工表态后自动放行下一轮）。
    // in-flight 去重：去重闸读的是评论表，而本任务
    // 的建议要等分钟级 LLM 起草完才落盘——窗口内并发触发（评审 FAIL 与
    // sweep ticker 同根单齐发）会双双读到 pending=false。同根单同时只放
    // 一个起草在飞，guard 在所有返回路径上 RAII 释放。
    let _inflight = match claim_replan_inflight(root.id) {
        Some(g) => g,
        None => {
            info!(
                "[BoardReplan] {} 起草已在飞（并发触发去重），跳过本次",
                root.number
            );
            return Ok(false);
        }
    };
    let state = proposal_state(store, root.id)?;
    if state.pending {
        info!(
            "[BoardReplan] {} 已有在声重规划建议（待人工表态），跳过起草",
            root.number
        );
        return Ok(false);
    }
    let version = state.version;
    let children = store.list_children(root.id)?;
    let trigger_note = format!("{trigger_source}（触发单 {}）", trigger.number);

    // ---- 起草 ----
    let mut prompt = build_replan_user_prompt(
        &root,
        &children,
        store,
        &trigger_note,
        crate::board::host_env::host_env_context(Some(&deps.home)).as_deref(),
    );
    // 看板项目会话化（批次 2）：重规划报文随项目会话 home。
    let output = run_replan_llm(
        &agent_loop,
        &mut prompt,
        crate::board::review::board_project_log_key(root.project_id).as_deref(),
    )
    .await?;

    // ---- 建议评论落盘（assisted/autonomous 共同面）----
    let proposal_comment = nemesis_board::replan::render_proposal_comment(
        version,
        &output.analysis,
        &output.actions,
        &trigger_note,
    );
    let mention = if root.creator.kind == "admin" && assisted {
        format!("@{} ", root.creator.id)
    } else {
        String::new()
    };
    let full_comment = if assisted {
        format!(
            "{mention}{proposal_comment}\n（assisted 模式：本建议仅为提案，请人工审阅后处置——\
             同意取消/修改可直接操作看板；同意新增可人工拆解，或切 autonomy=autonomous \
             后由系统执行。）"
        )
    } else {
        proposal_comment.clone()
    };
    store.add_comment(nemesis_board::NewComment {
        issue_id: root.id,
        author: replan_actor(),
        content: full_comment,
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    })?;
    crate::board::review::record_auto_decide(
        deps,
        root.id,
        "replan_propose",
        trigger_source,
        serde_json::json!({
            "version": version,
            "actions": output.actions.len(),
            "trigger_issue": trigger.number,
            "assisted": assisted,
        }),
    );
    info!(
        "[BoardReplan] {} 重规划建议 v{version} 已落盘（{} 动作，{trigger_source}，{}）",
        root.number,
        output.actions.len(),
        if assisted {
            "assisted 待审批"
        } else {
            "autonomous 执行中"
        }
    );

    if assisted {
        return Ok(true);
    }

    // ---- autonomous：策略闸（宁可停不可闯）+ 三段执行——主体提取在
    // autonomous_execute（LLM 无关，单测直驱覆盖执行链）。
    autonomous_execute(
        deps,
        &root,
        &children,
        &output,
        version,
        trigger_source,
        cfg,
    )?;
    Ok(true)
}

/// 零停车受限自动重规划动作过滤（纯函数，PLAN §三 4 铁律）：只保留对
/// **未开工子单（Backlog/Todo）**的 cancel/modify 以及 add 新增动作；
/// `Done`/`InProgress`/`InReview`/`Blocked`/`Cancelled` 一律不动（剔除），
/// 确保自动重规划不破坏已完成工作、不打断在途执行。
pub(crate) fn filter_safe_replan_actions(
    children: &[nemesis_board::Issue],
    output: &nemesis_board::replan::ReplanOutput,
) -> nemesis_board::replan::ReplanOutput {
    let safe_actions = output
        .actions
        .iter()
        .filter(|a| match a.op {
            Some(nemesis_board::replan::ReplanOp::Add) => true,
            Some(
                nemesis_board::replan::ReplanOp::Cancel | nemesis_board::replan::ReplanOp::Modify,
            ) => children
                .iter()
                .find(|c| c.number == a.number.trim())
                .is_some_and(|c| {
                    matches!(
                        c.status,
                        nemesis_board::IssueStatus::Backlog | nemesis_board::IssueStatus::Todo
                    )
                }),
            None => false,
        })
        .cloned()
        .collect();
    nemesis_board::replan::ReplanOutput {
        analysis: output.analysis.clone(),
        actions: safe_actions,
    }
}

/// 零停车升级行动链 `AutoReplan` 入口（批4）：前置就绪即 fire-and-forget
/// 起草并在受限安全集（仅未开工子单 + 新增）下自动应用，不受 assisted
/// 仅提案等待卡死；前置未就绪（estop / replan 关 / 无评审引擎 / 无 runtime）
/// 返回 `false`，由调用方按动作阶梯切下一动作。
///
/// 【已停用（流程恢复）】唯一调用方 = remediation 升级阶梯（评审环已
/// 全量回退为停车转人工，不再调用）——机制本体保留备查，勿删。
#[allow(dead_code)]
pub(crate) fn spawn_safe_auto_replan(
    deps: BoardReviewDeps,
    trigger_issue_id: i64,
    trigger_source: &'static str,
) -> bool {
    if deps.estop.is_engaged() {
        return false;
    }
    let flags = match crate::board::review::load_board_flags(&deps.home) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if !flags.replan.enabled {
        return false;
    }
    if deps.moderator_loop.read().is_none() {
        return false;
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return false;
    }
    let store = deps.store.clone();
    let node_id = deps.identity.node_id().to_string();
    crate::board::review::spawn_watched(
        store,
        node_id,
        Some(trigger_issue_id),
        "零停车受限重规划",
        async move {
            match draft_safe_auto_replan(&deps, trigger_issue_id, trigger_source).await {
                Ok(_) => {}
                Err(e) => warn!(
                    "[BoardReplan] issue {trigger_issue_id} 零停车自动重规划失败（{trigger_source}）：{e}"
                ),
            }
        },
    );
    true
}

/// 零停车受限重规划执行体（bypass assisted pending 阻塞、保 in-flight 去重、
/// 过滤受限安全动作子集后走 `autonomous_execute` 单一执行真相源）。
async fn draft_safe_auto_replan(
    deps: &BoardReviewDeps,
    trigger_issue_id: i64,
    trigger_source: &str,
) -> Result<bool, String> {
    if deps.estop.is_engaged() {
        return Ok(false);
    }
    let flags = crate::board::review::load_board_flags(&deps.home)?;
    if !flags.replan.enabled {
        return Ok(false);
    }
    let Some(agent_loop) = deps.moderator_loop.read().clone() else {
        return Ok(false);
    };
    let store = &deps.store;
    let trigger = store.get_issue(trigger_issue_id)?;
    let root = match trigger.parent_issue_id {
        Some(pid) => store.get_issue(pid)?,
        None => trigger.clone(),
    };
    let _inflight = match claim_replan_inflight(root.id) {
        Some(g) => g,
        None => {
            info!(
                "[BoardReplan] {} 零停车重规划已在飞（去重），跳过",
                root.number
            );
            return Ok(false);
        }
    };
    let version = proposal_state(store, root.id)?.version;
    let children = store.list_children(root.id)?;
    let trigger_note = format!(
        "{trigger_source}（触发单 {}，受限自动重规划）",
        trigger.number
    );
    let mut prompt = build_replan_user_prompt(
        &root,
        &children,
        store,
        &trigger_note,
        crate::board::host_env::host_env_context(Some(&deps.home)).as_deref(),
    );
    let raw_output = run_replan_llm(
        &agent_loop,
        &mut prompt,
        crate::board::review::board_project_log_key(root.project_id).as_deref(),
    )
    .await?;
    let safe_output = filter_safe_replan_actions(&children, &raw_output);
    let proposal_comment = nemesis_board::replan::render_proposal_comment(
        version,
        &safe_output.analysis,
        &safe_output.actions,
        &trigger_note,
    );
    store.add_comment(nemesis_board::NewComment {
        issue_id: root.id,
        author: replan_actor(),
        content: format!(
            "{proposal_comment}\n（零停车受限自动重规划：已自动过滤终态与在途子单，仅对未开工子单与新增项应用）"
        ),
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    })?;
    crate::board::review::record_auto_decide(
        deps,
        root.id,
        "replan_auto_safe",
        trigger_source,
        serde_json::json!({
            "version": version,
            "raw_actions": raw_output.actions.len(),
            "safe_actions": safe_output.actions.len(),
            "trigger_issue": trigger.number,
        }),
    );
    if safe_output.actions.is_empty() {
        info!(
            "[BoardReplan] {} 零停车受限重规划 v{version} 过滤后无安全可执行动作（raw={}）",
            root.number,
            raw_output.actions.len()
        );
        return Ok(true);
    }
    // 处置链重设计批 2（缺陷⑨，D3 拍板）：不再强开 allow_cancel_active
    // ——自动重规划只能 add/modify（safe 臂 modify 限未开工，已由
    // filter_safe_replan_actions 剔除）；取消动作一律回灌策略闸（缺省
    // allow_cancel_active=false → 闸 B 拒绝 → 🛑 REPLAN_BLOCKED 审计留
    // 现场）。环节是资产不是消耗品：取消须人工 issue.cancel 或用户显式
    // 配置 board.replan.allow_cancel_active=true 放行。
    autonomous_execute(
        deps,
        &root,
        &children,
        &safe_output,
        version,
        trigger_source,
        &flags.replan,
    )?;
    Ok(true)
}

/// 升级阶梯③级入口（刀4，2026-12-07 起 = **人工闸授权臂**：决策表不再
/// 自动供给项目级推倒，唯一调用点 `remediation.rs` 闸臂在 admin
/// `[TEARDOWN_APPROVED]` 授权标记在场后才进本入口）：镜像
/// [`spawn_safe_auto_replan`] 的前置守卫（estop / replan 总闸 / 评审引擎 /
/// runtime），fire-and-forget 起草**全量**重规划。前置未就绪返回 `false`，
/// 升级阶梯按 advance-on-reject 推进到冻结。
///
/// 【已停用（流程恢复）】唯一调用方 = remediation 升级阶梯（评审环已
/// 全量回退为停车转人工，不再调用）——机制本体保留备查，勿删。
#[allow(dead_code)]
pub(crate) fn spawn_project_level_replan(
    deps: BoardReviewDeps,
    trigger_issue_id: i64,
    trigger_source: &'static str,
) -> bool {
    if deps.estop.is_engaged() {
        return false;
    }
    let flags = match crate::board::review::load_board_flags(&deps.home) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if !flags.replan.enabled {
        return false;
    }
    if deps.moderator_loop.read().is_none() {
        return false;
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return false;
    }
    let store = deps.store.clone();
    let node_id = deps.identity.node_id().to_string();
    crate::board::review::spawn_watched(
        store,
        node_id,
        Some(trigger_issue_id),
        "升级阶梯项目级推倒重来",
        async move {
            match draft_project_level_replan(&deps, trigger_issue_id, trigger_source).await {
                Ok(_) => {}
                Err(e) => warn!(
                    "[BoardReplan] issue {trigger_issue_id} 项目级重拆解失败（{trigger_source}）：{e}"
                ),
            }
        },
    );
    true
}

/// 项目级推倒重来执行体：与 [`draft_safe_auto_replan`] 的三点差异——
/// ① 锚点走到 issue 树根（受限级只上跳一层到直接父单；推倒重来是对整棵
/// 交付树重新拆解）；② **不过** [`filter_safe_replan_actions`]（受限安全集
/// 只保护在途子单，推倒重来的定义就是连在途一起重排——策略闸
/// [`evaluate_policy_gates`] 仍全量把守；批 2 反转：取消动作不再强开放行
/// 闸，随用户配置 `board.replan.allow_cancel_active` 走——缺省 false =
/// 自动路径不取消环节（I1 环节不可抹除），取消落 🛑 REPLAN_BLOCKED 审计
/// 等人工）；③ 审计 decision=`replan_project_auto`、评论口径「项目级
/// 推倒重来」。诚实边界：预算在**发起**时落账（at-most-once），策略闸拒绝
/// （如新增超 `board.replan.max_new_subissues`）不退预算——下次评审升级
/// 阶梯直达冻结，BLOCKED 评论与 replan_blocked 审计留现场。
async fn draft_project_level_replan(
    deps: &BoardReviewDeps,
    trigger_issue_id: i64,
    trigger_source: &str,
) -> Result<bool, String> {
    if deps.estop.is_engaged() {
        return Ok(false);
    }
    let flags = crate::board::review::load_board_flags(&deps.home)?;
    if !flags.replan.enabled {
        return Ok(false);
    }
    let Some(agent_loop) = deps.moderator_loop.read().clone() else {
        return Ok(false);
    };
    let store = &deps.store;
    let trigger = store.get_issue(trigger_issue_id)?;
    // 锚点走到树根（防环护栏 16 层——issue 树正常深度个位数，护栏只为
    // 脏数据不悬挂）。
    let mut root = trigger.clone();
    let mut hops = 0usize;
    while let Some(pid) = root.parent_issue_id {
        if hops >= 16 {
            break;
        }
        root = store.get_issue(pid)?;
        hops += 1;
    }
    let _inflight = match claim_replan_inflight(root.id) {
        Some(g) => g,
        None => {
            info!(
                "[BoardReplan] {} 项目级重拆解已在飞（去重），跳过",
                root.number
            );
            return Ok(false);
        }
    };
    let version = proposal_state(store, root.id)?.version;
    let children = store.list_children(root.id)?;
    let trigger_note = format!(
        "{trigger_source}（触发单 {}，项目级推倒重来）",
        trigger.number
    );
    let mut prompt = build_replan_user_prompt(
        &root,
        &children,
        store,
        &trigger_note,
        crate::board::host_env::host_env_context(Some(&deps.home)).as_deref(),
    );
    let raw_output = run_replan_llm(
        &agent_loop,
        &mut prompt,
        crate::board::review::board_project_log_key(root.project_id).as_deref(),
    )
    .await?;
    let proposal_comment = nemesis_board::replan::render_proposal_comment(
        version,
        &raw_output.analysis,
        &raw_output.actions,
        &trigger_note,
    );
    store.add_comment(nemesis_board::NewComment {
        issue_id: root.id,
        author: replan_actor(),
        content: format!(
            "{proposal_comment}\n（项目级推倒重来：全量重新拆解，含在途子单重排；策略闸照常把守，取消动作随 board.replan.allow_cancel_active 配置放行，缺省拒绝——环节不可抹除）"
        ),
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    })?;
    crate::board::review::record_auto_decide(
        deps,
        root.id,
        "replan_project_auto",
        trigger_source,
        serde_json::json!({
            "version": version,
            "actions": raw_output.actions.len(),
            "trigger_issue": trigger.number,
            "root_issue": root.number,
            "scope": "project_level",
        }),
    );
    if raw_output.actions.is_empty() {
        info!(
            "[BoardReplan] {} 项目级重拆解 v{version} 无可执行动作",
            root.number
        );
        return Ok(true);
    }
    // 推倒重来 = 连在途子单一起重排；批 2 反转（缺陷⑨）：不再强开
    // allow_cancel_active——取消动作随用户配置走（缺省 false = 闸 B 拒绝
    // + 🛑 审计留现场），终态子单不复活（cancel 只对非终态生效，
    // 见 evaluate_policy_gates 闸 B 终态恒过语义），策略闸其余维度照常。
    autonomous_execute(
        deps,
        &root,
        &children,
        &raw_output,
        version,
        trigger_source,
        &flags.replan,
    )?;
    Ok(true)
}

/// autonomous 策略闸 + 执行主体（闸拒绝 = 🛑 审计评论 + REPLAN_BLOCKED
/// 站内通知 + 审计漏斗，不部分执行——宁可停不可闯；全过 = cancel →
/// modify → add 三段执行，单动作失败 warn 继续、差异评论诚实记账）。
/// 与 LLM 完全无关：`draft_replan_proposal` 起草后调用；单测直驱本函数
/// 覆盖执行链。
///
/// `root`/`children` 是起草前快照（起草隔着分钟级 LLM）：过闸与执行前
/// 按 id 回读现态——根单已终态不执行；子单成员集仍取快照（不扩作用域），
/// 已移出本单的剔除，状态以现态为准。
fn autonomous_execute(
    deps: &BoardReviewDeps,
    root: &nemesis_board::Issue,
    children: &[nemesis_board::Issue],
    output: &nemesis_board::replan::ReplanOutput,
    version: u64,
    trigger_source: &str,
    cfg: &nemesis_config::BoardReplanConfig,
) -> Result<(), String> {
    // EST-03 同款长跑复查：起草入口查过一次 estop，但
    // 起草到执行之间隔着分钟级评审 LLM——发起时未生效不代表结束时仍未
    // 生效。急停生效中不做任何自治动作（本模块不变量；config 侧
    // BoardAutonomy 文档同钉「estop 与外部熔断权不受此字段影响」）：建议
    // 评论已先行落盘（人工可见，形态等同 assisted 提案），此处放弃执行
    // 留给人工处置，不另发停车评论（急停期间操作员要的是安静）。
    if deps.estop.is_engaged() {
        info!(
            "[BoardReplan] {} 计划 v{version} 起草期间 estop 生效，放弃自治执行（建议已落盘待人工处置，{trigger_source}）",
            root.number
        );
        return Ok(());
    }
    let store = &deps.store;
    // BUG-20261225-023：根单起草期间已落终态 = 计划前提失效，不执行任何动作。
    if let Ok(live_root) = store.get_issue(root.id)
        && live_root.status.is_terminal()
    {
        let skipped = vec![format!(
            "根单已终态 {}（起草期间落定），计划未执行",
            live_root.status.as_str()
        )];
        return record_execute_outcome(deps, root, version, trigger_source, &[], &[], 0, &skipped);
    }
    // BUG-20261225-023：子单按 id 回读现态再过闸/执行——成员集仍是快照
    //（LLM 见过的单子，不扩作用域），已移出本单的剔除，回读失败留快照。
    let live_children: Vec<nemesis_board::Issue> = children
        .iter()
        .filter_map(|c| match store.get_issue(c.id) {
            Ok(live) => (live.parent_issue_id == Some(root.id)).then_some(live),
            Err(_) => Some(c.clone()),
        })
        .collect();
    let violations = evaluate_policy_gates(root, &live_children, output, cfg);
    if !violations.is_empty() {
        let msg = format!(
            "{BLOCKED_COMMENT_PREFIX}计划 v{version} 未执行。被以下约束拒绝：\n- {}\n\n\
             请人工裁决后处置（调整 board.replan.* 约束或人工执行建议）。",
            violations.join("\n- ")
        );
        store.add_comment(nemesis_board::NewComment {
            issue_id: root.id,
            author: replan_actor(),
            content: msg,
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })?;
        crate::board::review::record_auto_decide(
            deps,
            root.id,
            "replan_blocked",
            trigger_source,
            serde_json::json!({
                "version": version,
                "violations": violations,
            }),
        );
        if let Err(e) = store.notify_dispatch_event(
            root.id,
            nemesis_board::notification_kind::REPLAN_BLOCKED,
            &format!(
                "重规划计划 v{version} 被策略闸拒绝：{}",
                violations.join("；")
            ),
        ) {
            warn!("[BoardReplan] notify replan_blocked 失败：{e}");
        }
        warn!(
            "[BoardReplan] {} 计划 v{version} 被策略闸拒绝（{} 项）：{}",
            root.number,
            violations.len(),
            violations.join("；")
        );
        return Ok(());
    }

    // ---- 执行（闸全过：cancel → modify → add 三段；单动作失败 warn 继续，
    // 差异评论诚实记账）----
    let actor = replan_actor();
    let mut cancelled: Vec<String> = Vec::new();
    let mut modified: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut cancel_seen: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for a in &output.actions {
        if a.op != Some(nemesis_board::replan::ReplanOp::Cancel) {
            continue;
        }
        let Some(child) = live_children.iter().find(|c| c.number == a.number.trim()) else {
            skipped.push(format!("取消 {}（编号不在直接子单集合）", a.number.trim()));
            continue;
        };
        if !cancel_seen.insert(child.id) {
            skipped.push(format!("{}（计划内重复取消动作，已合并）", child.number));
            continue;
        }
        if child.status.is_terminal() {
            skipped.push(format!(
                "{}（已终态 {}）",
                child.number,
                child.status.as_str()
            ));
            continue;
        }
        // 在途派发连带取消（竞态守卫赢才动派发行 + 下行 task_cancel）。
        if let Ok(Some(d)) = store.get_active_dispatch(child.id) {
            match store.cancel_dispatch(&d.task_id, &actor) {
                Ok(Some(_)) => {
                    nemesis_web::handlers::board::spawn_task_cancel(
                        store,
                        &deps.cluster,
                        child.id,
                        &d.worker_id,
                        &d.task_id,
                    );
                }
                Ok(None) => {} // 输竞态：transition 状态机会诚实拒绝
                Err(e) => warn!("[BoardReplan] {} 在途派发取消失败：{e}", child.number),
            }
        }
        match store.transition_issue(child.id, nemesis_board::IssueStatus::Cancelled, &actor) {
            Ok(_) => {
                cancelled.push(child.number.clone());
                // BUG-20261225-023：通知评论转移成功后才落（评论恒为事实）；
                // BUG-20261118-173：写失败不再静默（惯例对齐）。
                if let Err(e) = store.add_comment(nemesis_board::NewComment {
                    issue_id: child.id,
                    author: replan_actor(),
                    content: format!(
                        "🔁 重规划取消（计划 v{version}）：{}\n证据：{}",
                        a.reason.trim(),
                        a.evidence.trim()
                    ),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                }) {
                    warn!(issue = %child.number,
                        "[BoardReplan] 重规划取消通知评论落库失败：{e}（取消流程照常）");
                }
                // 落定联动单一出口（父单 sync + 级联阻塞 + 项目收口 notify）。
                nemesis_web::handlers::board::on_issue_settled(
                    store,
                    Some(&deps.cluster),
                    child.id,
                    &actor,
                );
            }
            Err(e) => {
                skipped.push(format!("{}（取消落状态失败：{e}）", child.number));
                warn!("[BoardReplan] {} 取消落状态失败（跳过）：{e}", child.number);
            }
        }
    }
    for a in &output.actions {
        if a.op != Some(nemesis_board::replan::ReplanOp::Modify) {
            continue;
        }
        let Some(child) = live_children.iter().find(|c| c.number == a.number.trim()) else {
            skipped.push(format!("修改 {}（编号不在直接子单集合）", a.number.trim()));
            continue;
        };
        // BUG-20261225-023：终态子单一律不修改（纪律 1 的执行体兜底）。
        if child.status.is_terminal() {
            skipped.push(format!(
                "{}（已终态 {}，不修改）",
                child.number,
                child.status.as_str()
            ));
            continue;
        }
        let title = non_empty(&a.title);
        let description = non_empty(&a.description);
        let acceptance_criteria = non_empty(&a.acceptance_criteria);
        if title.is_none() && description.is_none() && acceptance_criteria.is_none() {
            continue;
        }
        match store.update_issue(
            child.id,
            &nemesis_board::IssuePatch {
                title,
                description,
                acceptance_criteria,
                ..Default::default()
            },
            &actor,
        ) {
            Ok(_) => {
                // 同一子单的多个 modify 动作字段合并落库，修改段只记一次。
                if !modified.contains(&child.number) {
                    modified.push(child.number.clone());
                }
            }
            Err(e) => {
                skipped.push(format!("{}（修改失败：{e}）", child.number));
                warn!("[BoardReplan] {} 修改失败（跳过）：{e}", child.number);
            }
        }
    }
    let add_count = output
        .actions
        .iter()
        .filter(|a| a.op == Some(nemesis_board::replan::ReplanOp::Add))
        .count();
    let mut added_ok = false;
    if add_count > 0 {
        let adds = nemesis_board::replan::replan_adds_as_planned(output);
        // ④-f 候选池/执行面按 core 接缝构造（deps.cluster 非 Option，
        // 恒构造全量候选 + 注册表归属 backend）。
        let candidates = nemesis_workflow_core::selector::merge_granted_tags(
            store,
            nemesis_web::handlers::board::project_dispatch_candidates(&deps.cluster),
        );
        let backend_of = |t: &str| nemesis_workflow_core::backend::owning_backend_for_remote(t);
        match nemesis_web::handlers::board::confirm_plan(
            store,
            &candidates,
            &backend_of,
            root,
            adds,
            &actor,
            &[],
        ) {
            Ok(_) => {
                added_ok = true;
                // 编排钩子⑥：重估加单同发车语义（requirement-dev：phase 已过
                // Planning 时 `complete_step4_enter_step5` 幂等跳过，不留痕）。
                // panic 隔离，不影响重估结果。
                if let Some(pid) = root.project_id {
                    let _ = crate::board::orchestration::dispatch_hook(
                        "on_plan_dispatched",
                        root.id,
                        || {
                            crate::board::orchestration::flow_for_project(store, pid)
                                .on_plan_dispatched(store, pid, add_count);
                        },
                    );
                }
            }
            Err(e) => {
                skipped.push(format!("新增 {add_count} 条子单失败：{e}"));
                warn!("[BoardReplan] {} 新增子单失败：{e}", root.number);
            }
        }
    }

    record_execute_outcome(
        deps,
        root,
        version,
        trigger_source,
        &cancelled,
        &modified,
        if added_ok { add_count } else { 0 },
        &skipped,
    )
}

/// 执行差异评论 + `replan_execute` 审计漏斗（每次重估追加「计划 vN 执行
/// 差异」，诚实记账；`added` = 实际落库发波的新增条数）。
fn record_execute_outcome(
    deps: &BoardReviewDeps,
    root: &nemesis_board::Issue,
    version: u64,
    trigger_source: &str,
    cancelled: &[String],
    modified: &[String],
    added: usize,
    skipped: &[String],
) -> Result<(), String> {
    let mut diff = format!("🔁 重规划执行差异（计划 v{version}，{trigger_source}）：\n");
    if cancelled.is_empty() && modified.is_empty() && added == 0 && skipped.is_empty() {
        diff.push_str("\n（无实际改动——建议为空或全部动作跳过）\n");
    } else {
        if !cancelled.is_empty() {
            diff.push_str(&format!("\n- 取消：{}\n", cancelled.join("、")));
        }
        if !modified.is_empty() {
            diff.push_str(&format!("\n- 修改：{}\n", modified.join("、")));
        }
        if added > 0 {
            diff.push_str(&format!("\n- 新增子单：{added} 条（已按依赖落库发波）\n"));
        }
        if !skipped.is_empty() {
            diff.push_str(&format!("\n- 跳过/失败：{}\n", skipped.join("、")));
        }
    }
    deps.store.add_comment(nemesis_board::NewComment {
        issue_id: root.id,
        author: replan_actor(),
        content: diff,
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    })?;
    crate::board::review::record_auto_decide(
        deps,
        root.id,
        "replan_execute",
        trigger_source,
        serde_json::json!({
            "version": version,
            "cancelled": cancelled,
            "modified": modified,
            "added": added,
            "skipped": skipped,
        }),
    );
    info!(
        "[BoardReplan] {} 计划 v{version} 已自动执行：取消 {}、修改 {}、新增 {}",
        root.number,
        cancelled.len(),
        modified.len(),
        added
    );
    Ok(())
}

/// Option 化非空 trim 文本（modify 臂字段映射）。
fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// autonomous 策略闸评估：返回违反清单（空 = 全过）。
/// - **闸 A**：add 动作数 > `max_new_subissues`；
/// - **闸 B**：cancel 目标是非终态子单且 `allow_cancel_active=false`；
/// - **闸 C**：cancel/modify 的 number 必须能解析为根单的直接子单
///   （cancel 目标已终态不算违反——执行时按 no-op 跳过）。
///
/// 任一违反 → 全部拒绝，不部分执行（宁可停不可闯）。终态与归属按执行
/// 入口回读的现态判（`children` 已按 id 刷新）。
fn evaluate_policy_gates(
    root: &nemesis_board::Issue,
    children: &[nemesis_board::Issue],
    output: &nemesis_board::replan::ReplanOutput,
    cfg: &nemesis_config::BoardReplanConfig,
) -> Vec<String> {
    let mut violations: Vec<String> = Vec::new();
    let add_count = output
        .actions
        .iter()
        .filter(|a| a.op == Some(nemesis_board::replan::ReplanOp::Add))
        .count();
    if add_count > cfg.max_new_subissues as usize {
        violations.push(format!(
            "闸 A：新增子单 {add_count} 条超过上限 {}（board.replan.max_new_subissues）",
            cfg.max_new_subissues
        ));
    }
    for (i, a) in output.actions.iter().enumerate() {
        let op = match a.op {
            Some(
                op @ (nemesis_board::replan::ReplanOp::Cancel
                | nemesis_board::replan::ReplanOp::Modify),
            ) => op,
            _ => continue,
        };
        let num = a.number.trim();
        let Some(child) = children.iter().find(|c| c.number == num) else {
            violations.push(format!(
                "闸 C：actions[{i}] 的 {}（{num}）不在 {} 的直接子单集合\
                 （重规划作用域限定本树：已归档/他树/不存在的编号一律拒绝）",
                op_label(a.op),
                root.number
            ));
            continue;
        };
        if op == nemesis_board::replan::ReplanOp::Cancel
            && !child.status.is_terminal()
            && !cfg.allow_cancel_active
        {
            violations.push(format!(
                "闸 B：actions[{i}] 取消非终态子单 {num}（状态 {}）需要 \
                 board.replan.allow_cancel_active=true（当前 false）",
                child.status.as_str()
            ));
        }
    }
    violations
}

#[cfg(test)]
mod tests;
