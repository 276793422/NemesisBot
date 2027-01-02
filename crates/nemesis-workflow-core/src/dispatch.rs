//! 派发编排核心（B2.2 ③ 自 nemesis-web handlers/board/dispatch.rs 下沉，
//! 纯移动零语义）。本模块零集群类型、零 `cfg`——本地单机与集群混源
//! 共用同一编排逻辑（终态红线：核心 crate 零 `#[cfg(feature = "cluster")]`）；
//! 执行面差异全部收口在 `ExecutionBackend` trait 对象之后。
//!
//! ③-c-1 落地：提示词组装 / 资产与经验注入段渲染 / file: 锚点拓扑闸 /
//! 视图投影 / 验收差距找回 / 父单受阻联动。③-c-2 随批汇入编排主体
//! （dispatch_issue_core / local / for_flow / subissue_auto 内核）。

/// 汇报格式五段以 nemesis-board::report 为准（交付线程首评 / 验收
/// agent 同源解析；此处只引用）。
use nemesis_board::REPORT_FORMAT_SECTION;
use nemesis_board::models::ExecutionTier;
use nemesis_board::{Actor, AssignmentType, IssueStatus, PARK_NOTICE_MARK, TOUCH_DEFER_MARK};

use crate::backend::{DispatchRequest, ExecutionBackend};
use crate::cascade::link_project_on_dispatch;
use crate::funnel::{
    archive_handoff_best_effort, funnel_abort_after_claim, handle_send_failure, write_side_handoff,
};
use crate::gates::{board_estop_engaged, dispatch_gates};
use crate::selector::{
    INFLIGHT_NOTICE_MARK, inflight_full, match_failure_detail, pick_fallback_target,
    pick_target_by_matcher, rank_dispatch_candidates,
};
use std::sync::Arc;

/// 送达失败重试的拓扑死锁 ⏸ 出池标记（BUG-20261227-054 提取为常量）：
/// [`nemesis_board::BoardStore::list_touch_deferred_candidates`] 的
/// pause 排除闸按本标记识别「延后之后又被 ⏸ 停车」的形态（拓扑死锁
/// 不该被延后池每 tick 重捞）——标记文本必须与 sweep in_review 臂落盘
/// 的 ⏸ 评论同源，故两处共用本常量。
const TOUCH_RETRY_PAUSE_MARK: &str = "送达失败自动重试暂停";

/// live config → `board.attendance` 段（web touchpoints 同款读取口径；
/// 测试/CLI 无单例 → 回落全默认——onboard 前零配置形态即用，与
/// 「无人值守默认态」语义一致）。
fn live_attendance_config() -> nemesis_config::BoardAttendanceConfig {
    nemesis_config::load_live()
        .and_then(|c| c.board)
        .map(|b| b.attendance)
        .unwrap_or_default()
}

/// 无人值守自动放行旗标解析（BUG：无人值守看板 worker 会话不自动挂审批
/// 放行）：三态解析（单据 > 项目 > 全局 mode；优先级纯内核
/// `BoardAttendanceConfig::resolve_unattended_pure` 单一真相源，web
/// touchpoints 同源消费）∩ 配置闸 `attendance.unattended_auto_approve`
/// （默认开）。项目行查表失败 = lenient 回落全局 mode——放行判定查表
/// 失败不为派发停车，按 attended 处理（宁可多弹审批卡，不可静默放行）。
fn resolve_board_unattended(
    store: &Arc<nemesis_board::store::BoardStore>,
    issue: &nemesis_board::Issue,
) -> bool {
    resolve_board_unattended_with(&live_attendance_config(), store, issue)
}

/// 可注入内核（测试缝；live 包装只读 config 委托到这里）。
fn resolve_board_unattended_with(
    attendance: &nemesis_config::BoardAttendanceConfig,
    store: &Arc<nemesis_board::store::BoardStore>,
    issue: &nemesis_board::Issue,
) -> bool {
    if !attendance.unattended_auto_approve {
        return false;
    }
    let project_flag = match issue.project_id {
        Some(pid) => store
            .get_project(pid)
            .ok()
            .map(|p| p.unattended)
            .unwrap_or(None),
        None => None,
    };
    attendance
        .resolve_unattended_pure(issue.unattended, project_flag)
        .unwrap_or(false)
}

/// [READ] 输入在场性闸（NB-43 输入基线缺失事故根修②，fail-closed）：
/// 验收标准声明了 `[READ] <路径>` 输入的单据，派发前逐条在项目目录实核
/// ——任一缺席 = 拒绝派发。事故形态：拆解引用派发时不可能存在的输入
/// （AC 写 `code/docs/plan.md`，权威方案在项目根 `docs/plan.md`），worker
/// 三轮全部因同一不可修复差距 FAIL，烧满重派预算才升级——重做无法证明
/// 历史读取，输入缺失类差距重派永远修不了。本地臂与集群臂同过本闸
/// （NB-52 先例：单漏斗单点生效）；手动派发 / FAIL 重派 / autopilot /
/// planner 补派 / sweep / flow 全调用方覆盖。
///
/// 语义边界：
/// - 非项目单跳过（无项目目录语义可查；本地臂 worker 在主 workspace
///   执行、输入天然可达；远端臂非项目单本就无基线机制，输入缺席由
///   worker 执行诚实暴露——不在此闸放大射程）。
/// - 项目记录查询失败 / 目录未绑定 = 拒绝（无法证明输入可达 = 不可
///   发车，fail-closed 同哲学）。
/// - 路径基准根 = 项目目录（与 file: 锚点同款口径；项目目录根相对）。
fn read_input_gate(
    store: &Arc<nemesis_board::store::BoardStore>,
    issue: &nemesis_board::Issue,
) -> Result<(), String> {
    let Some(ac) = issue.acceptance_criteria.as_deref() else {
        return Ok(());
    };
    if nemesis_board::parse_read_paths(ac).is_empty() {
        return Ok(());
    }
    let Some(pid) = issue.project_id else {
        return Ok(());
    };
    let project = store.get_project(pid).map_err(|e| {
        format!(
            "[READ] 输入在场性闸：项目记录查询失败（project_id={pid}）：{e}——验收标准声明了任务输入但无法证明可达，拒绝派发（fail-closed）"
        )
    })?;
    let dir = project.directory.as_deref().unwrap_or("").trim();
    if dir.is_empty() {
        return Err(format!(
            "[READ] 输入在场性闸：项目（id={pid}）未绑定档案目录——验收标准声明了 [READ] 任务输入但无根可核，拒绝派发（fail-closed）。处置：补配项目目录，或修正拆解去掉无法兑现的 [READ] 声明后重派",
        ));
    }
    let root = std::path::Path::new(dir);
    let missing = nemesis_board::missing_read_inputs(ac, &[root]);
    if missing.is_empty() {
        return Ok(());
    }
    let detail = missing
        .iter()
        .map(|(p, r)| format!("- {p}（{r}）"))
        .collect::<Vec<_>>()
        .join("\n");
    Err(format!(
        "[READ] 输入在场性闸：验收标准声明的任务输入在项目目录（{root_display}）缺席——重做无法修复缺失输入，拒绝派发（fail-closed）。\n缺失清单：\n{detail}\n处置：上游先把输入文件冻结到项目目录，或修正拆解的 [READ] 路径（项目目录根相对）后再派发",
        root_display = root.display()
    ))
}

/// 本地档接收者词表（看板执行团队双档 B2）：`self` = 通用子代理（LLM
/// 自选角色 spawn 面执行）；`expert:<slug>` = 专家子代理（persona 商店
/// 在册专家，slug 定向）。`None` = 非本地接收者形态（集群节点名/id）——
/// 档位冲突检测的判定基元。`self` 大小写不敏感（词法层与集群节点名同款
/// 纪律）；`expert:` 前缀大小写敏感、slug trim 后非空。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalReceiver {
    /// 通用子代理（本地档缺省接收者；自动派发池 = `["self"]` 常量）。
    General,
    /// 专家子代理（显式定向，不进自动池——专家是稀缺定向资源，不自动选）。
    Expert(String),
}

/// 解析接收者词 → 本地接收者形态。集群臂（`dispatch_issue_core` 档位闸）
/// 与本地执行器（`can_run` 问询）共用同一词表，不漂移。
pub fn parse_local_receiver(word: &str) -> Option<LocalReceiver> {
    let w = word.trim();
    if w.eq_ignore_ascii_case("self") {
        return Some(LocalReceiver::General);
    }
    w.strip_prefix("expert:")
        .map(|slug| slug.trim())
        .filter(|slug| !slug.is_empty())
        .map(|slug| LocalReceiver::Expert(slug.to_string()))
}

/// issue → worker 任务提示词（`issue.dispatch` 的 peer_chat content）。
/// worker 端按普通任务 prompt 走自己的 agent（工具/安全层照常生效），
/// 结尾固定要求结果汇报——最终回复是唯一回传渠道（经 callback 写回看板）。
/// 派发提示词（impl-plan 结构化 PRD 模板）：背景/验收/交付物要求/
/// 汇报格式五段。description 是自由文本（人写）或结构化分段（planner 写），
/// 原文放「背景」段不做二次加工。唯一调用方 dispatch_issue_core（cluster）。
/// `review_feedback`（Swarm）：FAIL 重派时验收 agent 的差距意见，渲染
/// 成「上轮验收意见」段——worker 必须知道为什么被打回，否则重派就是掷
/// 骰子（检视 2）。首派传 `None`。
/// `experience_section`（Swarm.5）：团队过往经验注入段（注入端已渲染），
/// 无匹配传 `None`——不塞空段，保持提示词字节与无经验时一致。
/// `attempt`（机制加固）：本次派发序号（1 起；首派 `None`
/// 不渲染，prompt 字节与历史一致）。重派任务卡告知轮次 + 循环升级契约：
/// worker 不知道自己是第几回挨打，就无法判断「同一问题反复重派无解」，
/// 只会静默再写一轮（无限重写循环的 worker 侧根因）。
/// `challenge_nudge`（挑战回路计划批 2）：挑战诱导段原文（评审面在同签名
/// FAIL 连续 ≥2 拍落板的系统评论，组装侧轮次绑定后传入）。`None` = 不渲染
///（首派 / 无诱导段，prompt 字节与历史一致）。
pub fn build_dispatch_prompt(
    issue: &nemesis_board::Issue,
    assets_section: Option<&str>,
    review_feedback: Option<&str>,
    experience_section: Option<&str>,
    attempt: Option<u32>,
    challenge_nudge: Option<&str>,
) -> String {
    let mut p = format!(
        "{} {}\n\n## 标题\n{}\n",
        nemesis_board::TASK_CARD_HEADER,
        issue.number,
        issue.title
    );
    p.push_str(&format!(
        "\n## 背景\n{}\n",
        if issue.description.trim().is_empty() {
            "（未提供）"
        } else {
            issue.description.trim()
        }
    ));
    p.push_str(&format!(
        "\n## 验收标准\n{}\n",
        match issue.acceptance_criteria.as_deref().map(str::trim) {
            Some(ac) if !ac.is_empty() => ac,
            _ => "（未提供——完成判据以背景描述为准，无法客观判定时在自检结果中说明）",
        }
    ));
    // R2 锚点契约块（NB-6 根修，2026-12-02）：AC 含 [CHECK] 锚点时注入
    // 判定对象契约——worker 第 1 轮即知「评论类查评论、文件类查文件、
    // 命令类实跑命令」。nemesis-board anchor::anchor_contract_block 单点
    // 实现（本地档与集群档 prompt 同源：手动派发/FAIL 重派/autopilot 全走
    // dispatch_issue_core 单一漏斗）；AC 无锚点 = None 不注入（prompt 字节
    // 与历史一致，不破 prompt cache）。
    if let Some(block) =
        nemesis_board::anchor::anchor_contract_block(issue.acceptance_criteria.as_deref())
    {
        p.push_str(&block);
    }
    // Swarm （检视 2）：重派上下文延续——上轮验收差距原文随包走。
    if let Some(feedback) = review_feedback
        && !feedback.trim().is_empty()
    {
        p.push_str(&format!(
            "\n## 上轮验收意见（本次重派原因，必须针对性整改）\n{}\n",
            feedback.trim()
        ));
    }
    // （机制加固）：重派轮次 + 循环升级通道（worker 侧编码）。
    // 只在重派时渲染（首派 prompt 字节与历史一致）。
    if let Some(n) = attempt {
        p.push_str(&format!(
            "\n## 重派轮次（第 {n} 次派发）\n本单此前已被派发 {} 次、验收未通过。若你判断同一问题按已有方法继续整改仍无法通过验收（连续多轮重派无解），不要再静默重写一轮：在最终回复正文里**单独一行**写行首标记 `REDISPATCH_LOOP:` 加一句话说明卡点，并在汇报的「风险与未尽事项」节列出已尝试方案清单（每项一行：试了什么、结果如何）。主控端识别该标记后会停止自动重派、转人工裁决——这是升级通道，不是失败污点；诚实升级好过无限重写。\n",
            n - 1
        ));
    }
    // Swarm （层 1）：issue 名下资产随包走（引用+签名 token；
    // 内容对端按需 HTTP 拉）。
    if let Some(section) = assets_section {
        p.push_str(section);
    }
    // Swarm.5：scope 匹配的团队经验随包走（经验段是参考，
    // 不是验收标准——提示词里写明）。
    if let Some(section) = experience_section {
        p.push_str(section);
    }
    // 挑战诱导段（挑战回路计划批 2）：评审面落板的诱导段原文随包走——
    // worker 看到挑战书 schema + 分叉指令（同签名 FAIL 连续 ≥2 的下一拍
    // 有「诚实升级」的合法出口，而不是第 3 拍直接熔断）。
    if let Some(nudge) = challenge_nudge {
        p.push_str(&format!("\n## 系统提示（挑战诱导）\n{}\n", nudge.trim()));
    }
    // 返工评估段契约（技术总监机制计划批 1）：重派轮（attempt ≥ 2）必答
    // ——worker 先评估按当前任务定义能否完成（feasible / dev_blocked /
    // design_flawed 三选一），设计问题第一拍路由协商不撞墙。首派不渲染
    //（prompt 字节与历史一致）。
    if let Some(n) = attempt
        && n >= 2
    {
        p.push_str(&nemesis_board::rework::render_rework_assessment_contract(n));
    }
    // 测试结论契约（技术总监机制计划批 1）：test-whitebox / test-blackbox
    // 职能单据交付必带 `<TEST_VERDICT>` 整体结论行——报告是证据载体，
    // 被测对象是否达标由结论行表达；FAIL 另附未通过 AC 清单。评审单
    //（[REVIEW] 声明，BUG 2026-12-08）豁免：结论对象是被评审文档，评审
    // 结论写报告正文即可——机器数据面不消费本契约，注入了反而诱导 worker
    // 把对文档的 FAIL 判定落进会被 bot 机械降级的通道。非测试职能不渲染
    //（prompt 字节与历史一致）。
    if issue
        .required_profession
        .as_deref()
        .is_some_and(|p| p.starts_with("test-"))
        && !nemesis_board::rework::is_review_ticket(
            issue.required_profession.as_deref(),
            issue.acceptance_criteria.as_deref(),
        )
    {
        p.push_str(&nemesis_board::rework::render_test_verdict_contract());
    }
    p.push_str(
        "\n## 交付物要求\n\
         - 列出所有改动/新建文件的完整路径\n\
         - 涉及代码产出时给出 branch 名与 commit 列表（如适用）\n",
    );
    p.push_str(&format!(
        "\n## 汇报格式（最终回复必须严格按以下五段组织，标题原样保留）\n{REPORT_FORMAT_SECTION}\n\n\
         最终回复会原样写回看板任务，是唯一回传渠道。\n"
    ));
    p
}

