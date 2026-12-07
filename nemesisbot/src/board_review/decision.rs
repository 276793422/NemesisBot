// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 board_review.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

/// 换节点重派目标决策结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RedispatchTargetChoice {
    /// 维持同 worker（首轮/失败未满 2 连/无次优候选回落）。
    Same(String),
    /// 换历史未用过的次优匹配节点。
    Switch(String),
}

impl RedispatchTargetChoice {
    pub(crate) fn into_target(self) -> String {
        match self {
            Self::Same(t) | Self::Switch(t) => t,
        }
    }

    pub(crate) fn is_switch(&self) -> bool {
        matches!(self, Self::Switch(_))
    }
}

/// 换节点重派目标选择（决策逻辑集中此处；单测钉死决策表）：
/// - **本地档短路（双档 B2）**：生效档=本地 → 决策表不进——尾派发是
///   本地接收者词（self / expert:*）则原地 Same，否则 Same("self")；
///   重派不越界（本地档绝不换到集群节点）。
/// - 无历史派发 → Err（调用方诚实报错，同旧行为）。
/// - 尾部连续同 worker 派发 <2 → 维持该 worker（同 worker，会话
///   上下文天然延续）。
/// - 连续 ≥2 次派发同一 worker（同 worker 反复 FAIL/无法定案）→ 向
///   匹配器要全量在线排序，取历史未用过的次优节点；无候选 → 回落同
///   worker（WARN 留痕，不阻塞流程）。
/// - `board.fingerprint_weighting=true` 时匹配器排序先过指纹稳定
///   加权（[`fingerprint_weighted_ranked`]：prefer 提前 / avoid 靠后，
///   非排除），再取历史未用者——成功率先行，匹配器名次是基础序。
///
/// # 换人池修正（技术总监机制计划批 1）
///
/// 架构师/产品职能不进重派池——它们只作协商/修订方（计算器 1 教训：
/// 换人换到架构师专家**亲手写 GUI 代码**，13 轮 0 轮动过设计）。本单
/// 自身要求该职能时不过滤（否则无候选——修订单/产品修订单的定向派发
/// 不受影响，本过滤只挂重派面）。
pub(crate) fn filter_out_designer_roles(
    issue: &nemesis_board::Issue,
    candidates: Vec<nemesis_board::PeerCandidate>,
) -> Vec<nemesis_board::PeerCandidate> {
    let required = issue.required_profession.as_deref().unwrap_or("");
    if required == "architecture" || required == "product" {
        return candidates;
    }
    candidates
        .into_iter()
        .filter(|c| {
            !c.professions.iter().any(|p| {
                let n = nemesis_prompts::professions::meta::normalize_slug(p);
                n == "architecture" || n == "product"
            })
        })
        .collect()
}

pub(crate) fn pick_redispatch_target(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    dispatches: &[nemesis_board::models::DispatchRecord],
) -> Result<RedispatchTargetChoice, String> {
    let last = match dispatches.last().map(|d| d.worker_id.clone()) {
        Some(w) => w,
        None => return Err("无历史派发记录，无法确定重派目标".to_string()),
    };
    // 双档：本地档单重派**不越界**——决策表短路，跳过集群匹配器阶梯
    //（本地档候选集 = 本地接收者词：尾派发是本地词则原地维持，否则回
    // 落 "self" 通用子代理；expert:* 是显式定向，历史尾跑过专家也只在
    // 本地词形态时维持，绝不跨到集群节点）。集群档不进此臂，走既有
    // 决策表不变。
    let is_local_tier = deps
        .store
        .effective_execution(issue)
        .map(|(t, _)| t == nemesis_board::models::ExecutionTier::Local)
        .unwrap_or(false);
    if is_local_tier {
        if nemesis_workflow_core::dispatch::parse_local_receiver(&last).is_some() {
            return Ok(RedispatchTargetChoice::Same(last));
        }
        return Ok(RedispatchTargetChoice::Same("self".to_string()));
    }
    let consecutive = dispatches
        .iter()
        .rev()
        .take_while(|d| d.worker_id == last)
        .count();
    if consecutive < 2 {
        return Ok(RedispatchTargetChoice::Same(last));
    }
    let historical: std::collections::HashSet<&str> =
        dispatches.iter().map(|d| d.worker_id.as_str()).collect();
    // B2.4 编排穿透收敛：候选投影（matcher 单一入口）+ 核心 rank pub API。
    // 换人池修正（批 1）：架构师/产品不进重派池（filter_out_designer_roles）。
    let candidates = filter_out_designer_roles(
        issue,
        nemesis_web::handlers::board::matcher_candidates(&deps.store, &deps.cluster),
    );
    let ranked =
        nemesis_workflow_core::selector::rank_dispatch_candidates(&deps.store, &candidates, issue);
    let ranked = fingerprint_weighted_ranked(deps, issue, ranked);
    // （引入）：耗时估计次级重排——指纹
    // （成功率）先行，速度在成功率中性段内细分；正交信号按此序叠加。
    let ranked = duration_weighted_ranked(&deps.store, issue, ranked);
    match ranked
        .into_iter()
        .find(|w| !historical.contains(w.as_str()))
    {
        Some(next) => {
            warn!(
                "[BoardReview] issue {} 连续 {consecutive} 次派发同一 worker {last} → 换节点重派 {next}",
                issue.id
            );
            Ok(RedispatchTargetChoice::Switch(next))
        }
        None => {
            // 候选为空的两因区分（根修的可观测面）：file:
            // 锚点单是拓扑约束过滤（永远如此，不是瞬态），其余是候选确实
            // 不在线（瞬态，节点上线后换节点面恢复）。
            let why = if nemesis_board::anchor::has_file_anchor(
                issue.acceptance_criteria.as_deref().unwrap_or(""),
            ) {
                "file: 锚点单只能本节点执行（拓扑约束，远端候选已过滤）"
            } else {
                "在线无其他候选节点"
            };
            warn!(
                "[BoardReview] issue {} 连续 {consecutive} 次同 worker {last}，{why}，维持原目标重派",
                issue.id
            );
            Ok(RedispatchTargetChoice::Same(last))
        }
    }
}