/// 挑战诱导段组装（挑战回路计划批 2；批 4 评论去 IPC 化）：读
/// `challenge_nudge` 载荷行（每单至多一行，写 = 覆盖为最新；落板的诱导
/// 评论只是人读镜像，不再被机器消费）。轮次绑定 = 行
/// `created_at` 不早于最新派发（`dispatched_at`）——诱导段只对紧随其后
/// 那一次重派生效（prompt 组装发生在派发开账**之前**，list_dispatches
/// 拿到的最后一行就是刚失败的那轮，评审时点写的诱导行 created_at 必不
/// 早于它，时序自然成立）；首派无派发史 = `None` 不过滤（历史无载荷行
/// 时自然 `None`）。空载荷行不渲染标题（`content.trim()` 为空诚实
/// `None`）。查库失败诚实降级 `None`（诱导是增值段，任何异常都不阻断
/// 派发主线）。
fn challenge_nudge_section(
    store: &nemesis_board::store::BoardStore,
    issue_id: i64,
    dispatched_cut: Option<i64>,
) -> Option<String> {
    let nudge = store.challenge_nudge_of(issue_id).ok()??;
    let content = nudge.content.trim();
    if content.is_empty() {
        return None;
    }
    dispatched_cut
        .is_none_or(|cut| nudge.created_at >= cut)
        .then(|| content.to_string())
}

/// 挑战入口关闭期的廉价确认段组装（挑战回路计划批 5 同源单链上限）：
/// 读 board.db 入口关闭记录（`store.challenge_gate_of`——批 4 评论去 IPC
/// 化：此前解析 `CHALLENGE_GATE_MARKER` 系统评论首行投影，评论首行成了
/// 机器契约）→ 源单现算 intent 指纹比对。匹配（单据未修订）= 入口仍
/// 关闭，渲染确认前置段（告知既往链史、引导 worker 输出确认块而非
/// 重复已知不可行路径；bot 侧受理闸对确认块只记账不重开链）；不匹配
/// （单据被修订过）= 入口自动重开（bot 侧受理闸清账），此处不注入。
/// 与挑战诱导段的语义差异：诱导段轮次绑定（一次诱导一次响应），gate
/// 是入口状态面——持续生效直到 intent 变化，故**不做轮次绑定**（gate
/// 落账于链收口时点，早于其后每次重派的 dispatched_at，按轮次过滤会恒
/// 滤空）。查库失败诚实降级 None（确认段是增值面，任何异常都不阻断
/// 派发主线）。
fn cheap_confirm_section(
    store: &nemesis_board::store::BoardStore,
    issue: &nemesis_board::Issue,
) -> Option<String> {
    let gate = store.challenge_gate_of(issue.id).ok()??;
    let current_intent = nemesis_board::intent_fingerprint_in_store(store, issue, None);
    if current_intent != gate.intent_hash {
        return None;
    }
    let chains = gate.chains;
    Some(format!(
        "## 系统提示（挑战入口关闭·廉价确认）\n\
         此单曾有已终结挑战链 {chains} 条，矛盾未解且需求未变（挑战入口关闭中），\
         既往诊断包见本单「🛑 挑战修订预算耗尽」停车评论。\
         若本次执行障碍与既往一致，直接在交付评论输出 <CHALLENGE> 确认块（格式同挑战书 schema，\
         可引用既往证据）即可——勿重复已知不可行路径；\
         若障碍有实质新变化，仍按完整挑战书（带可复现证据）申报；\
         若任务其实可以完成，正常执行交付。"
    ))
}

/// dispatch prompt 的「## 任务资产」段渲染（Swarm 层 1）。签发
/// 上下文挂 store（gateway 装配 set 一次）——未注入 / issue 无资产逐级
/// 诚实降级为 None。
pub fn render_dispatch_assets_section(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    issue_id: i64,
) -> Result<Option<String>, String> {
    let Some(signing) = store.asset_signing() else {
        return Ok(None);
    };
    let assets = store.assets_for_issue(issue_id)?;
    Ok(nemesis_board::render_assets_section(
        &signing,
        &assets,
        nemesis_board::DEFAULT_TOKEN_TTL_SECS,
    ))
}

/// 派发经验注入的检索：查库（滤 deprecated）→ scope 对
/// 任务文本（标题+描述+验收标准）与 required_tags 匹配 → top-N。返回
/// （渲染好的注入段, 命中条目 id——发车成功后由调用方计 use_count）。
/// 查库失败诚实降级为无注入（经验是增值段，任何异常都不阻断派发主线）。
pub fn render_issue_experience_section(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    issue: &nemesis_board::Issue,
) -> (Option<String>, Vec<i64>) {
    let entries = match store.list_team_memory(None, false) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("[Board] team_memory 读取失败，派发跳过经验注入：{e}");
            return (None, Vec::new());
        }
    };
    let issue_text = format!(
        "{}\n{}\n{}",
        issue.title,
        issue.description,
        issue.acceptance_criteria.as_deref().unwrap_or("")
    );
    let hits = nemesis_board::match_experiences(
        &entries,
        &issue_text,
        &issue.required_tags,
        nemesis_board::MAX_MATCHED_EXPERIENCES,
    );
    let ids: Vec<i64> = hits.iter().map(|e| e.id).collect();
    (
        nemesis_board::render_dispatch_experience_section(&hits),
        ids,
    )
}

/// 派发硬闸（双端真机拓扑误杀根修）——B1.4 ③ 能力问询化：目标执行
/// 单元不支持 `file:` 锚点（执行根不在派发端 workspace）+ 验收标准含
/// `file:` 锚点 = 拒绝派发。`file:` 锚点在派发端（看板权威端）workspace
/// 解析实核，任务在他端 workspace 执行——执行者真实交付成功也会被
/// 假 FAIL（实证：烧光 2 轮重派预算转人工，B 端交付物早已存在）。
/// 本闸是**模型无关**的确定性拦截（planner 提示词拓扑纪律是软防线，这是
/// 硬防线；手动派发 / FAIL 重派 / autopilot 全走 dispatch_issue_core =
/// 单一漏斗全覆盖）。`reachable` = backend
/// `supports_file_anchor` 问询产物（本机执行单元 = true；远端节点 =
/// false——本节点 id/名称谓词已收编进集群 backend 的能力面）。返回
/// Some(拒绝理由) = 拦截。纯函数（无 store 依赖），单测直测。
pub fn reject_remote_file_anchors(
    acceptance_criteria: Option<&str>,
    target: &str,
    reachable: bool,
) -> Option<String> {
    let ac = acceptance_criteria?;
    let (anchors, _semantic, _rejected) = nemesis_board::anchor::parse_anchors(ac);
    let file_anchors: Vec<&str> = anchors
        .iter()
        .filter(|a| a.kind.is_file_anchor())
        .map(|a| a.raw.as_str())
        .collect();
    if file_anchors.is_empty() {
        return None;
    }
    // 目标执行单元支持 file: 锚点（执行根在本机）→ 锚点合法。
    if reachable {
        return None;
    }
    Some(format!(
        "⛔ 拒绝派发：目标节点「{target}」不支持 file: 锚点（执行根不在本机），而验收标准包含 {} 条 file: 锚点。\
file: 锚点在派发端 workspace 解析实核，远端任务的交付文件不在派发端 workspace——真实交付也会被误判 FAIL（拓扑误杀）。\
请把 file: 锚点改为 `re:` 型（对交付汇报文本实核，跨节点安全）后重试，或将任务派给本节点。\n涉及锚点：\n{}",
        file_anchors.len(),
        file_anchors
            .iter()
            .map(|raw| format!("- `{raw}`"))
            .collect::<Vec<_>>()
            .join("\n")
    ))
}

/// 执行团队生效档投影注入（双档共享面）：`effective_execution` +
/// `execution_source` 两键写入给定 JSON object。`issue_to_view`（详情/
/// 派发结果）与 web 侧 `issue.list` 行构造共用——列表行不走
/// `issue_to_view` 全量序列化（轻行手插投影），漏接会让看板徽标在
/// 生产 UI 全灭（真机 UAT 实证）。解析真相源 =
/// `BoardStore::effective_execution` 单点；解析失败（项目行缺席等
/// 防御性）降级本地档投影，不炸视图。
pub fn inject_execution_projection(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    store: &nemesis_board::store::BoardStore,
    issue: &nemesis_board::Issue,
) {
    let (eff_tier, eff_source) = store
        .effective_execution(issue)
        .unwrap_or((nemesis_board::models::ExecutionTier::Local, "默认档"));
    obj.insert(
        "effective_execution".to_string(),
        serde_json::json!(eff_tier.as_str()),
    );
    obj.insert(
        "execution_source".to_string(),
        serde_json::json!(eff_source),
    );
}

/// issue → 看板视图 JSON（列表/详情/派发结果三处共用投影）。本体自
/// web views.rs 下沉（③-c-1）；web 侧保薄转发稳定 `views::` 路径。
pub fn issue_to_view(
    store: &nemesis_board::store::BoardStore,
    issue: &nemesis_board::Issue,
) -> Result<serde_json::Value, String> {
    let comments = store.list_comments(issue.id)?;
    let activity = store.list_activity(issue.id)?;
    let subscribers = store.list_subscribers(issue.id)?;
    // 依赖上游投影（用户需求：列表/详情可见「等 NB-x」徽标）：
    // 每上游 {id, number, status}——前端渲染阻塞态（非 done = 等待）与
    // 跳转文案。单数场景上游 ≤ 拆解上限，逐点查无感；FK 保证上游存在，
    // 查询失败（防御性）降级 unknown 占位不炸视图。
    let mut depends_on = Vec::new();
    for dep_id in store.dependencies_of(issue.id)? {
        let (number, status) = match store.get_issue(dep_id) {
            Ok(up) => (up.number, up.status.as_str().to_string()),
            Err(_) => ("?".to_string(), "unknown".to_string()),
        };
        depends_on.push(serde_json::json!({
            "id": dep_id,
            "number": number,
            "status": status,
        }));
    }
    let mut v = serde_json::to_value(issue).map_err(|e| format!("serialize issue: {e}"))?;
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "comments".to_string(),
            serde_json::to_value(comments).unwrap_or_default(),
        );
        obj.insert(
            "activity".to_string(),
            serde_json::to_value(activity).unwrap_or_default(),
        );
        obj.insert(
            "subscribers".to_string(),
            serde_json::to_value(subscribers).unwrap_or_default(),
        );
        obj.insert("depends_on".to_string(), serde_json::json!(depends_on));
        // 执行团队生效档投影（看板执行团队双档）：显式 > 项目档 > 默认本地
        // 的裁决结果 + 归属来源（前端徽标/接收者列表随档切换的数据源——
        // 原始 `execution` 是可空表态位，UI 无从裁决项目档继承）。
        inject_execution_projection(obj, store, issue);
        // 在途派发投影：撤回派发按钮的显示依据（有在途才显示）；
        // None 不插键（前端 undefined falsy）。只投影撤回需要的最小面。
        if let Some(d) = store.get_active_dispatch(issue.id)? {
            obj.insert(
                "active_dispatch".to_string(),
                serde_json::json!({
                    "task_id": d.task_id,
                    "worker_id": d.worker_id,
                    "state": d.state,
                    "dispatched_at": d.dispatched_at,
                }),
            );
        }
        // 人工触点投影（看板层轻徽标）：最近一条触点（含终态——超时
        // 横条要能显示「已按默认动作收口」）。轻量面不含 payload/audit/
        // human_input（重正文归工作台 workbench.get 单独取）；None 不插键
        // （无触点单 = undefined falsy，存量单零感）。
        if let Ok(Some(tp)) = store.get_latest_touchpoint_by_issue(issue.id) {
            obj.insert(
                "latest_touchpoint".to_string(),
                serde_json::json!({
                    "id": tp.id,
                    "kind": tp.kind.as_str(),
                    "status": tp.status.as_str(),
                    "deadline_ms": tp.deadline_ms,
                    "veto_rounds": tp.veto_rounds,
                    "created_at": tp.created_at,
                    "updated_at": tp.updated_at,
                }),
            );
        }
    }
    Ok(v)
}

/// 送达失败重试（in_review）的验收差距找回：两条锚定写入方——
/// ① 评审 FAIL 臂把差距以「❌ agent 验收未通过（第 N/M 次重派）
/// ## 差距…」用户评论落库（board_review.rs）；② 标准确认否决/砍扩展
/// 臂（criteria_gate.rs，BUG-20270102-009）把人工裁决差距以
/// 「❌ 标准确认否决：…」/「❌ 标准确认砍扩展：…」评论落库。取最后一条
/// 以任一锚定前缀**开头**的用户评论**整段原文**作 review_feedback——不解析
/// 差距/reasons 边界，整段随「上轮验收意见」段重发（信息只多不少）。
/// 前缀锚定而非 contains（多角度审计-13）：人工评审意见若引用
/// 「## 差距」字样（引用 worker 自述/粘贴旧意），contains 会把人工评论
/// 误当自动重派差距重发。无此类评论（人工 in_review 直派送达失败等
/// 形态）返回 None——不造空意见。
pub fn recover_review_feedback(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    issue_id: i64,
) -> Option<String> {
    store
        .list_comments(issue_id)
        .ok()?
        .into_iter()
        .rev()
        .find(|c| {
            c.ctype == nemesis_board::CommentType::Comment
                && (c.content.starts_with("❌ agent 验收未通过")
                    || c.content.starts_with("❌ 标准确认否决")
                    || c.content.starts_with("❌ 标准确认砍扩展"))
        })
        .map(|c| c.content)
}

/// 停车场父单受阻联动：停车单的父单尚未开工（backlog/todo）且
/// 所有兄弟子单都没派出过（无在途派发）→ 父单转 blocked + 系统评论。
/// 「整条链都在等节点」在看板受阻列显形，而不是停在 backlog 假装没发生
/// （生产实测：用户建任务后"然后就没了"）。后续任一子单
/// 派出时由派发侧父单联动（bump 条件含 blocked）推回 in_progress。
pub fn mark_parent_blocked_if_stalled(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    parked: &nemesis_board::Issue,
    actor: &nemesis_board::Actor,
) {
    let Some(pid) = parked.parent_issue_id else {
        return;
    };
    let Ok(parent) = store.get_issue(pid) else {
        return;
    };
    if !matches!(
        parent.status,
        nemesis_board::IssueStatus::Backlog | nemesis_board::IssueStatus::Todo
    ) {
        return;
    }
    let Ok(children) = store.list_children(pid) else {
        return;
    };
    // 查询失败按"有在途"处理（保守：不动父单状态）。
    let all_unstarted = children.iter().all(|c| {
        matches!(
            c.status,
            nemesis_board::IssueStatus::Backlog | nemesis_board::IssueStatus::Todo
        ) && !store.has_active_dispatch(c.id).unwrap_or(true)
    });
    if !all_unstarted {
        return;
    }
    if store
        .transition_issue(pid, nemesis_board::IssueStatus::Blocked, actor)
        .is_ok()
        && let Err(ce) = store.add_comment(nemesis_board::NewComment {
            issue_id: pid,
            author: nemesis_board::Actor::system("board"),
            content: "⏸ 子任务自动派发暂缓（当前在线节点无可匹配），父任务转受阻；节点上线或要求调整后自动重试".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
    {
        tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", pid);
    }
}

/// 派发闸 → 登记 task + 派发绑定 → 推进 in_progress → fire-and-forget 发
/// peer_chat RPC。`issue.dispatch`（WSAPI）与 gateway 的 autopilot 定时
/// 触发共用。本地接收者词表（`target` = self / expert:<slug>）在入口档位
/// 闸即委托本地执行面 [`dispatch_issue_local`]（档位冲突 loud 拒绝；集群
/// 档内 self/expert:* 同拒，BUG 单点下沉形态保留，全部调用方生效）。
/// `backend` 是**已解析**的执行面（三源：注册表归属 → 临时集群适配器
/// 兜底 → None；解析留在装配侧 [`crate::backend`] 消费方——核心对来源
/// 零感知，抽象无漏判据之一）。`None` = 零集群调用面（FakeBackend 全流程
/// 自证形态），诚实报「集群未运行」——文案与原集群必需臂逐位一致（负例
/// 回归锁依赖）。`review_feedback`（Swarm）为 FAIL 重派专用——验收差距
/// 渲染进 dispatch prompt「上轮验收意见」段；常规派发传 `None`。
pub fn dispatch_issue_core(
    store: &Arc<nemesis_board::store::BoardStore>,
    backend: Option<Arc<dyn ExecutionBackend>>,
    issue_id: i64,
    target: &str,
    actor: &Actor,
    review_feedback: Option<&str>,
) -> Result<serde_json::Value, String> {
    // 档位前置闸（看板执行团队双档 B2）：生效档 = 单据显式 > 项目档 >
    // 默认本地（[`nemesis_board::BoardStore::effective_execution`] 单一
    // 解析点）。本地接收者词表（self / expert:<slug>，[`parse_local_receiver`]）
    // 只允许在本地档派发；集群档收到本地词 = 档位冲突 loud 拒绝（提示改档
    // 或改接收者，不猜不改派）；本地档收到集群节点名同理。分臂放在入口
    // 最前 = WSAPI 手动派发 / conflict resume 重派 / 送达失败 sweep 重试 /
    // flow / autopilot / board_bus 认领等全部调用方一处语义生效，不再逐
    // 调用方补分臂。分闸先于五闸（[`dispatch_gates`]）——档位是路由决策，
    // 冲突单连闸都不必进。
    let issue_pre = store.get_issue(issue_id)?;
    let (effective_tier, tier_source) = store.effective_execution(&issue_pre)?;
    let local_word = match parse_local_receiver(target) {
        Some(recv) => {
            if effective_tier == ExecutionTier::Cluster {
                return Err(format!(
                    "档位冲突：单据生效档位为集群档（{tier_source}），接收者「{target}」是本地档形态（self = 通用子代理；expert:<slug> = 专家子代理）——本机参与竞争请用集群节点名或混源开关，或先把单据/项目改回本地档"
                ));
            }
            Some(match recv {
                LocalReceiver::General => "self".to_string(),
                LocalReceiver::Expert(slug) => format!("expert:{slug}"),
            })
        }
        None => {
            if effective_tier == ExecutionTier::Local {
                return Err(format!(
                    "档位冲突：单据生效档位为本地档（{tier_source}），接收者「{target}」不是本地接收者（self = 通用子代理；expert:<slug> = 专家子代理）——请改接收者，或把单据/项目改到集群档"
                ));
            }
            None
        }
    };
    if let Some(word) = local_word {
        return dispatch_issue_local(store, issue_id, &word, actor, review_feedback);
    }

    // B1.4 五闸合一：远端臂五闸（estop/冲突冻结/状态/查重/计划）单一
    // 真相源 = [`dispatch_gates`]（本地臂在 dispatch_issue_local 内过
    // 同一份——镜像两份自此合一）。
    let issue = dispatch_gates(store, issue_id)?;

    // 派发 = 给远端执行单元发任务，执行面 backend 必需。None = 零集群
    // 调用面（FakeBackend 全流程自证形态），诚实报「集群未运行」——文案
    // 与原集群必需臂逐位一致（负例回归锁依赖），B1.6 抽象修正：核心不再
    // 为报错硬持 cluster。
    let backend = backend.ok_or("集群未运行，无法派发（issue.dispatch 需要集群）")?;

    // 执行器预检统一最前 fail-fast（B1.4 ⑥）：backend 可用性问询，Err =
    // 本轮不派（集群 backend 收编了原「RPC client 槽位未填启动窗口」
    // 预检语义——见 ClusterExecutionBackend::status）。
    backend.status()?;

    // 身份口径统一（双身份失配第三处落点）：账本 worker_id
    // 必须与 worker 上报的传输层身份（_rpc.from = 运行时节点 id）同形态
    // 人工指派/兜底可能给 peer 名（"Alex"），不归一化则 task.started /
    // delivery.files 的 worker 校验永远失配。matcher 产出已是节点 id，此
    // 步幂等。
    // （派发目标校验前置）：解析失败 = 注册表无此节点，直接
    // 拒绝——旧行为放行原名去 RPC 撞墙，API 层却返回 dispatched=true（行为
    // 分裂，真机幽灵 target 实证）。归一化（含大小写回落）经
    // backend.canonical_target（B1.6 接缝化：集群形态委托
    // canonical_peer_id，核心不再直读 cluster）。
    let target = backend
        .canonical_target(target)
        .ok_or_else(|| format!("未知节点：{target}（不在集群注册表中，请核对节点名或 id）"))?;

    // 拓扑硬闸（模型无关）：目标执行单元不支持 file: 锚点（执行根不在
    // 本机）+ 验收标准含 file: 锚点 = 拒绝（软防线是 planner 提示词拓扑
    // 纪律；手动派发/重派/autopilot 都过这道闸）。B1.4 ③ 能力问询化：
    // 本节点 id/名称谓词收编进集群 backend 的 supports_file_anchor，
    // 核心只问询能力位、不持身份谓词。
    if !backend.supports_file_anchor(&target)
        && let Some(reason) =
            reject_remote_file_anchors(issue.acceptance_criteria.as_deref(), &target, false)
    {
        return Err(reason);
    }

    // 执行型单据项目归属闸（NB-52 错根链修复②，fail-closed）：集群档 +
    // AC 含 exec: 锚点 + 单据无项目归属 = 拒绝派发。exec 锚点评审重放
    // 执行根 = 单据项目目录（无项目回落权威端主 workspace 根）——集群
    // worker 在项目目录交付的产物，权威端在主 workspace 根重放必然错根
    // 失败（NB-52 实证链：could not find Cargo.toml 假 FAIL → 烧熔断 →
    // 停车转人工）。本地档不经此闸（本地 worker 执行根与权威端同机
    // workspace，无项目时锚点重放根与 worker 根天然一致）。手动派发 /
    // FAIL 重派 / autopilot / planner 补派 / sweep / flow 全调用方过本
    // 单点生效；预检拒同款零副作用（begin/claim 未发生）。
    if issue.project_id.is_none()
        && let Some(ac) = issue.acceptance_criteria.as_deref()
        && nemesis_board::anchor::has_exec_anchor(ac)
    {
        return Err(format!(
            "执行型单据缺项目归属：验收标准含 exec: 锚点但单据未挂项目（issue id={}）。exec 锚点评审重放在单据项目目录执行，未挂项目会回落主 workspace 根、与 worker 交付目录错位（假 FAIL）。补挂后重派：Dashboard 单据编辑器 / WSAPI issue.update（project_id 字段）",
            issue.id
        ));
    }

    // [READ] 输入在场性闸（NB-43 fail-closed，集群臂）：项目单声明的输入
    // 路径在项目目录缺席 = 拒派（重做无法修复缺失输入，烧预算无意义）。
    read_input_gate(store, &issue)?;

    // .5：经验注入段在 prompt 组装前检索（命中计数待发车成功后落）。
    let (experience_section, experience_ids) = render_issue_experience_section(store, &issue);

    // （机制加固）：重派轮次 = 历史（已完结）派发行数 + 1。
    // 首派 0 行 → None（不渲染重派段）；重派 → Some(N) 渲染轮次 + 循环
    // 升级契约。行数口径含失败派发——worker 需要的是「这是第几回」的完整
    // 感知，UNAVAILABLE 等未跑完的尝试同样计入挨打次数。
    let dispatch_rows = store.list_dispatches(issue.id)?;
    let attempt_count = dispatch_rows.len() as u32;
    let attempt = (attempt_count > 0).then_some(attempt_count + 1);
    // 挑战确认/诱导段（挑战回路计划批 2/5）：入口关闭期廉价确认段优先
    //（gate 生效时替代诱导段——确认段直接引导确认块，不重复诱导）；入口
    // 未关 / intent 已变 = 回落常规诱导段。
    let challenge_nudge = cheap_confirm_section(store, &issue).or_else(|| {
        challenge_nudge_section(
            store,
            issue.id,
            dispatch_rows.last().map(|d| d.dispatched_at),
        )
    });

    let prompt = build_dispatch_prompt(
        &issue,
        render_dispatch_assets_section(store, issue.id)?.as_deref(),
        review_feedback,
        experience_section.as_deref(),
        attempt,
        challenge_nudge.as_deref(),
    );

    // 1. 受理第一段：铸造 task_id（集群 backend = submit_peer_chat 任务
    //    注册，纯内存铸造 + TaskManager 挂账；wire 载荷组装 / 档案基线
    //    前置推送 / wire 发车全部收编进 submit——B1.4 ①②⑤）。begin Err
    //    = 未受理（backend 已自清理内部残留），此刻账本未开账、无簿记
    //    可收——`?` 上抛与原 submit_peer_chat Err 臂逐位对齐。prev 三件
    //    带随 req 下行（漏斗②臂回滚目标；submit Err 时核心统一收账）。
    //    begin 阶段 generation 恒 None（claim 尚未发生），随 submit 补齐。
    let req = DispatchRequest {
        issue_id: issue.id,
        issue_number: issue.number.clone(),
        prompt,
        target: target.clone(),
        generation: None,
        required_profession: issue.required_profession.clone(),
        project_id: issue.project_id,
        prev_status: issue.status,
        prev_assignee: issue.assignee,
        prev_assignee_id: issue.assignee_id.clone(),
        board_unattended: resolve_board_unattended(store, &issue),
    };
    let task_id = backend.begin(&req)?;

    // 派发账本开账（确定性 id=board_dispatch:{task_id}；账本未安装=
    // 零变化，best-effort 不阻断派发）。收口点：写回终态（nemesisbot
    // board_dispatch.rs）、本函数三处派发中止、RPC 送达失败分支、超时
    // sweep（autopilot.rs）。
    nemesis_taskstore::ledger::begin_run(
        &nemesis_taskstore::ledger::board_dispatch_run_id(&task_id),
        "board_dispatch",
        &issue.title,
        &target,
        serde_json::json!({ "issue_id": issue.id, "issue_number": issue.number }),
    );

    // 2. 登记派发绑定（peer_chat_callback 的写回路由键）+ 审计活动。
    //    原子占用闸（BUG-2 根修）：claim 返回 None = 并发路径（依赖闸
    //    补派 × 停车场 sweep 等）已占用该 issue → 本次 submit 的 task 诚实
    //    取消，不写行、不留幽灵 dispatched（幽灵行会永久占满 worker
    //    inflight，后续派发全部静默 deferred）。Some(generation) = 占用
    //    成功，代际号随下行 payload 带给 worker、写回时
    //    原样回声（写回闸据此拒绝旧代迟到回调覆盖新一代派发）。
    let dispatch_generation = match store.try_claim_dispatch(&task_id, issue.id, &target, actor) {
        Ok(Some(generation)) => generation,
        Ok(None) => {
            // 并发竞态取消远端 task（B1.6 接缝化：清理走 backend.cancel，
            // 不再穿透 trait 直达 cluster；bool = 是否真叫停在途任务，
            // 原样不消费）。
            let _ = backend.cancel(&task_id, "并发派发竞态：该 issue 已有进行中的派发");
            // 并发竞态取消收账。
            nemesis_taskstore::ledger::settle_run(
                &nemesis_taskstore::ledger::board_dispatch_run_id(&task_id),
                "cancelled",
                Some("并发派发竞态：该 issue 已有进行中的派发"),
            );
            return Err("该 issue 已有进行中的派发（并发派发竞态，本次派发已取消）".to_string());
        }
        Err(e) if e.starts_with(nemesis_board::TOUCH_MUTEX_REFUSAL_PREFIX) => {
            // R-9 触路径互斥拒绝（BUG-20261227-054）：claim 内核硬闸（check
            // +INSERT 同 conn 临界区，结构性免竞态）在预检窗口后撞上兄弟单
            // 在途 → 延后收口（cancel + settle）+ 延后账（按状态分臂，见
            // [`record_touch_deferral`]），返回带前缀 Err 由调用方分类。
            let _ = backend.cancel(&task_id, "R-9 触路径互斥：派发延后");
            nemesis_taskstore::ledger::settle_run(
                &nemesis_taskstore::ledger::board_dispatch_run_id(&task_id),
                "cancelled",
                Some(&e),
            );
            record_touch_deferral(store, &issue, &target, actor);
            return Err(e);
        }
        Err(e) => {
            // claim Err（DB 错误）：task 已铸（begin）+ 账本已开账——与
            // Ok(None) 竞态臂同等收口（cancel + settle），不留幽灵 task
            // 与永久 open run（BUG-20261202-008；此前 `?` 直接上抛，
            // 集群 task 在 TaskManager 挂死、账本 run 永不收口）。
            let _ = backend.cancel(&task_id, "claim 登记失败（DB 错误），派发中止");
            nemesis_taskstore::ledger::settle_run(
                &nemesis_taskstore::ledger::board_dispatch_run_id(&task_id),
                "cancelled",
                Some(&format!("claim 登记失败：{e}")),
            );
            return Err(e);
        }
    };

    // 3. 状态推进：→ in_progress（状态机转移，写 status_change 审计）。
    //    转移失败（人工同刻挪状态 / 竞态余波）→ 回滚本次 claim 的 dispatch
    //    行（置 failed）+ 取消 task——行生命周期与派发决策同生共死，不留
    //    幽灵 dispatched（BUG-2 对称彻底）。派发前快照（状态+指派）已在
    //    req 三件套随行——submit Err 走核心漏斗②臂按它回退。
    let issue = if issue.status != IssueStatus::InProgress {
        match store.transition_issue(issue.id, IssueStatus::InProgress, actor) {
            Ok(i) => i,
            Err(e) => {
                // B1.5 漏斗②臂：claim 后状态转移失败的统一回滚（行置 failed
                // + 账本收账）。集群侧追加远端 task 取消（效果面）——B1.6
                // 接缝化：清理走 backend.cancel（fail_task 语义透传）。
                funnel_abort_after_claim(store, &task_id, &format!("状态转移失败：{e}"));
                let _ = backend.cancel(&task_id, &format!("派发中止：状态转移失败（{e}）"));
                return Err(format!("派发中止：状态转移失败：{e}"));
            }
        }
    } else {
        issue
    };
    // 项目状态联动：项目绑定的单实际派出 → 项目 active → in_progress
    // （首派语义；已在 in_progress/completed 的项目不回退不重复触发）。
    link_project_on_dispatch(store, issue.project_id);

    // 派发即指派：派发目标落 assignee 字段。显式 target /
    // 匹配器 / 兜底 / 换节点重派四路都汇经本单一入口——此前派发只路由
    // 不回填，看板「指派」列在任务执行完仍显示未指派（字段与事实脱节）。
    // 已指向同一 worker 时跳过（幂等，防重复 activity）；回填失败不阻断
    // 派发（此刻派发已落定，字段只是显示层事实）——WARN 留痕。显式
    // issue.assign 语义不变，仍是人工指派入口。
    if (issue.assignee != Some(AssignmentType::Worker)
        || issue.assignee_id.as_deref() != Some(target.as_str()))
        && let Err(e) = store.assign_issue(
            issue.id,
            Some(AssignmentType::Worker),
            Some(target.to_string()),
            actor,
        )
    {
        tracing::warn!("[Board] 派发回填指派失败（不阻断派发）：{e}");
    }

    // 4. 受理第二段：档案基线前置推送（有项目单时，backend 内部）+
    //    wire 发车（B1.4 ① 收编：基线推送失败时 backend 自行 fail_task
    //    清理 + 返回 Err，核心统一走漏斗②臂回滚）。submit Err = 发车失败
    //    任务从未开始；submit Ok = 已受理——执行体内部异步推进（30s ACK
    //    漏斗原样在 backend 内），终态写回走漏斗①臂（worker write_back）。
    //    submit Err 臂不调 cluster.fail_task——本地 task 由 stale 安全网
    //    兜底（原 spawn funnel 同语义，零行为变更）。
    let issue_id = issue.id;
    let submit_req = DispatchRequest {
        // 派发代际号下行（worker 写回原样回声；旧 B 端不认识
        // 该键 = 回声缺席 = 写回闸放行，向后兼容）。
        generation: Some(dispatch_generation),
        ..req
    };
    // prev 三件套先于 submit 提取（submit 拿走 req 所有权；Err 臂的
    // 回滚目标用它——快照语义 = 派发前值，与原 spawn 闭包逐位对齐）。
    let prev_status = submit_req.prev_status;
    let prev_assignee = submit_req.prev_assignee;
    let prev_assignee_id = submit_req.prev_assignee_id.clone();
    let admission = match backend.submit(&task_id, submit_req) {
        Ok(a) => a,
        Err(e) => {
            return Err(handle_send_failure(
                store,
                issue_id,
                &task_id,
                prev_status,
                prev_assignee,
                prev_assignee_id,
                backend.id(),
                &e,
            ));
        }
    };

    // .5：注入计数只认实际发车的派发（BUG-20261221-037：原在 claim 前计数
    // ——竞态 Ok(None)/claim Err/transition 失败/submit Err 的未发车派发
    // 也加 use_count，违反「提交失败不计」注释契约；移到 submit Ok 后，
    // 任一失败路径零计数）。
    if !experience_ids.is_empty()
        && let Err(e) = store.mark_team_memory_used(&experience_ids)
    {
        tracing::warn!("[Board] team_memory use_count 更新失败（不影响派发）：{e}");
    }

    // C 里程碑 2（看板项目档案 goal）：派发落定 → records/NB-xx/
    // dispatch.md + timeline（起第 5 参填基线 commit——执行档案 merge
    // 的 base 对照锚；commit 由 backend submit 前置推送产出，无基线路径
    // = None 与现网一致）。失败不阻塞派发（writer 内部 WARN+审计）；存量
    // 项目静默跳过。POST-submit（B1.4 ⑤ 锁定序）：milestone 只消费
    // issue.number/title，不消费状态位——顺序后移零语义差。
    nemesis_board::archive_writer::write_dispatch_milestone(
        store,
        &issue,
        &target,
        &task_id,
        admission.baseline_commit.as_deref(),
    );

    // 派发成功 = 单据回到执行轨道（恢复动作之一）：归档停车档案
    // （重派场景的旧「待决策」徽标随之熄灭）。
    archive_handoff_best_effort(&issue.number);
    // 派发已落定（submit Ok + 里程碑已写）——视图组装是显示层事实，失败
    // 降级最小视图不回滚调用结果：`?` 上抛会让调用方误判派发失败（web
    // 手动派发报错、sweep/评审链空转计数），实际任务已派出
    //（BUG-20261202-009；与上方 assign_issue WARN 不阻断同原则）。
    let issue_view = issue_to_view(store, &issue).unwrap_or_else(|e| {
        tracing::warn!(
            "[Board] issue #{} 派发成功但视图组装失败（降级最小视图）：{e}",
            issue.number
        );
        serde_json::json!({
            "id": issue.id,
            "number": issue.number,
            "status": issue.status.as_str(),
            "title": issue.title,
            "view_degraded": true,
        })
    });
    Ok(serde_json::json!({
        "dispatched": true,
        "task_id": task_id,
        "issue": issue_view,
    }))
}

/// target=本地接收者单机本地派发（看板执行团队双档 B2）：`receiver` =
/// 本地接收者词（`self` = 通用子代理 / `expert:<slug>` = 专家子代理，
/// 词表与归一化见 [`parse_local_receiver`]；调用方是 [`dispatch_issue_core`]
/// 入口档位闸——本函数不再重复校验词表/档位）。五闸合一——闸门（estop/
/// 冲突冻结/状态/查重/计划）单一真相源 = [`dispatch_gates`]（与集群臂同
/// 源）；本函数承载账务链（经验注入 → attempt → prompt → 账本开账 →
/// claim(receiver) → 派发里程碑 → in_progress → 指派回填），只把「集群
/// RPC 发车」换成「本地执行器」。submit 失败 = 任务从未开始，走同款
/// 回滚（finish FAILED + 账本收口 + 状态/指派回退 + ⛔ SEND_FAILURE_MARK
/// 评论，sweep 按 MARK 前缀识别重试候选）。本地面无 push_dispatch_baseline
/// （对端收件箱协议）/无 canonical_peer_id（目标 = 接收者词）/无 remote
/// file 锚点闸（执行根在本机，file: 锚可达）——三处省略是本地形态的
/// 结构性差异，不是闸门缺口。[READ] 输入在场性闸**不在**省略之列
/// （NB-43：本地臂同过闸，输入缺席的拒派语义与执行根位置无关）。
pub fn dispatch_issue_local(
    store: &Arc<nemesis_board::store::BoardStore>,
    issue_id: i64,
    receiver: &str,
    actor: &Actor,
    review_feedback: Option<&str>,
) -> Result<serde_json::Value, String> {
    // B1.2：本地执行面 = 注册表中的 "local" backend（装配缺席 = 诚实
    // 拒绝，与旧 OnceLock 未装配同语义）。执行器预检保持在最前（B1.4 ⑥
    // fail-fast 统一位次）。
    let backend = crate::backend::execution_backend_by_id("local").ok_or_else(|| {
        format!("本地执行器未装配（网关未安装本地派发面），接收者「{receiver}」不可用")
    })?;

    // B1.4 五闸合一：五闸（estop/冲突冻结/状态/查重/计划）单一真相源 =
    // [`dispatch_gates`]，与集群臂同源（镜像两份自此合一；flow 显式本地
    // 接收者派发直入本函数，同过这份闸）。
    let issue = dispatch_gates(store, issue_id)?;

    // [READ] 输入在场性闸（NB-43 fail-closed，本地臂镜像集群臂）：项目单
    // 声明的输入路径在项目目录缺席 = 拒派。非项目单跳过（本地 worker 在
    // 主 workspace 执行，输入天然可达）。
    read_input_gate(store, &issue)?;

    let target = receiver;
    // .5：经验注入段在 prompt 组装前检索（镜像 core）。
    let (experience_section, experience_ids) = render_issue_experience_section(store, &issue);
    // 重派轮次 = 历史派发行数 + 1（镜像 core）。
    let dispatch_rows = store.list_dispatches(issue.id)?;
    let attempt_count = dispatch_rows.len() as u32;
    let attempt = (attempt_count > 0).then_some(attempt_count + 1);
    // 挑战确认/诱导段（挑战回路计划批 2/5，镜像 core）：入口关闭期廉价
    // 确认段优先（gate 生效时替代诱导段）；入口未关 / intent 已变 = 回落
    // 常规诱导段（轮次绑定最新派发行）。
    let challenge_nudge = cheap_confirm_section(store, &issue).or_else(|| {
        challenge_nudge_section(
            store,
            issue.id,
            dispatch_rows.last().map(|d| d.dispatched_at),
        )
    });
    let prompt = build_dispatch_prompt(
        &issue,
        render_dispatch_assets_section(store, issue.id)?.as_deref(),
        review_feedback,
        experience_section.as_deref(),
        attempt,
        challenge_nudge.as_deref(),
    );

    // 本地 task id：`local-` 前缀 + uuid（写回路由按 issue_dispatch 表的
    // task_id 匹配，前缀无路由语义，纯人读可辨）。B1.2：铸造移入 backend
    // `begin`（受理第一段——trait 契约：begin Err = 未受理，本地铸造
    // 不可失败，Err 直接上抛即无簿记需要清理）。prev 三件套随 req 下行
    // （submit Err → 统一漏斗②臂回滚目标；与集群臂同构）。
    let req = DispatchRequest {
        issue_id: issue.id,
        issue_number: issue.number.clone(),
        prompt: prompt.clone(),
        target: target.to_string(),
        generation: None,
        required_profession: issue.required_profession.clone(),
        project_id: issue.project_id,
        prev_status: issue.status,
        prev_assignee: issue.assignee,
        prev_assignee_id: issue.assignee_id.clone(),
        board_unattended: resolve_board_unattended(store, &issue),
    };
    let task_id = backend.begin(&req)?;

    // 派发账本开账（镜像 core；收口点 = 执行器写回终态 + 本函数
    // 两处派发中止）。
    nemesis_taskstore::ledger::begin_run(
        &nemesis_taskstore::ledger::board_dispatch_run_id(&task_id),
        "board_dispatch",
        &issue.title,
        target,
        serde_json::json!({ "issue_id": issue.id, "issue_number": issue.number }),
    );

    // 2. 原子占用闸（BUG-2 镜像 core；claim 目标 = 接收者词）。
    //    远端签名升级：bool → Option<i64>（代际号）；None = 已被占用
    //    → 竞态取消；Some(generation) 随执行器请求下行、写回时原样
    //    回声（写回闸拒绝旧代迟到回调——本地形态同一语义）。
    let dispatch_generation = match store.try_claim_dispatch(&task_id, issue.id, target, actor) {
        Ok(Some(generation)) => generation,
        Ok(None) => {
            nemesis_taskstore::ledger::settle_run(
                &nemesis_taskstore::ledger::board_dispatch_run_id(&task_id),
                "cancelled",
                Some("并发派发竞态：该 issue 已有进行中的派发"),
            );
            return Err("该 issue 已有进行中的派发（并发派发竞态，本次派发已取消）".to_string());
        }
        Err(e) if e.starts_with(nemesis_board::TOUCH_MUTEX_REFUSAL_PREFIX) => {
            // R-9 触路径互斥拒绝（BUG-20261227-054）：镜像 core 延后臂
            // （本地 task 纯铸造、未提交无叫停对象，无 cancel）。
            nemesis_taskstore::ledger::settle_run(
                &nemesis_taskstore::ledger::board_dispatch_run_id(&task_id),
                "cancelled",
                Some(&e),
            );
            record_touch_deferral(store, &issue, target, actor);
            return Err(e);
        }
        Err(e) => {
            // claim Err（DB 错误）：账本已开账——收口 settle（本地 task
            // 纯铸造、未提交无叫停对象，镜像 Ok(None) 竞态臂无 cancel；
            // BUG-20261202-008）。
            nemesis_taskstore::ledger::settle_run(
                &nemesis_taskstore::ledger::board_dispatch_run_id(&task_id),
                "cancelled",
                Some(&format!("claim 登记失败：{e}")),
            );
            return Err(e);
        }
    };

    // 3. 状态推进 + 指派回填（镜像 core；转移失败回滚 claim 的 dispatch
    //    行；prev 快照已在 req 随行，submit Err 走统一漏斗②臂）。
    let issue = if issue.status != IssueStatus::InProgress {
        match store.transition_issue(issue.id, IssueStatus::InProgress, actor) {
            Ok(i) => i,
            Err(e) => {
                // B1.5 漏斗②臂：claim 后状态转移失败的统一回滚（本地形态
                // 无远端任务，只回滚行 + 收账）。
                funnel_abort_after_claim(store, &task_id, &format!("状态转移失败：{e}"));
                return Err(format!("派发中止：状态转移失败：{e}"));
            }
        }
    } else {
        issue
    };
    link_project_on_dispatch(store, issue.project_id);
    if (issue.assignee != Some(AssignmentType::Worker)
        || issue.assignee_id.as_deref() != Some(target))
        && let Err(e) = store.assign_issue(
            issue.id,
            Some(AssignmentType::Worker),
            Some(target.to_string()),
            actor,
        )
    {
        tracing::warn!("[Board] 派发回填指派失败（不阻断派发）：{e}");
    }

    // 4. 受理第二段：wire 发车（本地总线；档案基线不适用 = None）。
    //    submit 同步面失败 = 任务从未开始 → 统一漏斗②臂（B1.4 ⑤：
    //    finish FAILED + settle + 回退 + ⛔ SEND_FAILURE_MARK 评论，
    //    sweep 重试候选识别前缀不变；此前本地臂内联镜像自此合一）。
    let submit_req = DispatchRequest {
        generation: Some(dispatch_generation),
        ..req
    };
    let prev_status = submit_req.prev_status;
    let prev_assignee = submit_req.prev_assignee;
    let prev_assignee_id = submit_req.prev_assignee_id.clone();
    let admission = match backend.submit(&task_id, submit_req) {
        Ok(a) => a,
        Err(e) => {
            return Err(handle_send_failure(
                store,
                issue.id,
                &task_id,
                prev_status,
                prev_assignee,
                prev_assignee_id,
                backend.id(),
                &e,
            ));
        }
    };

    // .5：注入计数只认实际发车的派发（BUG-20261221-037 镜像 core——
    // submit Ok 后计数，失败路径零计数）。
    if !experience_ids.is_empty()
        && let Err(e) = store.mark_team_memory_used(&experience_ids)
    {
        tracing::warn!("[Board] team_memory use_count 更新失败（不影响派发）：{e}");
    }

    // C 里程碑 2（镜像 core；POST-submit；本地形态无基线 → None）。
    nemesis_board::archive_writer::write_dispatch_milestone(
        store,
        &issue,
        target,
        &task_id,
        admission.baseline_commit.as_deref(),
    );

    // 派发成功 = 单据回到执行轨道（镜像 core）。
    archive_handoff_best_effort(&issue.number);
    tracing::info!(
        "[Board] 本地派发落定：issue #{} → {target}（task {task_id}）",
        issue.number
    );
    // 视图组装降级（镜像 core；BUG-20261202-009）。
    let issue_view = issue_to_view(store, &issue).unwrap_or_else(|e| {
        tracing::warn!(
            "[Board] issue #{} 本地派发成功但视图组装失败（降级最小视图）：{e}",
            issue.number
        );
        serde_json::json!({
            "id": issue.id,
            "number": issue.number,
            "status": issue.status.as_str(),
            "title": issue.title,
            "view_degraded": true,
        })
    });
    Ok(serde_json::json!({
        "dispatched": true,
        "task_id": task_id,
        "issue": issue_view,
    }))
}

/// flow 导入单的派发**内核**（flow 引擎模板 land 步建单后的自动派发）。
/// 目标解析阶梯 = 显式 `target`（模板钉住，不在线诚实停车不换人）→
/// 匹配器硬条件 → 兜底松弛（board.dispatch_fallback）→ None = ⏸ 系统
/// 评论停车（sweep/停车场/announce 既有触发器接管恢复）。派发失败不回滚
/// 导入：warn + ⛔ 评论留痕（与 auto_dispatch_with_config 同语义）。返回
/// 是否实际派发。
///
/// 混源形态（③-c-2）：候选池与执行面解析都留在装配侧——`candidates`
/// = 在线节点投影（集群形态 matcher_candidates；本地单机 = 空或含 self
/// 投影），`backend_of` = 目标名 → 执行面（集群形态
/// resolve_remote_backend；None 目标在 [`dispatch_issue_core`] 诚实报
/// 集群未运行）。原 `cluster: None → warn 留 backlog` 臂属于装配语义，
/// 留在 web 薄壳（零语义，见该壳注释）。
/// flow 模板 target 一等声明落 issue 行（BUG-20261206-082 面 2）：指派 =
/// Worker(声明词)；`cluster_tier` = 声明词是集群节点名时另落显式集群档
/// （节点名是集群概念，声明自身携带档位意志——默认本地档下派发核心档位
/// 闸恒冲突，钉住的单永远派不出去）。落档让停车进池后的 sweep 分流
/// （[`dispatch_subissue_auto_core`] 显式指派臂）钉住同一目标，pinned
/// 语义跨 sweep 保留。best-effort：落档失败不阻塞派发（WARN 留痕；派发
/// 成功路径 core 自身有同值指派回填，幂等）。
fn persist_flow_target_pin(
    store: &Arc<nemesis_board::store::BoardStore>,
    issue: &nemesis_board::Issue,
    assignee_id: &str,
    cluster_tier: bool,
    actor: &Actor,
) {
    if cluster_tier
        && let Err(e) = store.set_issue_execution(issue.id, Some(ExecutionTier::Cluster), actor)
    {
        tracing::warn!(
            "[Board] flow target 档位落档失败 issue={}（不阻塞派发）：{e}",
            issue.id
        );
    }
    if let Err(e) = store.assign_issue(
        issue.id,
        Some(AssignmentType::Worker),
        Some(assignee_id.to_string()),
        actor,
    ) {
        tracing::warn!(
            "[Board] flow target 指派落档失败 issue={}（不阻塞派发）：{e}",
            issue.id
        );
    }
}

pub fn dispatch_issue_for_flow_core(
    store: &Arc<nemesis_board::store::BoardStore>,
    candidates: &[nemesis_board::PeerCandidate],
    backend_of: &dyn Fn(&str) -> Option<Arc<dyn ExecutionBackend>>,
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    issue: &nemesis_board::Issue,
    explicit_target: Option<&str>,
    actor: &Actor,
) -> bool {
    let pinned = explicit_target
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string());
    // 本地接收者形态钉住（self / expert:<slug>，词表判定
    // [`parse_local_receiver`]）：走 [`dispatch_issue_core`] 入口（档位闸
    // + 本地执行面单点）——本地档照常执行（self 不是集群概念，集群
    // RPC-loopback-to-self 仍以显式节点名/id 达成）；集群档钉本地词 =
    // 档位冲突 Err → 下方 ⛔ 评论臂留痕（语义与手动派发同源）。分支置于
    // 候选池解析之前。声明落档（BUG-20261206-082 面 2）：本地词落指派行
    // （档位不动——默认本地档即语义），停车进池后 sweep 分流经
    // [`dispatch_subissue_auto_core`] 显式指派臂钉住同一接收者。
    let pinned_local = pinned
        .as_deref()
        .filter(|t| parse_local_receiver(t).is_some())
        .map(str::to_string);
    if let Some(word) = pinned_local {
        persist_flow_target_pin(store, issue, &word, false, actor);
        return match dispatch_issue_core(store, backend_of(&word), issue.id, &word, actor, None) {
            Ok(_) => {
                tracing::info!(
                    "[Board] flow auto-dispatch: issue #{} → {word}（本地执行）",
                    issue.number
                );
                true
            }
            Err(e) => {
                tracing::warn!(
                    "[Board] flow auto-dispatch failed for issue #{}: {e}",
                    issue.number
                );
                if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                    issue_id: issue.id,
                    author: nemesis_board::Actor::system("board"),
                    content: format!("⛔ flow 导入自动派发失败：{e}"),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                }) {
                    tracing::warn!(
                        "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                        issue.id
                    );
                }
                false
            }
        };
    }
    // 节点名钉住落档（BUG-20261206-082 面 2）：显式集群档 + 指派落行——
    // 不落档则停车进池后 sweep 重派丢钉住（matcher 任意选节点）。
    if let Some(node) = pinned.as_deref() {
        persist_flow_target_pin(store, issue, node, true, actor);
    }
    // 无钉住目标解析（BUG-20261206-082 面 3）：档位分臂对齐
    // [`dispatch_subissue_auto_core`]——本地档（默认）= 本地 self 执行
    // （匹配器/兜底阶梯是集群档专属；自动选型绝不能产出注定被档位闸拒绝
    // 的集群目标）；集群档照走匹配 > 兜底阶梯（兜底命中带三件套：标签
    // 授予 + ⚠ 评论，面 4，与 auto_core 兜底臂同源语义）。
    let target = pinned.or_else(|| {
        let tier = store
            .effective_execution(issue)
            .map(|(t, _)| t)
            .unwrap_or(ExecutionTier::Local);
        if tier == ExecutionTier::Local {
            return Some("self".to_string());
        }
        pick_target_by_matcher(store, candidates, issue).or_else(|| {
            pick_fallback_target(board_cfg, store, candidates, issue).map(|(fb_target, reason)| {
                // E（goal）同族：标签授予——把 relaxed 掉的缺失标签授予
                // 目标节点（board_meta 台账；同类后续任务正常匹配）。
                let granted_new = store
                    .grant_tags_to_node(&fb_target, &issue.required_tags)
                    .unwrap_or_default();
                let grant_note = if granted_new.is_empty() {
                    String::new()
                } else {
                    format!("；已授予标签 [{}]", granted_new.join(","))
                };
                if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                    issue_id: issue.id,
                    author: nemesis_board::Actor::system("board"),
                    content: format!(
                        "⚠ 无人匹配（角色/标签要求）：{reason}，flow 导入按兜底策略派给 {fb_target}（board.dispatch.fallback）{grant_note}"
                    ),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                }) {
                    tracing::warn!(
                        "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                        issue.id
                    );
                }
                fb_target
            })
        })
    });
    let Some(target) = target else {
        // 停车评论必须带 PARK_NOTICE_MARK（BUG-20261206-082 面 1）：park
        // 池准入 = origin planner 或系统评论含该标记——flow 单 origin 是
        // 模板声明渲染，评论缺标记 = 永不进池，「等待节点上线由 sweep
        // 承接」是假承诺。去重同 auto_core（末条系统评论已含标记不重落）。
        let already_noted = store
            .last_system_comment(issue.id)
            .ok()
            .flatten()
            .map(|c| c.contains(PARK_NOTICE_MARK))
            .unwrap_or(false);
        if !already_noted {
            let msg = "⏸ 自动派发暂缓：flow 导入无匹配节点（职能/能力/兜底均未命中）；节点上线后系统自动重试，也可手动指派节点后派发";
            tracing::info!("[Board] flow issue #{}: {msg}", issue.number);
            if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: issue.id,
                author: nemesis_board::Actor::system("board"),
                content: msg.to_string(),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    issue.id
                );
            }
        }
        return false;
    };
    // 容量问询闸（BUG-20261206-082 面 4c，对齐 auto_core B1.4 ④）：目标
    // 在途满载不派、停车留池——flow 单无 planner origin，评论必须带
    // PARK_NOTICE_MARK 才能进 park 池被 sweep 承接（与 INFLIGHT_NOTICE_MARK
    // 信息合并落一条评论）。cap=0（backend 缺席/不限投影）恒放行。
    let cap = backend_of(&target)
        .and_then(|b| b.max_inflight(&target))
        .map(i64::from)
        .unwrap_or(0);
    let load = store.count_active_dispatch_by_worker().unwrap_or_default();
    if inflight_full(&load, &target, cap) {
        let already_noted = store
            .last_system_comment(issue.id)
            .ok()
            .flatten()
            .map(|c| c.contains(INFLIGHT_NOTICE_MARK))
            .unwrap_or(false);
        if !already_noted
            && let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: issue.id,
                author: nemesis_board::Actor::system("board"),
                content: format!(
                    "⏸ {PARK_NOTICE_MARK}：{INFLIGHT_NOTICE_MARK}（{target} 在途 {inflight}/{cap}），节点空闲或新节点上线后自动重试",
                    inflight = load.get(&target).copied().unwrap_or(0),
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            })
        {
            tracing::warn!(
                "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                issue.id
            );
        }
        return false;
    }
    match dispatch_issue_core(store, backend_of(&target), issue.id, &target, actor, None) {
        Ok(_) => {
            tracing::info!(
                "[Board] flow auto-dispatch: issue #{} → {target}",
                issue.number
            );
            true
        }
        Err(e) => {
            tracing::warn!(
                "[Board] flow auto-dispatch failed for issue #{}: {e}",
                issue.number
            );
            if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: issue.id,
                author: nemesis_board::Actor::system("board"),
                content: format!("⛔ flow 导入自动派发失败：{e}"),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    issue.id
                );
            }
            false
        }
    }
}