/// （sweep 监察环策略化）：换节点目标选取——在线 ranked 候选
/// 经指纹/耗时加权排序后，取第一个非排除节点（排除 = 刚失败/离线的
/// worker）。`pick_redispatch_target` 的「连续 <2 次 → Same」决策表面向
/// 评审重派（同 worker 偶发失败优先原地重试），监察环的失败形态是
/// 超时/离线，原节点必须排除或降权——独立入口，复用同一加权链
/// （rank → fingerprint → duration）。返回 None = 无可换节点。
pub(crate) fn pick_sweep_switch_target(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    exclude_worker: &str,
) -> Option<String> {
    // B2.4 编排穿透收敛：候选投影（matcher 单一入口）+ 核心 rank pub API。
    // 换人池修正（批 1）：架构师/产品不进重派池。
    let candidates = filter_out_designer_roles(
        issue,
        nemesis_web::handlers::board::matcher_candidates(&deps.store, &deps.cluster),
    );
    let ranked =
        nemesis_workflow_core::selector::rank_dispatch_candidates(&deps.store, &candidates, issue);
    let ranked = fingerprint_weighted_ranked(deps, issue, ranked);
    let ranked = duration_weighted_ranked(&deps.store, issue, ranked);
    let picked = ranked.into_iter().find(|c| c != exclude_worker);
    if let Some(t) = &picked {
        info!(
            "[BoardReview] issue {} sweep 换节点候选：排除 {exclude_worker} 后取 {t}",
            issue.id
        );
    }
    picked
}

/// 接力确认后继目标选取（D5A）：在线 ranked 候选经指纹/耗时加权排序后，
/// 取第一个**历史未用过**的节点——全新视角核验上游交付（评审连续无法
/// 定案说明既有 worker 集合的产出已不可判，换人比原地重派更有信息量）。
/// 与 [`pick_redispatch_target`] 的「连续 <2 次 → Same」决策表刻意不同：
/// 那张表面向常规重派（偶发失败原地重试优先），接力面的成因是「无法定
/// 案」，首选换人。本地档 → None（单机没有第二个 worker，relay_branch
/// 落自继续阶梯）。None = 无可换后继。
pub(crate) fn pick_relay_target(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    dispatches: &[nemesis_board::models::DispatchRecord],
) -> Option<String> {
    // 双档：本地档接力不越界（同 pick_redispatch_target 的本地短路纪律
    // ——本地档候选集只有本地接收者词，没有「另一个 worker」可换）。
    let is_local_tier = deps
        .store
        .effective_execution(issue)
        .map(|(t, _)| t == nemesis_board::models::ExecutionTier::Local)
        .unwrap_or(false);
    if is_local_tier {
        return None;
    }
    let historical: std::collections::HashSet<&str> =
        dispatches.iter().map(|d| d.worker_id.as_str()).collect();
    // B2.4 编排穿透收敛：候选投影（matcher 单一入口）+ 核心 rank pub API，
    // 加权链与重派/监察环同源（rank → fingerprint → duration）。
    let candidates = nemesis_web::handlers::board::matcher_candidates(&deps.store, &deps.cluster);
    let ranked =
        nemesis_workflow_core::selector::rank_dispatch_candidates(&deps.store, &candidates, issue);
    let ranked = fingerprint_weighted_ranked(deps, issue, ranked);
    let ranked = duration_weighted_ranked(&deps.store, issue, ranked);
    let picked = ranked
        .into_iter()
        .find(|c| !historical.contains(c.as_str()));
    if let Some(t) = &picked {
        info!(
            "[BoardReview] issue {} 接力后继候选：历史 worker 全排除后取 {t}",
            issue.id
        );
    }
    picked
}

/// 指纹稳定加权（`pick_redispatch_target` 的次级重排）：`board.
/// fingerprint_weighting=true` 时按 (worker, 任务类型) 历史成功率把候选
/// 分 prefer → neutral → avoid 三段（段内保匹配器序）。旗标 off / 配置
/// 读失败 / 指纹读取失败 / 候选不足 2 / 无指纹数据 → 原序返回（默认态
/// 与现状行为字节等价；读失败不炸决策——加权是启发式不是正确性不变量）。
fn fingerprint_weighted_ranked(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    ranked: Vec<String>,
) -> Vec<String> {
    let weighting = load_board_flags(&deps.home)
        .map(|c| c.fingerprint_weighting)
        .unwrap_or(false);
    if !weighting || ranked.len() < 2 {
        return ranked;
    }
    let task_type = nemesis_board::task_type_of(&issue.title, &issue.required_tags);
    let fps = match deps.store.worker_fingerprints(&task_type) {
        Ok(fps) if !fps.is_empty() => fps,
        Ok(_) => return ranked, // 无任何指纹数据：无可加权面
        Err(e) => {
            warn!(
                "[BoardReview] issue {} 指纹读取失败（原序继续）：{e}",
                issue.id
            );
            return ranked;
        }
    };
    let ordered = nemesis_board::apply_fingerprint_weights(ranked, &fps);
    info!(
        "[BoardReview] issue {} 指纹加权生效（task_type={task_type}）：候选序 → {:?}",
        issue.id, ordered
    );
    ordered
}

/// （引入）：耗时估计次级重排（指纹加权之后的
/// 排序）：按 (worker, required_profession) 历史耗时中位数把「同类
/// 任务跑得快」的节点提前——借鉴前代实现运行时估计器（滑窗中位数 +
/// 欠采样回落全局 + 无数据零干预）。数据面 = 本仓现成的 `issue_dispatch`
/// 完结派发表（master 侧单钟），无新计时埋点、无新配置旗标（数据即闸：
/// 没有完结派发就自动零干预）。候选不足 2 / 无样本 / 查询失败 → 原序
/// 返回；失败只 warn——启发式不炸决策（与指纹加权同纪律）。
pub(super) fn duration_weighted_ranked(
    store: &nemesis_board::BoardStore,
    issue: &nemesis_board::Issue,
    ranked: Vec<String>,
) -> Vec<String> {
    if ranked.len() < 2 {
        return ranked;
    }
    let category = nemesis_board::normalize_category(issue.required_profession.as_deref());
    match store.recent_completed_dispatch_durations((nemesis_board::WORKER_SAMPLE_CAP * 8) as i64) {
        Ok(samples) if !samples.is_empty() => {
            let ordered = nemesis_board::reorder_by_predicted_duration(ranked, &samples, &category);
            info!(
                "[BoardReview] issue {} 耗时加权生效（category={category}）：候选序 → {:?}",
                issue.id, ordered
            );
            ordered
        }
        Ok(_) => ranked,
        Err(e) => {
            warn!(
                "[BoardReview] issue {} 耗时样本查询失败（原序继续）：{e}",
                issue.id
            );
            ranked
        }
    }
}