/// 自动派发决策进程级串行锁（BUG-20261226-050）：所有自动派发触发源
/// （confirm 发车波 / 依赖闸补派 / 停车场 sweep 三路 / 评审链重派臂 /
/// autopilot auto_plan / requirement_dev 编排臂）都汇入
/// [`dispatch_subissue_auto_core`]，锁在该单点获取 = 决策段（状态/在途/
/// 依赖/父单/R-9 预检 + 目标解析）到 `try_claim_dispatch` 原子落账全程
/// 串行。R-9 touch 互斥闸与 inflight 准入闸都是**预检读**——本锁收口前，
/// 跨触发源并发（如 confirm 波 × sweep 落定释放波同刻触发）会让两个同父
/// 冲突单同时通过 R-9 读、双双派出，恰好复现 R-9 立闸要防的害（多
/// worker 并发写同一路径互相覆盖）。同单双派一面已由 `try_claim_dispatch`
/// 原子化封死（BUG-2 同族）；跨单面此前只有本锁覆盖 sweep 族
/// （前身 `PARK_SWEEP_LOCK`，③-d 引入时其余触发源尚未汇入），汇入后
/// 语义升级为全触发源串行、随迁至此单点。人工 `issue.dispatch` 不经此锁
/// （人工优先，同单双派仍由 claim 原子闸兜底）；flow 臂
/// （`dispatch_issue_for_flow_core`）无父单无 R-9 面，不持锁。同步锁即可
/// ——决策体全同步（SQLite + backend begin/submit 同步调用），常态持锁
/// 毫秒级；**例外**：档案基线转移（write_side_handoff 内 block_in_place
/// 打包）可在持锁下跑秒级~分钟级，此窗口内其余触发源排队等待（正确性
/// 优先，档案导出另有独立线程，不放大此锁）；poison 恢复沿用
/// `unwrap_or_else(into_inner)` 惯例。
static AUTO_DISPATCH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 子单自动派发**内核**（依赖闸 + 匹配器选节点；confirm 派发波、补派
/// 触发器与停车场 sweep 共用的统一定义）。返回：`Ok(Some(out))` 已派出；
/// `Ok(None)` 暂缓（非待派状态 / 已有在途派发 / 依赖未满足 / 无匹配节点）；
/// `Err` 硬错误（派发核心失败）。
///
/// `notify_park`：无匹配节点停车时是否做通知性动作（⏸ 系统评论去重落 +
/// 父单受阻联动）。发车波/补派触发器 = true；停车场 sweep 周期重试 =
/// false（静默，不因反复重试刷评论）。
///
/// 混源形态（③-c-2）：候选池/执行面解析留装配侧（同
/// [`dispatch_issue_for_flow_core`]）。原 `cluster: None → Err（集群未
/// 运行，无法自动派发）` 臂收敛为「候选池空 = 自然停车」（生产恒
/// Some+注册，None 仅测试形态；文案负例无断言依赖，台账裁定收敛）。
pub fn dispatch_subissue_auto_core(
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    store: &Arc<nemesis_board::store::BoardStore>,
    candidates: &[nemesis_board::PeerCandidate],
    backend_of: &dyn Fn(&str) -> Option<Arc<dyn ExecutionBackend>>,
    experts: &[crate::expert_match::LocalExpertCandidate],
    issue_id: i64,
    actor: &Actor,
    notify_park: bool,
) -> Result<Option<serde_json::Value>, String> {
    // BUG-20261226-050：决策段全程持锁——R-9 touch 互斥与 inflight 准入
    // 都是预检读，跨触发源并发窗口（confirm 波 × sweep × 补派 × 评审重派）
    // 会让同父冲突单双双过闸派出；串行闸收口在所有自动派发必经的此单点
    // （语义与权衡详见 AUTO_DISPATCH_LOCK 声明处注释）。
    let _serial = AUTO_DISPATCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let issue = store.get_issue(issue_id)?;

    // 状态闸：只自动派待派态（planner 产物落 backlog；用户预排的 todo
    // 也算）。在途/已收口/阻塞的单不动。
    if !matches!(issue.status, IssueStatus::Backlog | IssueStatus::Todo) {
        return Ok(None);
    }
    // 已有在途派发（人工先派过）→ 不重复。
    if store.has_active_dispatch(issue.id)? {
        return Ok(None);
    }
    // 依赖闸：全部依赖 done 才派；否则留待补派触发器。
    for dep_id in store.dependencies_of(issue.id)? {
        if store.get_issue(dep_id)?.status != IssueStatus::Done {
            return Ok(None);
        }
    }
    // 父单存活闸（F）：父单已取消 = 任务线已死，本单不再派出——
    // 否则补派触发器/停车场 sweep 会在父单死后继续派子单空烧 token。
    //（reopen 侧同款校验：父单 cancelled 的子单不可单独复活。）
    if let Some(pid) = issue.parent_issue_id
        && store
            .get_issue(pid)
            .map(|p| p.status == IssueStatus::Cancelled)
            .unwrap_or(false)
    {
        return Ok(None);
    }

    // R-9（goal）touch_paths 互斥：本单声明的写路径与「同父在途单」的
    // 写路径相交 → 本波不派（静默延后，下一触发波重估）——防多 worker 并发
    // 写同一路径互相覆盖。无声明（空 [TOUCH]）不拦。判定谓词单点下沉
    // store（BUG-20261227-054：claim 内核同谓词硬闸兜底所有直派臂；
    // 此处预检只是提前省一次 begin/claim 往返，不再是唯一防线）。
    if matches!(store.has_touch_mutex_conflict(issue.id), Ok(true)) {
        return Ok(None); // 静默延后（与依赖闸同风格）
    }

    // 档位预检（看板执行团队双档 B2）：生效档 = 显式 > 项目档 > 默认本地
    // （[`nemesis_board::BoardStore::effective_execution`] 单一解析点）。
    // 显式指派与档位交叉冲突 loud 拒绝（本地档指派集群节点 / 集群档指派
    // 本地词）——与 [`dispatch_issue_core`] 入口闸同语义，此处前置拦在
    // 自动波：Err 由触发器纪律处置（发车波冒泡 ⛔ / sweep 留池退避），不
    // 悄悄换道。
    let (effective_tier, tier_source) = store.effective_execution(&issue)?;
    if let (Some(AssignmentType::Worker), Some(wid)) = (&issue.assignee, &issue.assignee_id) {
        let is_local_form = parse_local_receiver(wid).is_some();
        if effective_tier == ExecutionTier::Local && !is_local_form {
            return Err(format!(
                "档位冲突：单据生效档位为本地档（{tier_source}），显式指派「{wid}」不是本地接收者（self = 通用子代理；expert:<slug> = 专家子代理）——请改指派或把单据/项目改到集群档"
            ));
        }
        if effective_tier == ExecutionTier::Cluster && is_local_form {
            return Err(format!(
                "档位冲突：单据生效档位为集群档（{tier_source}），显式指派「{wid}」是本地档形态（self/expert:*）——请改指派为集群节点或把单据/项目改回本地档"
            ));
        }
    }

    // 目标解析：本地档 = 显式指派（本地词，预检已保证形态）> 专家自动
    // 阶梯（专家自动阶梯计划；config 键 board.expert_auto 缺省 true——
    // 名册投影跑 L1 双匹配 → L2 profession → L3 tags 词面，全灭落
    // "self"；键关 / 名册空【含专家模式关——投影面已归零】= 直跳 self
    // 旧行为。命中/全灭均落 🎯/📐 系统评论留痕，失败不反噬派发——与
    // 兜底 ⚠ 评论同纪律）；集群档 = 显式 worker 指派 > 匹配器 > 兜底
    // 开关（阶梯原样，集群档 matcher 语义不动——计划：阶梯对集群档不
    // 直接生效）。
    let target = if effective_tier == ExecutionTier::Local {
        match (&issue.assignee, &issue.assignee_id) {
            (Some(AssignmentType::Worker), Some(wid)) => wid.clone(),
            _ => {
                let expert_auto = board_cfg.is_none_or(|c| c.expert_auto);
                if !expert_auto || experts.is_empty() {
                    "self".to_string()
                } else {
                    let outcome = crate::expert_match::match_expert_ladder(
                        issue.required_profession.as_deref(),
                        &issue.required_tags,
                        experts,
                    );
                    // 评论去重（BUG-20261217-031）：🎯/📐 与 ⏸/⚠ 同纪律
                    // ——target 解析在执行闸之前，执行器缺席/begin 失败的
                    // 停车单 sweep 每 tick 重走 ladder，无去重 = 每 20s
                    // 重打一条刷屏。本单已有**同形**结论（🎯 命中形 / 📐
                    // 全灭形）→ 跳过；形别变化（名册/要求变化）照打新评论。
                    let hit = outcome.target.is_some();
                    let already_noted = store
                        .list_comments(issue.id)
                        .unwrap_or_default()
                        .iter()
                        .any(|c| {
                            c.ctype == nemesis_board::CommentType::System
                                && (hit && c.content.contains("🎯 专家定向")
                                    || !hit && c.content.contains("📐 专家阶梯全未命中"))
                        });
                    if !already_noted
                        && let Err(ce) = store.add_comment(nemesis_board::NewComment {
                            issue_id: issue.id,
                            author: nemesis_board::Actor::system("board"),
                            content: outcome.render_comment(
                                issue.required_profession.as_deref(),
                                &issue.required_tags,
                            ),
                            parent_id: None,
                            ctype: nemesis_board::CommentType::System,
                        })
                    {
                        tracing::warn!(
                            "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                            issue.id
                        );
                    }
                    outcome.target.unwrap_or_else(|| "self".to_string())
                }
            }
        }
    } else {
        match (&issue.assignee, &issue.assignee_id) {
            (Some(AssignmentType::Worker), Some(wid)) => wid.clone(),
            _ => match pick_target_by_matcher(store, candidates, &issue) {
                Some(t) => t,
                None => {
                    // （goal）：匹配失败明细——要求 vs 每个候选差什么
                    // （与 rank_peers 同语义：role 精确、tags 交集非空）。
                    // 候选取装配侧投影单一入口（BUG-20261115-001：
                    // 明细与决策面同源，含授予标签合并）。
                    let detail = match_failure_detail(&issue, candidates); // 兜底开关（集群完备性）：无人匹配但任务必须
                    // 做下去——按配置兜底派给候选节点（派发前 ⚠ 评论留痕；
                    // 与 ⏸ 停车评论是不同语义）。⚠ 同样过 sweep 重试循环
                    // （fallback 派出 begin 失败 → 停车 → 每 tick 重走），
                    // 同 target 结论去重（BUG-20261217-031 横向扫）；target
                    // 变化（候选池变化）照打新评论。
                    if let Some((fb_target, reason)) =
                        pick_fallback_target(board_cfg, store, candidates, &issue)
                    {
                        // E（goal）：标签授予——把 relaxed 掉的缺失标签
                        // 授予目标节点（board_meta 台账；同类后续任务正常匹配，
                        // 降级路径越走越少）。
                        let granted_new = store
                            .grant_tags_to_node(&fb_target, &issue.required_tags)
                            .unwrap_or_default();
                        let grant_note = if granted_new.is_empty() {
                            String::new()
                        } else {
                            format!("；已授予标签 [{}]", granted_new.join(","))
                        };
                        let already_warned = store
                            .list_comments(issue.id)
                            .unwrap_or_default()
                            .iter()
                            .any(|c| {
                                c.ctype == nemesis_board::CommentType::System
                                    && c.content.contains("⚠ 无人匹配")
                                    && c.content.contains(&format!("派给 {fb_target}"))
                            });
                        if !already_warned
                            && let Err(ce) = store.add_comment(nemesis_board::NewComment {
                                issue_id: issue.id,
                                author: nemesis_board::Actor::system("board"),
                                content: format!(
                                    "⚠ 无人匹配（角色/标签要求）：{reason}，按兜底策略派给 {fb_target}（board.dispatch.fallback）{grant_note}"
                                ),
                                parent_id: None,
                                ctype: nemesis_board::CommentType::System,
                            })
                        {
                            tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
                        }
                        fb_target
                    } else {
                        // 诚实留痕：不悄悄留 backlog。sweep 静默路径（!notify_park）
                        // 不落评论不动父单。：评论附匹配明细（差什么一眼可）。
                        if notify_park {
                            // 去重：最后一条 system 评论已是暂缓说明 → 不重复落。
                            let already_noted = store
                                .last_system_comment(issue.id)
                                .ok()
                                .flatten()
                                .map(|c| c.contains(PARK_NOTICE_MARK))
                                .unwrap_or(false);
                            if !already_noted {
                                // 修复6：停车评论补救指引——required_backend
                                // 非空（= 后端闸在单上；process 已在 parse/
                                // confirm 归一为空串，这里非空即 vm 类闸值）
                                // 时附后端闸补救路径：worker 热宣告同值
                                // backend 后 announce 周期内自动重试派发。
                                let backend_need = issue
                                    .required_backend
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let backend_hint = backend_need
                                    .map(|need| {
                                        format!(
                                            "若为后端闸（需求 {need}）：worker 侧 `node.update_identity {{\"runtime_backend\":\"{need}\"}}` 热宣告后 30s 内自动重试派发。"
                                        )
                                    })
                                    .unwrap_or_default();
                                store.add_comment(nemesis_board::NewComment {
                                issue_id: issue.id,
                                author: nemesis_board::Actor::system("board"),
                                content: format!(
                                    "⏸ {PARK_NOTICE_MARK}：当前在线节点无可匹配（角色/标签）节点；节点上线或要求调整后系统会自动重试，也可手动指派节点后派发。{backend_hint}匹配明细：{detail}"
                                ),
                                parent_id: None,
                                ctype: nemesis_board::CommentType::System,
                            })?;
                                // U-A：首次停车落现场档案（去重闸同款——只
                                // 首次写，sweep 重扫不覆写）。
                                write_side_handoff(
                                    store,
                                    &issue,
                                    "no_match",
                                    "retry",
                                    format!(
                                        "无在线节点满足角色/标签要求：上线合格节点后停车场 sweep 自动重派，或手动指派节点后派发。匹配明细：{detail}"
                                    ),
                                    "issue.dispatch（number=NB-x，可带 target 手动指派）；或等 sweep 自动重试",
                                    serde_json::json!({
                                        "required_role": issue.required_role,
                                        "required_tags": issue.required_tags,
                                        "required_profession": issue.required_profession,
                                    }),
                                    vec![serde_json::json!({
                                        "action": "match",
                                        "result": detail,
                                    })],
                                );
                            }
                            // 可见性：整条链都在等节点 → 父单转 blocked 显形。
                            mark_parent_blocked_if_stalled(store, &issue, actor);
                        }
                        return Ok(None);
                    }
                }
            },
        }
    };

    // 身份口径统一：target 归一化为节点 id（与账本 worker_id / worker 上报
    // 身份 _rpc.from 同形态；负载表键随之统一，防同一 worker 名字/id
    // 双键分裂计数）。双身份失配第三处落点。B1.6 接缝化：归一经
    // backend.canonical_target（集群形态委托 canonical_peer_id）。
    let target = backend_of(&target)
        .and_then(|b| b.canonical_target(&target))
        .unwrap_or(target);

    // （goal）派发准入控制：目标 worker 在途派发数达上限 → 本单不派、
    // 留 backlog——新节点上线后 sweep 自然承接（防「同波多就绪单全挤单
    // worker、后上线的设备接不到活」）。B1.4 ④：cap 改走 backend 容量
    // 问询（集群 backend 接 config 读数，config 缺席 = 1；None = 不限
    // 投影为 cap=0）。0 = 不限（旧行为）。同款
    // 去重（独立 INFLIGHT_NOTICE_MARK）+ 父单受阻联动。
    let cap = backend_of(&target)
        .and_then(|b| b.max_inflight(&target))
        .map(i64::from)
        .unwrap_or(0);
    let load = store.count_active_dispatch_by_worker().unwrap_or_default();
    if inflight_full(&load, &target, cap) {
        let already_noted = store
            .last_system_comment(issue.id)
            .ok()
            .flatten()
            .map(|c| c.contains(INFLIGHT_NOTICE_MARK))
            .unwrap_or(false);
        if notify_park
            && !already_noted
            && let Err(ce) = store.add_comment(nemesis_board::NewComment {
                issue_id: issue.id,
                author: nemesis_board::Actor::system("board"),
                content: format!(
                    "⏸ {INFLIGHT_NOTICE_MARK}（{target} 在途 {inflight}/{cap}）：节点空闲或新节点上线后自动重试",
                    inflight = load.get(&target).copied().unwrap_or(0),
                    cap = cap
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            })
        {
            tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
        }
        mark_parent_blocked_if_stalled(store, &issue, actor);
        return Ok(None);
    }

    let out = dispatch_issue_core(store, backend_of(&target), issue.id, &target, actor, None)?;

    // 父单联动：首张子单派出 → 父单 backlog/todo/blocked → in_progress
    //（blocked 来自停车联动，状态机 blocked→in_progress 合法）。
    if let Some(pid) = issue.parent_issue_id
        && let Ok(parent) = store.get_issue(pid)
        && matches!(
            parent.status,
            IssueStatus::Backlog | IssueStatus::Todo | IssueStatus::Blocked
        )
    {
        // 父单联动 best-effort：并发双派窗口内两路都读到 Todo、都过闸，
        // 第二个 transition（InProgress→InProgress）被状态机拒绝——此时
        // 本单派发已成功，联动失败不得用 `?` 反噬整个派发结果（否则
        // 调用方按派发失败重试=同单双派风险）。降级 warn 留痕。
        if let Err(e) = store.transition_issue(pid, IssueStatus::InProgress, actor) {
            tracing::warn!(
                "[Board] 父单联动转 in_progress 失败（并发窗口/状态机拒绝）parent={pid} issue={} err={e}",
                issue.id
            );
        }
    }
    Ok(Some(out))
}

// ===== ③-d 停车场 sweep + 送达失败自动重试（web sweep_parked_dispatches
// 家族核心化；编排本体纯移动零语义，装配面解析换形见各注释）=====

/// 停车场 sweep + 送达失败自动重试的可测内核（web `sweep_parked_dispatches`
/// 家族的核心化形态，③-d；编排本体纯移动零语义）：board 配置显式入参
/// （测试不碰进程级全局单例），候选池/执行面解析留装配侧（同
/// [`dispatch_subissue_auto_core`] 的薄层分工），LLM 端点封存态由装配侧
/// 现场求值传入（`llm_frozen`——core 零 web 依赖）。`notify_park` 透传给
/// [`dispatch_subissue_auto_core`]。触发源级串行由 [`AUTO_DISPATCH_LOCK`]
/// 在 [`dispatch_subissue_auto_core`] 单点承担（BUG-20261226-050：原先
/// `PARK_SWEEP_LOCK` 只串行 sweep 三路，与 confirm 波/补派/评审重派并发
/// 时 R-9 预检读存在竞态窗口）；本体的候选枚举是快照读，逐候选决策在
/// 锁内新态复检（既有 fresh re-check 语义不变）。返回
/// `(候选数, 派出数, 失败数)`（观测用）。
pub fn sweep_parked_dispatches_core(
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    store: &Arc<nemesis_board::store::BoardStore>,
    candidates: &[nemesis_board::PeerCandidate],
    backend_of: &dyn Fn(&str) -> Option<Arc<dyn ExecutionBackend>>,
    experts: &[crate::expert_match::LocalExpertCandidate],
    llm_frozen: bool,
    actor: &Actor,
    notify_park: bool,
) -> (usize, usize, usize) {
    // EST-02（横扫加固）：estop 生效中 sweep 短路——派发核心
    // 的 estop 闸本会逐单拒绝，这里提前收敛，避免 20s 周期对全部停车候选
    // 的无效报错 churn。release 后（resume watcher / 定时器）自然恢复。
    if board_estop_engaged() {
        return (0, 0, 0);
    }
    // U-B：LLM 端点不可用封存中——派发重试 sweep 短路（worker 与
    // master 共享端点，发车必然烧在不可用端点上；恢复后 sweep 自然续跑，
    // 停车候选语义不变）。
    if llm_frozen {
        tracing::debug!("[Board] 停车场 sweep 短路：LLM 端点不可用封存中");
        return (0, 0, 0);
    }
    let park_ids = match store.list_dispatch_park_candidates() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("[Board] 停车场 sweep 候选查询失败：{e}");
            return (0, 0, 0);
        }
    };
    let mut dispatched = 0usize;
    let mut failed = 0usize;
    for id in &park_ids {
        match dispatch_subissue_auto_core(
            board_cfg,
            store,
            candidates,
            backend_of,
            experts,
            *id,
            actor,
            notify_park,
        ) {
            Ok(Some(_)) => dispatched += 1,
            Ok(None) => {}
            Err(e) => {
                failed += 1;
                tracing::warn!("[Board] 停车场 sweep 派发 issue {id} 失败：{e}");
            }
        }
    }
    // 送达失败自动重试——待派态或 in_review 且最后一条
    // system 评论是 ⛔ 送达失败标记且最新派发行 state=failed 的单进入重试
    // 池（评论 + 派发行账本双闸，gateway 重启不丢退避进度）。池含 in_review：
    // 评审 FAIL 自动重派绕过 backlog/todo 状态闸，issue 带 in_review 直进
    // dispatch_issue_core，送达失败回滚也回 in_review——只捞 backlog/todo
    // 会漏掉该形态（复检批补：原始事故形状）。账本闸（多角度审计批）：
    // 成功交付只写 Delivery/Comment 评论不写 system 评论——无账本闸则旧 ⛔
    // 标记仍是最后一条 system 评论，交付后 in_review 立即重新入池，评审进行
    // 中被重派（乒乓循环）。
    // 闸序：重试预算（board.budget.max_send_retries 默认 5；超限 → 🛑 转人工
    // 评论，落盘即出池）→ 退避（1m→2m→4m…封顶 30m，从末次失败时刻起算）→
    // 执行器按状态分流：backlog/todo 走 dispatch_subissue_auto（完整松弛
    // 阶梯+停车路径）；in_review 走 dispatch_issue_core 直派（重派目标=末次
    // worker 在线则原地重试，否则在线候选首选；无可用节点——file: 锚点拓扑
    // 死锁 ⏸ 出池转人工，全员离线 debug 留池）。上一轮 park 候选已先跑完
    // （顺序执行）：派出的单已 in_progress，不会在本池重复出现。
    let mut considered = park_ids.len();
    match store.list_send_failure_candidates(nemesis_board::SEND_FAILURE_MARK) {
        Ok(send_fails) => {
            // R-9 延后池并入重试循环（BUG-20261227-054）：延后候选合成
            // (attempts=0, last_fail=0) 行——0 天然绕过 🛑 预算闸与退避闸
            //（backoff(0)=0），复用 in_review 臂的重派主体（同目标优先 +
            // 差距意见找回），零主体复制；快照 status 投影 in_review（新鲜
            // 状态复核照常在循环头做）。与 ⛔ 池的候选重叠时以 ⛔ 行为准
            //（⛔ 池有真实 attempts/退避时刻；两池同占只是标记写入与查询
            // 之间的瞬态）。
            let mut rows: Vec<(i64, u32, i64, String, Option<String>)> = send_fails
                .into_iter()
                .map(|(id, attempts, last_fail, st)| (id, attempts, last_fail, st, None))
                .collect();
            match store.list_touch_deferred_candidates(
                nemesis_board::TOUCH_DEFER_MARK,
                TOUCH_RETRY_PAUSE_MARK,
            ) {
                Ok(deferred) => {
                    for (id, content) in deferred {
                        if rows.iter().any(|(rid, ..)| *rid == id) {
                            continue;
                        }
                        rows.push((
                            id,
                            0,
                            0,
                            IssueStatus::InReview.as_str().to_string(),
                            touch_defer_target_from_comment(&content),
                        ));
                    }
                }
                Err(e) => tracing::warn!("[Board] R-9 延后候选查询失败：{e}"),
            }
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            // 重试预算（多角度审计-13，替换旧 max_total_redispatch
            // 挪用）：专用键 board.budget.max_send_retries，默认 5，按本单
            // ⛔ 标记评论计数；0 = 关闭保险丝；unlimited_mode = true 视为 0
            //（操作者显式放弃护栏）。与父单全链派发行口径（max_total_redispatch）
            // 互不掺和——两种计数语义之前混在一个闸里，🛑 文案与审计口径双失真。
            let cfg = board_cfg.cloned().unwrap_or_default();
            let cap = if cfg.unlimited_mode || cfg.budget.max_send_retries == 0 {
                0
            } else {
                cfg.budget.max_send_retries
            };
            for (id, attempts, last_fail, _snapshot_status, defer_target) in rows {
                considered += 1;
                // 快照复核（并发审计-13）：池 SELECT 与本臂执行间
                // 可隔基线转移等秒级窗口——单子可能已被并发链收口（done/
                // cancelled）或改道（评审回 todo 等）。终态单不派发也不落
                // 评论（⏸/🛑 落在收口单上是对事实撒谎）；分流一律用新鲜
                // 状态（快照 status 弃用），直派臂不再凭快照绕过 todo 的
                // 依赖闸。
                let fresh = match store.get_issue(id) {
                    Ok(i) => i,
                    Err(_) => continue,
                };
                if matches!(fresh.status, IssueStatus::Done | IssueStatus::Cancelled) {
                    tracing::debug!("[Board] 送达失败重试 issue={id} 已收口，跳过");
                    continue;
                }
                let status = fresh.status.as_str().to_string();
                // 重试预算闸：超限 → 🛑 转人工。🛑 评论落盘 = 最后一条
                // system 评论不再是 ⛔ 标记 → 出池。
                if cap > 0 && attempts > cap {
                    tracing::info!(
                        "[Board] 送达失败重试超预算（issue={id} {attempts}>{cap}）→ 转人工"
                    );
                    // 🛑 评论是熔断出池的载体（落盘 = 最后一条 system 评论
                    // 不再是 ⛔）——写入失败必须可见，静默吞掉 = 熔断永不
                    // 落盘 + 每 tick 静默重写（并发审计-13）。
                    if let Err(e) = store.add_comment(nemesis_board::models::NewComment {
                        issue_id: id,
                        author: actor.clone(),
                        content: format!(
                            "🛑 送达失败自动重试已达预算上限（本单 {attempts} 次 > \
                             board.budget.max_send_retries={cap}）：转人工处理。\
                             可人工指派节点后重新派发，或调大预算后重新派发恢复自动重试。"
                        ),
                        parent_id: None,
                        ctype: nemesis_board::CommentType::System,
                    }) {
                        tracing::warn!(
                            "[Board] 🛑 熔断评论写入失败（issue={id}，下 tick 重写）：{e}"
                        );
                    }
                    continue;
                }
                // 退避闸：未到重试时刻 → 本 tick 跳过。
                if now_secs
                    < last_fail.unsigned_abs() + nemesis_board::send_failure_backoff_secs(attempts)
                {
                    continue;
                }
                let dispatched_ok = if status == "in_review" {
                    // R-9 触路径互斥仍在（拒绝落账后冲突兄弟单又被其他触发
                    // 源抢先重派等并发窗口回到冲突态；BUG-20261227-054）：
                    // debug 延后不落任何 system 评论——延后池身份锚 =
                    // TOUCH_DEFER 标记评论（查询按标记锚定新鲜度），此处写
                    // 新评论会自旋出池（与在途闸 debug 延后同纪律）。冲突
                    // 落定后下一 tick 自然续跑；真拓扑死锁随后由下方预检
                    // ⏸ 出池（pause 排除闸识别 ⏸ 后不再重捞）。
                    if matches!(store.has_touch_mutex_conflict(id), Ok(true)) {
                        tracing::debug!("[Board] R-9 延后重试 issue={id} 触路径互斥仍未落定，留池");
                        continue;
                    }
                    // 评审 FAIL 重派回流形态：直派单点（不做松弛阶梯——
                    // 评审已经认可原目标的能力面，先原地重试）。差距意见
                    // 从评论找回随包重发（worker 必须知道为什么被打回，
                    // 否则重派就是掷骰子—— 检视 2 同源纪律）。
                    // 在途闸（闭环-13 补齐：backlog 臂经
                    // dispatch_subissue_auto_core 自带此闸，本直派
                    // 臂此前绕过——目标 worker 在途满载仍硬塞，
                    // 「同波多就绪单不挤单 worker」语义对重试臂失效）。
                    // **只 debug 延后，不落任何 system 评论**—— 候选的
                    // 身份锚 = 最后一条 system 评论是 ⛔ 标记，此处写评论
                    // 会把单子自己旋出重试池（自败）。
                    // 目标解析（BUG-20261227-054）：延后标记编码的目标
                    //（拒绝时的原定目标，保 D3 换节点决策不因延后丢失）
                    // 优先——但须仍可达（本地接收者词或在线候选池在册）；
                    // 不可达/无编码（⛔ 池行）回落默认选点（末次 worker
                    // 在线原地，否则候选首选）。
                    let target = defer_target
                        .clone()
                        .filter(|t| {
                            parse_local_receiver(t).is_some()
                                || candidates.iter().any(|c| &c.id == t)
                        })
                        .or_else(|| pick_send_failure_redispatch_target(store, candidates, id));
                    match target {
                        Some(target) => {
                            let target = backend_of(&target)
                                .and_then(|b| b.canonical_target(&target))
                                .unwrap_or(target);
                            // 拓扑预检（并发审计-13）：file: 锚点 +
                            // 目标不支持 file 锚点能力 = 确定性拓扑死锁，
                            // dispatch_issue_core 的拓扑闸必拒——先于派发尝试
                            // 落 ⏸（成因精确）。此前在 Err 臂事后判形态，
                            // 冲突冻结/基线中止等先序闸的瞬态 Err 也会被误诊
                            // 成拓扑死锁而停车出池（自动重试永久丢失）。
                            // B1.4 ③：能力位走 backend 问询（本节点谓词已
                            // 收编进集群 backend 的 supports_file_anchor）。
                            let retry_backend = backend_of(&target);
                            // 本地接收者词（self / expert:<slug>）= 执行根
                            // 在本机，file: 锚点结构可达（dispatch_issue_local
                            // 无远端 file 锚点闸）——不问 backend：本地词在
                            // 集群 backend 的 can_run=「非 self 全承接」探针
                            // 下可能被误认领（supports_file_anchor 恒 false，
                            // 误⏸ 出池；BUG-20261202-010）；本地执行器缺席也
                            // 不在此误判——让派发核心诚实报「本地执行器未
                            // 装配」留池退避
                            //（pick_send_failure_redispatch_target 契约）。
                            let local_word = parse_local_receiver(&target).is_some();
                            if let Some(reason) = reject_remote_file_anchors(
                                fresh.acceptance_criteria.as_deref(),
                                &target,
                                // 远端词：backend 解析缺席（不可能：cluster
                                // 在场必有临时兜底）= 按不支持 fail-closed
                                //（⏸ 转人工）。
                                local_word
                                    || retry_backend
                                        .as_ref()
                                        .map(|b| b.supports_file_anchor(&target))
                                        .unwrap_or(false),
                            ) {
                                tracing::info!(
                                    "[Board] 送达失败重试 issue={id} 含 file: 锚点（远端重派拓扑不可行）→ ⏸ 暂停转人工"
                                );
                                if let Err(e) =
                                    store.add_comment(nemesis_board::models::NewComment {
                                        issue_id: id,
                                        author: actor.clone(),
                                        content: format!(
                                            "⏸ {TOUCH_RETRY_PAUSE_MARK}：{reason}。\
                                         请将 file: 锚点改为 re: 型，或人工将任务派给本节点后恢复。"
                                        ),
                                        parent_id: None,
                                        ctype: nemesis_board::CommentType::System,
                                    })
                                {
                                    tracing::warn!(
                                        "[Board] ⏸ 出池评论写入失败（issue={id}，下 tick 重写）：{e}"
                                    );
                                }
                                continue;
                            }
                            // 容量问询（B1.4 ④）：backend 报告在途上限
                            // （集群 backend 接 config 读数；0 = 不限）。
                            let cap = retry_backend
                                .and_then(|b| b.max_inflight(&target))
                                .map(i64::from)
                                .unwrap_or(0);
                            let load = store.count_active_dispatch_by_worker().unwrap_or_default();
                            if inflight_full(&load, &target, cap) {
                                tracing::debug!(
                                    "[Board] 送达失败重试 issue={id} 目标 {target} 在途满载\
                                    （{}/{}），本 tick 延后",
                                    load.get(&target).copied().unwrap_or(0),
                                    cap
                                );
                                Ok(None)
                            } else {
                                let feedback = recover_review_feedback(store, id);
                                dispatch_issue_core(
                                    store,
                                    backend_of(&target),
                                    id,
                                    &target,
                                    actor,
                                    feedback.as_deref(),
                                )
                                .map(|_| Some(()))
                            }
                        }
                        None => {
                            // 无可用目标分两类（多角度审计-13）：
                            // file: 锚点单 = 拓扑死锁（只能本节点执行，而送达
                            // 失败的目标是远端）——自动重试永不可能成功，⏸
                            // 出池转人工；其余（全员离线等）= 瞬态，debug 留池
                            // 等节点回来（此前 INFO 每 tick 刷屏）。
                            let file_anchor = store
                                .get_issue(id)
                                .ok()
                                .map(|i| {
                                    nemesis_board::anchor::has_file_anchor(
                                        i.acceptance_criteria.as_deref().unwrap_or(""),
                                    )
                                })
                                .unwrap_or(false);
                            if file_anchor {
                                tracing::info!(
                                    "[Board] 送达失败重试 issue={id} 含 file: 锚点（远端重派拓扑不可行）→ ⏸ 暂停转人工"
                                );
                                if let Err(e) =
                                    store.add_comment(nemesis_board::models::NewComment {
                                        issue_id: id,
                                        author: actor.clone(),
                                        content: format!("⏸ {TOUCH_RETRY_PAUSE_MARK}：本单验收标准含 file: 锚点，\
                                                  只能在派发端节点实核，而末次送达失败的派发目标是远端节点——\
                                                  自动重派在拓扑上不可行。请将 file: 锚点改为 re: 型，\
                                                  或人工将任务派给本节点后恢复。"),
                                        parent_id: None,
                                        ctype: nemesis_board::CommentType::System,
                                    })
                                {
                                    tracing::warn!(
                                        "[Board] ⏸ 出池评论写入失败（issue={id}，下 tick 重写）：{e}"
                                    );
                                }
                            } else {
                                tracing::debug!(
                                    "[Board] 送达失败重试 issue={id}（in_review）暂无在线可用节点，留池"
                                );
                            }
                            Ok(None)
                        }
                    }
                } else {
                    dispatch_subissue_auto_core(
                        board_cfg,
                        store,
                        candidates,
                        backend_of,
                        experts,
                        id,
                        actor,
                        notify_park,
                    )
                    .map(|opt| opt.map(|_| ()))
                };
                match dispatched_ok {
                    Ok(Some(_)) => {
                        dispatched += 1;
                        tracing::info!(
                            "[Board] 送达失败重试发车（issue={id} 第 {} 次）",
                            attempts + 1
                        );
                    }
                    Ok(None) => {}
                    Err(e) => {
                        failed += 1;
                        // estop 中途拉闸 → 尊重冻结留池（release 后自然续跑），
                        // 不落评论——冻结期对全部候选写 ⏸ 是纯噪声。
                        if board_estop_engaged() {
                            tracing::debug!(
                                "[Board] 送达失败重试 issue={id} 派发受阻（estop 生效，留池）：{e}"
                            );
                            continue;
                        }
                        // 已有新派发在途（并发触发源抢到 claim）→ 账本闸自然
                        // 出池，不落评论污染交付线程。
                        if store.has_active_dispatch(id).unwrap_or(false) {
                            tracing::debug!(
                                "[Board] 送达失败重试 issue={id} 已有在途派发接管，让位"
                            );
                            continue;
                        }
                        // 其余 Err（RPC 提交瞬断 / 项目冲突冻结 / 基线中止 /
                        // 状态竞态等）：留池按退避重试（1m→30m 限频，不是每
                        // tick），冻结类由 project.resume 自愈后自然续跑。
                        // 拓扑死锁已在派发前预检出池——此处不再事后判 file:
                        // 形态（并发审计-13 修：冻结等先序闸的瞬态
                        // Err 曾被误诊成拓扑死锁而永久停车）。
                        tracing::warn!(
                            "[Board] 送达失败重试派发 issue {id} 失败（留池按退避重试）：{e}"
                        );
                    }
                }
            }
        }
        Err(e) => tracing::warn!("[Board] 送达失败重试候选查询失败：{e}"),
    }
    (considered, dispatched, failed)
}