/// 指纹记账（评审定案唯一写点，见模块头注释）：PASS=成功 / FAIL=
/// 失败记入 (worker, 任务类型) 计数；UNSURE 不记（没定案不配记成败）。
/// 无派发历史（人工转入 in_review）无从记账。幂等键 = task_id（一派发
/// 轮一条：评审重放 / estop 复评同轮重评不重复计数）。记账与
/// fingerprint_weighting 开关解耦（灰度期照常攒数据）；失败只 warn——
/// 增值动作，不炸验收流程。
pub(super) fn record_fingerprint_outcome(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    dispatches: &[nemesis_board::models::DispatchRecord],
    verdict: nemesis_board::ReviewVerdict,
) {
    let success = match verdict {
        nemesis_board::ReviewVerdict::Pass => true,
        nemesis_board::ReviewVerdict::Fail => false,
        nemesis_board::ReviewVerdict::Unsure => return,
    };
    let Some(last) = dispatches.last() else {
        return;
    };
    let task_type = nemesis_board::task_type_of(&issue.title, &issue.required_tags);
    match deps
        .store
        .record_fingerprint_outcome(&last.worker_id, &task_type, &last.task_id, success)
    {
        Ok(true) => debug!(
            "[BoardReview] issue {} 指纹记账：worker={} task_type={task_type} → {}",
            issue.id,
            last.worker_id,
            if success { "成功" } else { "失败" }
        ),
        Ok(false) => debug!(
            "[BoardReview] issue {} 指纹记账幂等跳过（task {} 已记过）",
            issue.id, last.task_id
        ),
        Err(e) => warn!("[BoardReview] issue {} 指纹记账失败（忽略）：{e}", issue.id),
    }
}

/// 重派换节点评论的档位注记（可审计：「档位 prefer，成功率 5/6」
/// 形态，调用方包括号）。开关关 / 配置读失败 → None（评论与现状字节
/// 一致）；开关开 → 有样本给档位+成功率，无样本诚实注明（不虚构 0/0）。
pub(super) fn fingerprint_note_text(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    target: &str,
) -> Option<String> {
    let weighting = load_board_flags(&deps.home)
        .map(|c| c.fingerprint_weighting)
        .unwrap_or(false);
    if !weighting {
        return None;
    }
    let task_type = nemesis_board::task_type_of(&issue.title, &issue.required_tags);
    let (success, total) = match deps.store.worker_fingerprint(target, &task_type) {
        Ok(Some(pair)) => pair,
        Ok(None) | Err(_) => (0, 0),
    };
    Some(nemesis_board::tier_note(success, total))
}

/// 预算保险丝检查（`board.budget` 四维：子单数/累计派发/墙钟/token；
/// 单测钉死矩阵）。返回
/// `Some(说明)` = 超预算。0 值 = 该维关闭。unlimited_mode 不改变本函数
/// 结果——调用方决定 breach 时停（默认）还是 WARN 继续（unlimited）。
pub(crate) fn budget_breach(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    cfg: &nemesis_config::BoardFlagConfig,
) -> Option<String> {
    let budget = &cfg.budget;
    // 维度 1：父单子单数上限（planner 过度拆解的硬闸）。挑战族豁免
    // （挑战回路批 4）：修订单/涟漪对账单是一致性维护机器动作，不占
    // planner 拆解预算（挑战回路计划钦定配额旁路）——计数前按挑战族
    // origin 过滤（is_challenge_family_origin 单点谓词）。
    if budget.max_subissues_per_parent > 0
        && let Ok(children) = deps.store.list_children(issue.id)
    {
        let counted = children
            .iter()
            .filter(|c| {
                !c.origin.as_ref().is_some_and(|o| {
                    is_challenge_family_origin(o)
                        || nemesis_board::is_auxiliary_child_origin(&o.origin_type)
                })
            })
            .count();
        if counted > budget.max_subissues_per_parent as usize {
            return Some(format!(
                "子单数 {} 超过 board.budget.max_subissues_per_parent={}",
                counted, budget.max_subissues_per_parent
            ));
        }
    }
    // 维度 2：父单全链累计派发次数（父单 + 全部子单的 dispatch 记录，
    // 含首轮）。查父链失败 = 预算检查不完整 → 诚实按无预算放行（预算是
    // 保险丝不是安全闸，误停链路比漏放行代价高）。
    if budget.max_total_redispatch > 0
        && let Ok(total) = chain_dispatch_count(&deps.store, issue)
        && total > budget.max_total_redispatch as u64
    {
        return Some(format!(
            "父单全链累计派发 {total} 次超过 board.budget.max_total_redispatch={}",
            budget.max_total_redispatch
        ));
    }
    // 维度 3：墙钟预算（created_at 起算；checked 防时钟倒挂下溢——倒挂
    // 视为未超时，不炸流程；超大预算秒数过 i64::try_from 截到 i64::MAX，
    // 防 u64::MAX as i64 回绕成 -1 让任何存活时间都误判超支）。
    // （第 6 轮审计）：created_at 是 store::now() 的 unix
    // **秒**（store.rs:111），曾直接从毫秒 now 里减——差值恒带 ~1.77e12
    // ms 的单位偏移，配了墙钟预算的父单**刚建单即报超支**，保险丝第
    // 三维形同虚设且永远误熔断。秒→毫秒显式换算后作差。
    if budget.wall_clock_budget_secs > 0 {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let created_ms = issue.created_at.saturating_mul(1000);
        let budget_ms = i64::try_from(budget.wall_clock_budget_secs)
            .unwrap_or(i64::MAX)
            .saturating_mul(1000);
        if let Some(elapsed_ms) = now_ms.checked_sub(created_ms)
            && elapsed_ms >= budget_ms
        {
            return Some(format!(
                "issue 存活 {}s 超过 board.budget.wall_clock_budget_secs={}s",
                elapsed_ms / 1000,
                budget.wall_clock_budget_secs
            ));
        }
    }
    // 维度 4（二期）：父单全链 token 预算。聚合口径 = master 账本里
    // 该父链全部派发（cluster_rpc:{worker}/{task_id} 精确键）的
    // input+output 累计（worker 回调回传，见 gateway.rs record_cluster_usage）。
    // 无 DataStore / 聚合失败 = 预算检查不完整 → 诚实按无预算放行（同维度 2）。
    if budget.max_tokens_per_parent > 0
        && let Some(used) = chain_token_usage(deps, issue)
        && used > budget.max_tokens_per_parent
    {
        return Some(format!(
            "父单全链累计 token {used} 超过 board.budget.max_tokens_per_parent={}",
            budget.max_tokens_per_parent
        ));
    }
    None
}

/// 维度 4 的全链 token 聚合入口：从评审依赖解出 master DataStore
///（评审 loop 未装配 / 未后置 → None = 该维诚实放行）。
fn chain_token_usage(deps: &BoardReviewDeps, issue: &nemesis_board::Issue) -> Option<u64> {
    let ds = deps.moderator_loop.read().clone()?.data_store()?;
    Some(chain_token_usage_ds(
        ds.as_ref(),
        deps.store.as_ref(),
        issue.parent_issue_id.unwrap_or(issue.id),
    ))
}