/// 送达失败重试的 in_review 重派目标：末次派发 worker 在线则原地重试
/// （送达失败 = 可达性本身是失败项，与评审重派的 Same(last) 不同——
/// 那里 worker 刚交付过、可达性成立）；末次 worker 离线/无派发记录 →
/// 候选池首选（[`rank_dispatch_candidates`] 匹配序）。③-d 核心化口径：
/// 候选池 = 在线节点投影（装配侧 matcher_candidates 单一入口），末次
/// worker 在线复检 ≡ 池包含判定，榜首免二次在线复检。无可用节点返回
/// None（调用方本 tick 跳过留池，退避闸继续生效）。
pub fn pick_send_failure_redispatch_target(
    store: &Arc<nemesis_board::store::BoardStore>,
    candidates: &[nemesis_board::PeerCandidate],
    issue_id: i64,
) -> Option<String> {
    // 档位分臂（看板执行团队双档 B2，重派不越界）：本地档单的送达失败
    // 重试目标恒在本档内——末次派发 worker_id 是本地接收者词（self /
    // expert:<slug>）原样延续；词表外的历史残留（混档历史/改档前旧行）
    // 回落 "self"。本地接收者不在集群候选池（词表正交），集群阶梯恒不
    // 适用；本地执行器缺席时派发核心诚实报「本地执行器未装配」，留池
    // 退避纪律照常。
    let issue = store.get_issue(issue_id).ok()?;
    let is_local_tier = store
        .effective_execution(&issue)
        .map(|(t, _)| t == ExecutionTier::Local)
        .unwrap_or(false);
    if is_local_tier {
        if let Ok(dispatches) = store.list_dispatches(issue_id)
            && let Some(last) = dispatches.last()
            && parse_local_receiver(&last.worker_id).is_some()
        {
            return Some(last.worker_id.clone());
        }
        return Some("self".to_string());
    }
    if let Ok(dispatches) = store.list_dispatches(issue_id)
        && let Some(last) = dispatches.last()
        && candidates.iter().any(|c| c.id == last.worker_id)
    {
        return Some(last.worker_id.clone());
    }
    rank_dispatch_candidates(store, candidates, &issue)
        .into_iter()
        .next()
}