/// 维度 4 的纯聚合：`root` 及全部子单的派发行 → worker 回传用量
/// （input+output）之和。按 `/{task_id}` 后缀聚合（[`nemesis_data::DataStore::aggregate_session_usage_by_task`]）：
/// 账本键 worker 段 = 传输层运行时节点 id，派发行 worker_id = 派发时 peer 名，
/// 两者不同源，精确键必失配（run 4 真机实证）——task_id 是唯一稳定锚。
/// 单测直接喂临时 DataStore 钉死矩阵。
pub(crate) fn chain_token_usage_ds(
    ds: &nemesis_data::DataStore,
    store: &nemesis_board::BoardStore,
    root_id: i64,
) -> u64 {
    let mut dispatches = match store.list_dispatches(root_id) {
        Ok(d) => d,
        Err(_) => return 0,
    };
    if let Ok(children) = store.list_children(root_id) {
        for c in children {
            if let Ok(sub) = store.list_dispatches(c.id) {
                dispatches.extend(sub);
            }
        }
    }
    let mut total: u64 = 0;
    for d in &dispatches {
        if let Ok(agg) = ds.aggregate_session_usage_by_task(&d.task_id) {
            total += (agg.input_tokens + agg.output_tokens).max(0) as u64;
        }
    }
    total
}

/// 维度 2 的全链派发计数：根（顶层父单）自身 + 全部子单的 dispatch
/// 行数总和。非父单（无子单）= 自身行数。
fn chain_dispatch_count(
    store: &nemesis_board::BoardStore,
    issue: &nemesis_board::Issue,
) -> Result<u64, String> {
    let root_id = issue.parent_issue_id.unwrap_or(issue.id);
    let mut total = store.list_dispatches(root_id)?.len() as u64;
    for c in store.list_children(root_id)? {
        total += store.list_dispatches(c.id)?.len() as u64;
    }
    Ok(total)
}

/// 三态处置动作（由 verdict + 重派预算 + auto_accept 纯函数推导；单测钉死）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReviewAction {
    /// PASS + auto_accept：评论 + 状态推进 done。
    AutoAccept,
    /// PASS 不自动收货：评论「待人工确认」，状态保持 in_review。
    SuggestManual,
    /// FAIL 且重派预算未耗尽：评论差距 + 重开重派。无限模式下 UNSURE 也
    /// 走此动作（带「无法定案」意见继续派）。
    Redispatch,
    /// UNSURE（含解析失败）或 FAIL 预算耗尽：评论转人工，状态保持
    /// in_review（交付线程在场，人工看完直接定 done/重派）。
    EscalateHuman,
}

/// 三态处置决策表（`round` = 已发生重派次数 = 派发行数 − 1）。
/// `unlimited` = board.unlimited_mode（全自动流转 /，用户裁定
/// ）：FAIL 重派预算视为 ∞、UNSURE 不转人工继续重派——无条件
/// 强制流程运转。estop 不受影响（保险丝非护栏）。
pub(crate) fn decide_review_action(
    verdict: nemesis_board::ReviewVerdict,
    round: u64,
    max_redispatch: u32,
    auto_accept: bool,
    unlimited: bool,
) -> ReviewAction {
    match verdict {
        nemesis_board::ReviewVerdict::Pass if auto_accept => ReviewAction::AutoAccept,
        nemesis_board::ReviewVerdict::Pass => ReviewAction::SuggestManual,
        nemesis_board::ReviewVerdict::Fail if unlimited || round < u64::from(max_redispatch) => {
            ReviewAction::Redispatch
        }
        // 无限模式：UNSURE 带「无法定案」意见继续重派（不转人工）。
        nemesis_board::ReviewVerdict::Unsure if unlimited => ReviewAction::Redispatch,
        _ => ReviewAction::EscalateHuman,
    }
}

// ---------------------------------------------------------------------------
// P2A 能力类失败保护（双端真机根修）：worker 上报的结构化
// fail_class 驱动重派决策——能力类失败（validation_budget / escalation）在
// 同一 worker/模型上是确定性失败形态，同目标重派大概率原样复现（
// 校验预算耗尽连烧两轮重派预算）。
// ---------------------------------------------------------------------------

/// 安全管线 deny 反馈的稳定签名（识别刻度）。worker 侧工具被安全 8 层
/// 拦截时，deny 文本以该前缀回灌对话（tool_dispatch.rs deny 臂渲染，
/// discipline.rs / tool_adapter.rs / lsp_tool.rs 同款字面量——四处渲染
/// 形态在 nemesis-agent 侧保持一致；本 crate 不 import nemesis-agent 的
/// 私有字面量，用字面量定义并在此单一收口）。签名含 emoji：纯文本提及
/// （如 worker grep 本仓库源码命中的结果行）不含 emoji，不触发。
pub(crate) const SECURITY_DENY_SIGNATURE: &str = "⛔ SECURITY BLOCKED";

/// ② 分类→重派策略映射（b 泛化，替代原 CAPABILITY_FAIL_CLASSES
/// 三值集合）：fail_class → 重派处置语义的统一定义。分类存在时映射表
/// 优先于纯预算逻辑；无分类（None）保持现状预算逻辑（兼容不变）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailClassPolicy {
    /// 瞬态：同节点重试有意义（llm_timeout / llm_rate_limit / llm_failure /
    /// empty_result）——现状预算逻辑，不加闸。
    TransientRetry,
    /// 能力/授权类：同目标重放大概率复现——换节点优先（validation_budget /
    /// escalation / mandate_violation / exec_failed），无可换节点转人工。
    /// 原三值能力集（P2A）语义 + exec_failed（保守：同能力类处理）。
    CapabilitySwitch,
    /// 环境类：换节点重试（environmental / resource_conflict）——不同节点
    /// 环境不同，同目标重放无意义；无可换节点转人工（装配/错峰建议）。
    SwitchNode,
    /// 冻结：副作用后果不明，不自动重派转人工（unknown_side_effect；
    /// token_budget 语义同族——其专用闸在 Redispatch 臂更早处拦截，此处
    /// 收录是为映射矩阵完整性）——unlimited 不豁免。
    Freeze,
}

/// 纯函数映射（单测钉死全矩阵）：类值 → 重派策略。值集与
/// latest_fail_class 的 KNOWN 白名单一一对应（双端同步纪律）。
pub(crate) fn redispatch_policy(fc: &str) -> FailClassPolicy {
    match fc {
        "environmental" | "resource_conflict" => FailClassPolicy::SwitchNode,
        "unknown_side_effect" | "token_budget" => FailClassPolicy::Freeze,
        // 安全拦截（批3）：worker 被安全管线拦停 = 策略墙（同目标重派必
        // 再拦）；无人值守窗内残余 deny = 用户显式 deny 规则 / 结构性硬墙
        // / fail-closed——绕用户 deny 规则改道不是无人值守有权做的事。
        // unlimited 不豁免（Freeze 语义，unlimited 放大的是重派次数不设限，
        // 不是「无视安全策略墙」）。
        "security_denied" => FailClassPolicy::Freeze,
        "llm_timeout" | "llm_rate_limit" | "llm_failure" | "empty_result" => {
            FailClassPolicy::TransientRetry
        }
        // validation_budget / escalation / mandate_violation / exec_failed
        _ => FailClassPolicy::CapabilitySwitch,
    }
}

/// 已知失败类值白名单（双端同步纪律：与 classify_terminal_failure 的
/// 值集同步演化——该函数发出什么，这里才认什么；llm_rate_limit 补认、
/// token_budget、② b 补 environmental/resource_conflict/unknown_side_effect
/// ——环境特征细分 + worker 六词自报桥）。
pub(crate) const KNOWN_FAIL_CLASSES: [&str; 13] = [
    "validation_budget",
    "llm_timeout",
    "llm_failure",
    "llm_rate_limit",
    "empty_result",
    "escalation",
    "token_budget",
    // b（三期）：worker 侧 mandate 执行面守卫终局
    //（授权面/时限/预算违规——同目标重派授权状态不变，大概率复现）。
    "mandate_violation",
    "exec_failed",
    // ② b：环境/资源类（worker 六词自报 + exec
    // 兜底环境特征细分——换节点重试有意义）与副作用不明类（当前无 B 端
    // 自动生产者，识别即冻结不自动重派，防伪造面同步收口）。
    "environmental",
    "resource_conflict",
    "unknown_side_effect",
    // 批3：安全拦截（worker 会话证据命中 deny 签名时由
    // resolve_fail_class 置顶覆盖产出）——重派必再拦，识别即冻结。
    "security_denied",
];

/// 从评论线程提取最新一条结构化失败分类（write_back_board_dispatch 在
/// ⛔ 失败评论尾部落 `fail_class: <class>` 标记行，gateway.rs 唯一写入点）。
/// 只认已知类值（防 worker 文本/人工评论误触发未知值）；找不到 = None
///（旧 worker / 无失败评论路径）。扫描自最新评论起——重派轮次取最新失败。
/// 批4-1 起本函数是**回落臂**：列在手的新单据走
/// [`resolve_latest_fail_class`]（评论标记行降级为人读镜像）。
pub(crate) fn latest_fail_class(comments: &[nemesis_board::Comment]) -> Option<&'static str> {
    comments.iter().rev().find_map(|c| {
        c.content.lines().find_map(|line| {
            let t = line.trim();
            let v = t.strip_prefix("fail_class: ")?;
            KNOWN_FAIL_CLASSES.iter().find(|k| **k == v.trim()).copied()
        })
    })
}

/// 失败分类唯一收口（批4-1 评论去 IPC 化）：列优先 + 评论 parse 回落。
/// 最新派发行 `fail_class` 列**非 NULL 即权威**（写回漏斗写回终结即
/// 落列：失败 = 分类值，成功 / 未分类失败 = 空串）——不做评论线程回扫
/// （历史轮次的失败类不复活：冻结类失败人工处置后，新一轮交付的评审
/// FAIL 不得被旧类名再冻结一次；列值不在 KNOWN 白名单 = None——空串 /
/// 守卫合成值同语义，列是传输不做值域校验，白名单语义在消费端）。列
/// 为 NULL = 列协议未覆盖的行（升级前旧数据 / sweep 超时落定 / 发送
/// 失败回滚 / 列写失败 / 在途行）→ 评论标记行 parse 回落（此前轮次
/// 最近一次分类——sweep 前置预判「此前轮次分类」的既有语义，零迁移
/// 过渡）。
pub(crate) fn resolve_latest_fail_class(
    dispatches: &[nemesis_board::models::DispatchRecord],
    comments: &[nemesis_board::Comment],
) -> Option<&'static str> {
    if let Some(v) = dispatches.last().and_then(|d| d.fail_class.as_deref()) {
        return KNOWN_FAIL_CLASSES.iter().find(|k| **k == v).copied();
    }
    latest_fail_class(comments)
}

/// 失败类别的转人工建议文案（与类值一一对应；未知类走兜底）。② b
/// 起 caption 文案随 redispatch_policy 映射同步扩展（映射新增闸类别 =
/// hint 必有对应条目）。
pub(super) fn capability_fail_hint(fc: &str) -> &'static str {
    match fc {
        "validation_budget" => {
            "可选处置：\n- 在 Dashboard「模型」页对 worker 的模型跑 model probe 校准能力档位，或 `model set-tier` 调高档位\n- 人工改派其它节点（不同模型可能胜任）\n- 若确认是偶发，可人工直接重派原节点"
        }
        "escalation" => {
            "可选处置：\n- 改写任务描述或拆小粒度后人工重派（换一种思路打破循环）\n- 人工改派其它节点尝试"
        }
        "mandate_violation" => {
            "可选处置：\n- 换节点重派（master 将重签新 mandate，重新授权）\n- 人工检查授权模板/时限/预算设置，或检查节点用户权限"
        }
        "exec_failed" => {
            "可选处置：\n- 查看失败评论中的现象与失败类别，人工判断环境/任务形态问题\n- 换节点重派；确认是任务形态问题则改写任务描述后重派"
        }
        "environmental" => {
            "可选处置：\n- 换节点重派（目标节点可能具备缺失依赖）\n- 人工在本节点装配缺失环境（worker 契约已授权便携装配，装配事实应已留证于失败评论）"
        }
        "resource_conflict" => {
            "可选处置：\n- 换节点或错峰重派（避开资源冲突窗口）\n- 人工检查 [TOUCH] 声明与并行任务是否冲突，必要时调整派发时序"
        }
        "unknown_side_effect" => {
            "可选处置：\n- 人工检查失败报告中的副作用描述，确认影响范围\n- 处置干净（清理/回滚）后人工重派；影响不明时不要盲目重派"
        }
        "security_denied" => {
            "可选处置：\n- 查看失败评论中被拦截的操作原文，人工确认拦截是否合理\n- 若属误伤（任务必需操作被策略挡下），调整安全策略/deny 规则后人工重派\n- 拦截合理则不要改道绕行——调整任务形态或人工执行"
        }
        _ => "请人工检查 worker 状态后裁决（重派 / 换节点 / 调整模型）。",
    }
}