/// R-9 拒绝后的延后账落盘（BUG-20261227-054，单点：claim 拒绝臂专用）。
/// 按单子状态分臂：
/// - in_review：落 `{TOUCH_DEFER_MARK}：… → {target}` 标记评论——评论即
///   账本，sweep 经 [`nemesis_board::BoardStore::list_touch_deferred_candidates`]
///   按标记捞延后池自动重派（编码目标保 D3 换节点决策）；去重 = 延后池
///   成员判定（已在池不重写，拒绝留池路径每 tick 不刷评论）。
/// - Backlog/Todo 且非 admin actor：落带 PARK_NOTICE_MARK 的停车评论
///   （park 池准入 = origin planner 或系统评论含标记，非 planner 单靠
///   本评论入池——remediation「由 sweep 自动接力」对所有 origin 成立）。
///   admin（人）在场 = 人工派发意图已在屏幕上，loud Err 可见，不代客入池。
/// - 其余状态：不落账（派发对非待派/评审态本就不该发生，防御臂）。
///
/// 落账失败仅 warn——拒绝 Err 照常上抛，可见性受损不阻断调用方纪律。
fn record_touch_deferral(
    store: &Arc<nemesis_board::store::BoardStore>,
    issue: &nemesis_board::Issue,
    target: &str,
    actor: &Actor,
) {
    let content = if matches!(issue.status, IssueStatus::InReview) {
        let already = store
            .list_touch_deferred_candidates(nemesis_board::TOUCH_DEFER_MARK, TOUCH_RETRY_PAUSE_MARK)
            .map(|c| c.iter().any(|(id, _)| *id == issue.id))
            .unwrap_or(false);
        if already {
            return;
        }
        format!(
            "{TOUCH_DEFER_MARK}：同父兄弟单在途且写路径相交，本单派发延后；\
             冲突落定后由 sweep 自动重派 → {target}"
        )
    } else if matches!(issue.status, IssueStatus::Backlog | IssueStatus::Todo) {
        if actor.kind == "admin" {
            return;
        }
        let already = store
            .last_system_comment(issue.id)
            .ok()
            .flatten()
            .map(|c| c.contains(PARK_NOTICE_MARK))
            .unwrap_or(false);
        if already {
            return;
        }
        format!(
            "⏸ {PARK_NOTICE_MARK}：R-9 触路径互斥（同父兄弟单在途，写路径相交），\
             冲突落定后由 sweep 自动接力派发"
        )
    } else {
        return;
    };
    if let Err(e) = store.add_comment(nemesis_board::models::NewComment {
        issue_id: issue.id,
        author: actor.clone(),
        content,
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    }) {
        tracing::warn!(
            "[Board] R-9 延后账评论落库失败 issue={}：{e}（拒绝 Err 照常上抛，下 tick 可重写）",
            issue.id
        );
    }
}

/// 从 TOUCH_DEFER 标记评论解析编码的重派目标（`→ {target}` 尾段；
/// BUG-20261227-054）。目标词（节点 id/name / 本地接收者词）不含空白与
/// 箭头——尾段为空或含空白即形态漂移，返回 None 由调用方回落默认选点。
fn touch_defer_target_from_comment(content: &str) -> Option<String> {
    let tail = content.rsplit_once("→ ")?.1.trim();
    if tail.is_empty() || tail.split_whitespace().count() != 1 {
        return None;
    }
    Some(tail.to_string())
}

#[cfg(test)]
mod variants_tests;

#[cfg(test)]
mod tier_tests;

#[cfg(test)]
mod claim_abort_tests;

#[cfg(test)]
mod use_count_tests;

#[cfg(test)]
mod read_input_gate_tests;

#[cfg(test)]
mod expert_auto_tests;

#[cfg(test)]
mod prompt_nudge_tests;

#[cfg(test)]
mod unattended_tests;

#[cfg(test)]
mod test_verdict_contract_tests;

#[cfg(test)]
mod flow_tests;

#[cfg(test)]
mod touch_mutex_tests;