/// 评审上下文：一段评审 fresh（`allow_selfcheck=true`，配置闸在
/// review_issue 内现读）；二段评审带 evidence 且 `allow_selfcheck=false`
/// ——取证只带一程，二段结论直接处置（防取证-评审乒乓死循环）。
/// `retry` = 已消耗的评审自身失败自动重评次数
///（failure_retries 预算记账，随重评链传递）。
#[derive(Debug, Clone)]
pub(super) struct ReviewCtx {
    pub(super) allow_selfcheck: bool,
    pub(super) evidence: Option<String>,
    pub(super) retry: u32,
    /// v3 批次 3（B7）：被验收执行会话的会话键——评审 LLM 调用的报文
    /// 随该会话落其 home/llm/。本机派发 = `board_dispatch:{task_id}`（会话
    /// 在本机真实存在）；远端派发/重评/二段 = None（派生键落 `_no_session`
    /// 安全网——执行会话在 worker 侧，master 侧无本地绑定，读侧解析恒
    /// None，诚实兜底）。
    pub(super) exec_session_key: Option<String>,
}

impl ReviewCtx {
    // 测试专用首段评审构造器：唯一消费方是 cfg(test) 的 tests.rs（10 处）。
    // 生产代码零调用 → 非 test 构建下 dead_code 堵闸（BUG-20261201-144，
    // CI Linux clippy exit 101）。cfg(test) 门掉：release 产物不携带死代码，
    // test 构建下有消费方不触发 lint。
    #[cfg(test)]
    pub(super) fn first_stage() -> Self {
        Self {
            allow_selfcheck: true,
            evidence: None,
            retry: 0,
            exec_session_key: None,
        }
    }
}

/// 触发验收（fire-and-forget；调用方在 write_back in_review 路径调用）。
/// 评审/收口链后台任务的统一观察壳（panic 留痕闭环）：决策链的
/// fire-and-forget spawn 共用。任务 panic（JoinError）不再无声——ERROR
/// 日志 + issue 系统评论留痕（`issue_id=None` 的项目级任务只记日志——
/// 项目没有单一 issue 可挂）；任务被取消（关机/estop）= 正常流不留痕。
/// 事故固化：planner 截断 panic 杀死规划任务、看板零留痕，
/// 用户体感「建了不动」——无人值守链路的后台任务死亡必须看板可见
/// （日志只有翻日志的人看得到）。
/// 后台任务 panic 看护（评审/重规划等 fire-and-forget 任务共用）：任务
/// panic → 日志 + issue 评论显形；取消（关机/estop）= 正常流静默。
/// pub(crate)：board_replan.rs 重规划起草共用。
pub(crate) fn spawn_watched<F>(
    store: Arc<nemesis_board::BoardStore>,
    node_id: String,
    issue_id: Option<i64>,
    what: &'static str,
    fut: F,
) where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let handle = tokio::spawn(fut);
    tokio::spawn(async move {
        if let Err(je) = handle.await {
            if !je.is_panic() {
                return; // 任务被取消（关机/estop）= 正常流
            }
            let msg = nemesis_utils::string_utils::panic_message(je.into_panic());
            let short: String = msg.chars().take(300).collect();
            error!("[BoardReview] {what}后台任务 panic：{short}");
            if let Some(issue_id) = issue_id {
                let _ = post_review_comment(
                    &store,
                    issue_id,
                    &node_id,
                    &format!(
                        "❌ {what}后台任务异常终止（内部错误 panic）：{short}——请人工检查或重试"
                    ),
                );
            }
        }
    });
}

/// 看板项目会话键 + 物化兜底（2026-12-01 批次 2 报文归因）：有项目归属
/// 的轮次（执行轮/评审轮/master 轮/spill）传 `board:project:{pid}` 作
/// log_session_key，报文收拢进项目会话 home/llm/。传键前幂等物化（计划
/// §五.6）——project.create 物化漏接时自愈，防整链静默落 _no_session；
/// 物化未成立 lenient warn 照传（读侧解析不铸 home，本轮落 _no_session
/// 安全网，与建项目主流程同纪律）。None = 无项目归属（调用方维持现状）。
pub(crate) fn board_project_log_key(project_id: Option<i64>) -> Option<String> {
    let pid = project_id?;
    let key = nemesis_path::session_kind::board_project_session_key(pid);
    if nemesis_agent::session_home::get_or_create_session_home(&key).is_none() {
        warn!(
            "[BoardReview] 项目会话 home 物化兜底未成立（key={key}）：本轮报文暂落 _no_session 安全网"
        );
    }
    Some(key)
}

pub(crate) fn spawn_board_review(deps: BoardReviewDeps, issue_id: i64) {
    spawn_board_review_with_exec_key(deps, issue_id, None);
}

/// 带执行会话归因的评审触发（v3 批次 3 B7）：本机派发写回路径用——
/// 评审 LLM 报文随本机真实存在的 `board_dispatch:{task_id}` 执行会话落
/// 其 home/llm/。其余触发点（远端回调/重触发/归档回放）执行会话不在
/// 本机，走 [`spawn_board_review`]（None → `_no_session` 安全网）。
pub(crate) fn spawn_board_review_with_exec_key(
    deps: BoardReviewDeps,
    issue_id: i64,
    exec_session_key: Option<String>,
) {
    let store = deps.store.clone();
    let node_id = deps.identity.node_id().to_string();
    spawn_watched(store, node_id, Some(issue_id), "评审", async move {
        let ctx = ReviewCtx {
            allow_selfcheck: true,
            evidence: None,
            retry: 0,
            exec_session_key,
        };
        match review_issue(&deps, issue_id, ctx).await {
            Ok(outcome) if outcome => {}
            Ok(_) => {} // 跳过类结果已在 review_issue 内记日志
            Err(e) => warn!("[BoardReview] issue {issue_id} 评审失败：{e}（人工兜底）"),
        }
    });
}

/// 评审自身失败自动重评的延迟（秒）。给评审侧基础设施
/// 故障（LLM 限流/端点抖动）一个自愈窗口——立即重跑大概率撞同一个故障。
pub(super) const REVIEW_RETRY_DELAY_SECS: u64 = 60;

/// 延迟重评（fire-and-forget）。睡眠后重入 review_issue 同一入口——
/// estop 挂起闸、in_review 状态闸（人工已改状态让位）、S- 迟到守卫全部
/// 天然生效；ctx.retry 记账让重评再失败时预算判定继续累积。
pub(super) fn spawn_review_retry(deps: BoardReviewDeps, issue_id: i64, attempt: u32) {
    let store = deps.store.clone();
    let node_id = deps.identity.node_id().to_string();
    spawn_watched(store, node_id, Some(issue_id), "评审重试", async move {
        tokio::time::sleep(std::time::Duration::from_secs(REVIEW_RETRY_DELAY_SECS)).await;
        let ctx = ReviewCtx {
            allow_selfcheck: true,
            evidence: None,
            retry: attempt,
            exec_session_key: None,
        };
        match review_issue(&deps, issue_id, ctx).await {
            Ok(_) => {} // 跳过/闭环结果已在 review_issue 内记日志
            Err(e) => warn!("[BoardReview] issue {issue_id} 评审重试失败：{e}（人工兜底）"),
        }
    });
}

/// U-A（停车现场工程）：停车现场落盘（机器可读侧车
/// `<workspace>/board/handoffs/<NB-x>.json`）+ 返回人可读评论的档案注记
/// 尾巴。verdict_chain 从 U-C timeline 聚合提取（每轮决策全程链，单一
/// 真相源）。写失败只 WARN + 返回空串——停车评论照发（停车优先，档案
/// 缺席诚实）。
///
/// **防御性保留件（终局收口 goal）**：终局收口改造后 board_review 流程层
/// 不再有任何停车点调用本函数（牌不再点亮），机制保留作防御性保险
///（人工/外部工具显式构造停车现场的通道；needs_user 投影/前端徽标/恢复
/// 链同族保留）。dead_code 告警有意压住。
#[allow(dead_code)]
pub(crate) fn park_with_handoff(
    deps: &BoardReviewDeps,
    issue_number: &str,
    issue_id: i64,
    spec: nemesis_board::handoff::HandoffSpec,
) -> String {
    // 批三（无人值守加固）：停车推送发射（单一收口 = 本函数）。档案
    // 写失败不阻断通知（停车优先），推送失败同样只 WARN（notify.rs）。
    super::notify::emit_park_notice(
        &deps.home,
        &super::notify::ParkNotice {
            issue_number: issue_number.to_string(),
            issue_id,
            stop_kind: spec.stop_kind,
            suggested_action: spec.suggested_action,
            hint: spec.hint.clone(),
            resume_entry: spec.resume_entry.clone(),
        },
    );
    let chain = nemesis_board::handoff::verdict_chain_from(&deps.store, issue_id);
    // 意图指纹随档案落盘（挑战回路批 6 C 线数据源）：重派前的停车现场
    // 记住「当时的需求」，人工通道据此做「需求已变化」双向警告；取指纹
    // 失败不阻断停车（档案缺 intent_hash = 旧形态诚实降级）。
    let intent_hash = match deps.store.get_issue(issue_id) {
        Ok(issue) => Some(nemesis_board::intent_fingerprint_in_store(
            &deps.store,
            &issue,
            None,
        )),
        Err(e) => {
            warn!("[BoardReview] {issue_number} 停车意图指纹取值失败（档案不带哈希）：{e}");
            None
        }
    };
    match nemesis_board::handoff::write_handoff_with_intent(
        &deps.workspace,
        issue_number,
        issue_id,
        &spec,
        chain,
        intent_hash.as_deref(),
    ) {
        Ok(path) => format!(
            "\n\n📋 停车现场已存档：{}（人工续做：对本节点说「继续 {issue_number}」；\
             自动化续做：WSAPI `board.resume {{\"number\": \"{issue_number}\"}}`——\
             独立 ops 会话读档执行，不落用户聊天，结论回贴本单）",
            path.display()
        ),
        Err(e) => {
            warn!("[BoardReview] {issue_number} 停车档案写失败（评论照发）：{e}");
            String::new()
        }
    }
}

// ---------------------------------------------------------------------------
// 终局收口内核（2026-12-06 终局收口 goal 批 1）：「✋ 待你决策」牌消灭的
// 主漏斗——决策尾巴（升级烧尽 / 预算止损 / 策略墙 / 挑战烧尽 / 父单项目
// 未定等）不再停车等人裁决，走本函数如实终局：cancelled 终态 + 结构化
// 缺口评论 + 三通道通知 + 决策流审计，五件齐。牌（handoff 读写归档 /
// needs_user 投影 / 前端徽标）机制保留作防御性保险，流程层不再产生能
// 点亮它的状态。再战 = 用户主权（issue.reopen / 手动重派 / 调预算），
// 本漏斗不新增自动再战通道。
// ---------------------------------------------------------------------------

/// 终局收口上下文（缺口档案四要素；`gap_detail` 由调用方用
/// `render_gap_with_criteria` 等现成渲染产物填）。
pub(crate) struct TerminalClosure<'a> {
    /// GapKind slug（`GapKind::as_str` 词族；非 GapKind 语义的尾巴用同形
    /// slug，如 `challenge_chain_limit`）。
    pub gap_kind: &'a str,
    /// 人读缺口标签（评论标题行）。
    pub gap_label: &'a str,
    /// 差距正文（多行人读）。
    pub gap_detail: String,
    /// 已尝试阶梯摘要（多行人读）。
    pub tried: String,
    /// 再战途径（用户主权通道指引）。
    pub resume_hint: &'a str,
    /// 评论开头 @提及（交付 worker 知情；空串 = 无提及）。
    pub mention: String,
    /// mail 通知键（`mail_notify` 白名单键；预算熔断类站点传
    /// `board_budget`，其余默认 `board_upgrade`）。
    pub mail_key: &'a str,
    /// 审计 details 附加字段（round 计数/阶梯用量等每站点细节，合并进
    /// `record_auto_decide` details）。
    pub audit_extra: serde_json::Value,
}

/// 终局收口单一漏斗。返回 false = 未收口（已 Cancelled 幂等短路 / 状态
/// 机拒绝——诚实 WARN，调用方不再补停车）；true = 五件齐落地。
pub(crate) fn terminal_close_issue(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    closure: TerminalClosure<'_>,
) -> bool {
    // 幂等：已终局（并发收口 / 人工先关）→ 不重复评论不重复通知。
    if issue.status == IssueStatus::Cancelled {
        info!(
            "[BoardReview] issue {}({}) 已是 cancelled，终局收口幂等短路",
            issue.id, issue.number
        );
        return false;
    }
    let system = Actor::system("board-review");
    if let Err(e) = deps
        .store
        .transition_issue(issue.id, IssueStatus::Cancelled, &system)
    {
        warn!(
            "[BoardReview] issue {}({}) 终局收口状态转移失败：{e}",
            issue.id, issue.number
        );
        return false;
    }
    // 遗留停车档案归档（best-effort，缺席 = no-op）：终局 ≠ 等人，旧
    // 档案必须随收口熄灭（needs_user 投影消失），否则牌从旧停车残留在
    // 终局单上假亮。
    nemesis_workflow_core::funnel::archive_handoff_best_effort_in(&deps.workspace, &issue.number);
    // 结构化缺口评论（终局档案本体；无「待你决策」标记——牌不再点亮）。
    let body = format!(
        "{}⛔ 终局收口（{}）\n\n{}\n\n**已尝试**：\n{}\n\n**再战途径**：{}",
        closure.mention, closure.gap_label, closure.gap_detail, closure.tried, closure.resume_hint,
    );
    if let Err(e) = deps.store.add_comment(nemesis_board::NewComment {
        issue_id: issue.id,
        author: system.clone(),
        content: body.clone(),
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    }) {
        warn!("[BoardReview] issue {} 终局缺口评论落库失败：{e}", issue.id);
    }
    emit_terminal_notice(deps, issue, &closure, &body);
    // 决策流审计（GapKind 结构化进 details——审计行即结构化落点，无独立
    // disposition 表；决策流 tab / rollback 面同源可见）。
    let mut audit = serde_json::json!({
        "gap_kind": closure.gap_kind,
        "gap_label": closure.gap_label,
        "terminal": true,
    });
    if let (Some(obj), Some(ex)) = (audit.as_object_mut(), closure.audit_extra.as_object()) {
        for (k, v) in ex {
            obj.insert(k.clone(), v.clone());
        }
    }
    record_auto_decide(deps, issue.id, "terminal_close", closure.gap_kind, audit);
    // 第六件：落定联动（mixed 悬挂死锁根修，走全仓单一出口）。此前漏斗
    // 只终局本单——下游依赖单无出路（依赖闸只认 done、状态机无自动
    // reopen → 死链）、本单父单无人 sync（无下游时黄字悬挂）、终局顶层
    // 父单不触发项目收口检查（项目永不收口）。issue.cancel / issue.status
    // / board_issue 工具 / replan 全走 on_issue_settled（封存 + 父单同步
    // + 项目收口触发 + settle_dispatch_downlink——cancelled 分支内部即
    // cascade_cancel_dependents 级联取消，done 分支为 dependents 补派波），
    // 终局收口是同一落定语义必须同源，不得另搓第二套（横扫裁决：直接调
    // 级联会漏父单 sync 与项目收口臂）。父单/项目收口臂（子树已全终态）
    // 自动 no-op，无额外副作用。
    let cascaded = nemesis_web::handlers::board::on_issue_settled(
        &deps.store,
        Some(&deps.cluster),
        issue.id,
        &system,
    );
    if !cascaded.is_empty() {
        info!(
            "[BoardReview] issue {}({}) 终局收口级联取消下游 {} 单：{}",
            issue.id,
            issue.number,
            cascaded.len(),
            cascaded.join("、")
        );
    }
    info!(
        "[BoardReview] issue {}({}) 终局收口完成：{}（牌不再点亮，机制保留）",
        issue.id, issue.number, closure.gap_kind
    );
    true
}

/// 终局通知三通道（`emit_remediation_alert` 同构：铃铛 + mail + 出站
/// 推送；全部 best-effort 不阻塞收口）。pub(crate)：项目收口终局臂
///（父单已终态走不了内核 transition）直接复用本通道。
pub(crate) fn emit_terminal_notice(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    closure: &TerminalClosure<'_>,
    body: &str,
) {
    let title = format!("{} {}：{}", issue.number, issue.title, closure.gap_label);
    // ① 站内铃铛（REMEDIATION_ALERT 同 kind 族——订阅者 + 创建者收件）。
    if let Err(e) = deps.store.notify_dispatch_event(
        issue.id,
        nemesis_board::notification_kind::REMEDIATION_ALERT,
        body,
    ) {
        warn!("[BoardReview] issue {} 终局站内通知失败：{e}", issue.id);
    }
    // ② mail（调用方指定白名单键；预算熔断 = board_budget，默认 board_upgrade）。
    crate::mail_notify::try_notify(closure.mail_key, &format!("[看板终局] {title}"), body);
    // ③ 出站推送（park 推送面复用；stop_kind=terminal_closed 语义位）。
    super::notify::emit_park_notice(
        &deps.home,
        &super::notify::ParkNotice {
            issue_number: issue.number.clone(),
            issue_id: issue.id,
            stop_kind: "terminal_closed",
            suggested_action: "reopen_or_redispatch",
            hint: body.chars().take(400).collect(),
            resume_entry: "issue.reopen".to_string(),
        },
    );
}

// ---------------------------------------------------------------------------
// S 类自愈挂起通知（终局收口 goal 批 2）：瞬态故障持态站点（评审重试
// 烧尽 → sweep 重放自愈 / infra → 端点恢复探针自愈）的恢复是全自动的、
// 无需任何人裁决——挂起语义保留，但**不再写 handoff 档案**（牌永不亮）；
// 首拍仍发三通道通知（铃铛 + mail + 出站推送），告知非请求。
// ---------------------------------------------------------------------------

/// 挂起通知上下文（S 类站点首拍三通道）。
pub(crate) struct SelfhealPending<'a> {
    /// 挂起类别标签（评论/通知标题行，如「评审重试烧尽」）。
    pub kind: &'a str,
    /// 正文：原因 + 恢复链路说明（多行人读）。
    pub hint: String,
    /// mail 白名单键（默认 `board_upgrade`）。
    pub mail_key: &'a str,
}

/// S 类挂起首拍通知（best-effort 三通道；不写档案不落审计——挂起不是
/// 决策，恢复链路会自动续跑，续跑结果照常走既有评论/审计面）。
pub(crate) fn notify_selfheal_pending(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    pending: SelfhealPending<'_>,
) {
    let body = format!("⏸ {}（{}）\n\n{}", issue.number, pending.kind, pending.hint);
    // ① 站内铃铛。
    if let Err(e) = deps.store.notify_dispatch_event(
        issue.id,
        nemesis_board::notification_kind::REMEDIATION_ALERT,
        &body,
    ) {
        warn!("[BoardReview] issue {} 挂起站内通知失败：{e}", issue.id);
    }
    // ② mail。
    crate::mail_notify::try_notify(
        pending.mail_key,
        &format!("[看板挂起] {} {}", issue.number, pending.kind),
        &body,
    );
    // ③ 出站推送（stop_kind=selfheal_pending——推送面语义位，非牌）。
    super::notify::emit_park_notice(
        &deps.home,
        &super::notify::ParkNotice {
            issue_number: issue.number.clone(),
            issue_id: issue.id,
            stop_kind: "selfheal_pending",
            suggested_action: "auto_retry",
            hint: pending.hint.chars().take(400).collect(),
            resume_entry: "review.retrigger".to_string(),
        },
    );
}

/// 环境快照默认字段（最后派发 worker + 状态）——handoff `environment`
/// 的公共底座；调用方可按需补节点/模型细节。
///
/// **防御性保留件（终局收口 goal）**：board_review 流程层停车点全部摘除
/// 后本助手失去调用方（原供 park_with_handoff 各站点填 environment），
/// 与 park_with_handoff 同族保留。dead_code 告警有意压住。
#[allow(dead_code)]
pub(super) fn last_dispatch_env(
    dispatches: &[nemesis_board::models::DispatchRecord],
) -> serde_json::Value {
    match dispatches.last() {
        Some(d) => serde_json::json!({
            "last_worker": d.worker_id,
            "last_dispatch_state": d.state,
        }),
        None => serde_json::json!({ "last_worker": null }),
    }
}
