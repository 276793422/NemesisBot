//! 派发选择器族（B2.2 ③-a 自 nemesis-web handlers/board/dispatch.rs 下沉，
//! 纯移动零语义）：required_role 归一 / 授予标签合并 / 匹配器全量排序 /
//! 耗时次级重排 / 兜底松弛三档 / 匹配失败明细 / 准入满载判定 / 自动派发判定。
//!
//! **候选切片签名**：本模块全部决策内核收 `candidates: &[PeerCandidate]`
//! （= [`nemesis_board::matcher::PeerCandidate`]，数据域单一真相源）——
//! 候选池的生产（在线节点投影 / backend declares 宣告）是调用方（web/bot
//! 适配层）的职责；内核只做「给定候选池上的匹配决策」，集群形态与假执行体
//! 形态共用同一决策面（混源解耦标准）。

/// 准入停车评论标记（与 PARK_NOTICE_MARK 分开：原因不同、去重不互斥）。
/// gateway sweep 监察环（nemesisbot）自治重派前置闸（人优先槽位）
/// 同款去重标记——两处共用一个标记，互见即去重（同一「目标满载」事实不
/// 双写评论），跨 crate。
pub const INFLIGHT_NOTICE_MARK: &str = "在途派发已达上限";

/// 准入判定（纯函数，单测直测）：目标 worker 在途派发数达到上限（上限
/// 大于 0 时）= 满，自动派发不派、留 backlog 等承接。gateway sweep
/// 监察环（nemesisbot）自治重派闸同源消费（人优先槽位），跨 crate。
pub fn inflight_full(
    load: &std::collections::HashMap<String, usize>,
    target: &str,
    cap: i64,
) -> bool {
    cap > 0 && load.get(target).copied().unwrap_or(0) as i64 >= cap
}

/// required_role 归一：角色词表（worker/coordinator）外的
/// 非空词转标签语义（追加进 required_tags）——词表内原样保留。四个派发
/// 匹配面共用（rank_dispatch_candidates / rebalance 重平衡 /
/// pick_fallback_target / match_failure_detail）。此前 pick_fallback_target
/// 独家丢弃词表外角色词（其余三处转 tags），兜底松弛丢标签后零约束、
/// 任意在线节点可接单（根修）。
pub fn normalize_dispatch_role(
    required_role: Option<&str>,
    required_tags: &[String],
) -> (Option<String>, Vec<String>) {
    // 词表判断小写归一（BUG-20261120-042）：planner LLM 输出的角色词大小写
    // 不受控（"Worker"/"COORDINATOR"），词表判断此前大小写敏感——词表内角色
    // 带大写即被误判词表外转标签：严格匹配全灭（无节点宣告该标签）+ 松弛
    // 阶梯丢标签后 role=None → coordinator 可接 worker 任务（角色纪律静默
    // 旁路），而认领闸（eq_ignore_ascii_case）与 rank_peers（双侧小写）都
    // 是大小写不敏感——同一输入派发面与认领面语义劈叉。四个匹配面共用本
    // 归一定义，在此对齐口径；词表内角色值小写化返回（required_backend
    // 解析期小写归一先例；下游 rank_peers/明细/认领闸本就大小写不敏感，
    // 归一纯为判类正确与展示一致）。
    match required_role.map(str::trim).map(str::to_ascii_lowercase) {
        Some(r) if !r.is_empty() && r != "worker" && r != "coordinator" => {
            let mut tags = required_tags.to_vec();
            tags.push(r);
            (None, tags)
        }
        Some(r) if !r.is_empty() => (Some(r), required_tags.to_vec()),
        _ => (None, required_tags.to_vec()),
    }
}

/// E（goal）：候选投影合并 master 授予标签（tags ∪ granted_tags）。
/// 查询失败按无授予处理（不阻塞派发）。
pub fn merge_granted_tags(
    store: &nemesis_board::store::BoardStore,
    mut candidates: Vec<nemesis_board::PeerCandidate>,
) -> Vec<nemesis_board::PeerCandidate> {
    let Ok(granted) = store.granted_tags_map() else {
        return candidates;
    };
    for c in &mut candidates {
        if let Some(g) = granted.get(&c.id) {
            for t in g {
                if !c.tags.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                    c.tags.push(t.clone());
                }
            }
        }
    }
    candidates
}

/// 匹配器全量排序（换节点重派的候选来源 + [`pick_target_by_matcher`]
/// 的统一定义）：候选池（调用方投影：在线节点 / backend declares）→
/// [`nemesis_board::rank_peers`] 匹配度降序全量返回。节点角色词表只有
/// worker/coordinator，planner 给的其他角色词（如 "qa"）转标签语义与
/// tags/category 匹配。**file: 锚点单返回空候选**（拓扑约束，见函数内
/// 注释）——消费方按各自语义回落（Same 重派/停车）。
pub fn rank_dispatch_candidates(
    store: &nemesis_board::store::BoardStore,
    candidates: &[nemesis_board::PeerCandidate],
    issue: &nemesis_board::Issue,
) -> Vec<String> {
    // required_role 归一：角色词表外的词转标签语义（进 required_tags）。
    let (required_role, required_tags) =
        normalize_dispatch_role(issue.required_role.as_deref(), &issue.required_tags);

    let load = store.count_active_dispatch_by_worker().unwrap_or_default();
    // 拓扑约束：file: 锚点单只能本节点执行，而远端候选池全是远端节点
    // ——返回空候选，让消费方走各自的「无候选」路径（换节点决策回落
    // Same(本节点) / 匹配器停车 / 冲突解决同节点重派），不产出注定被拓扑
    // 闸拒绝的非法目标。谓词统一定义 = has_file_anchor。
    if nemesis_board::anchor::has_file_anchor(issue.acceptance_criteria.as_deref().unwrap_or("")) {
        return Vec::new();
    }
    let input = nemesis_board::MatchInput {
        required_role: required_role.as_deref(),
        required_tags: &required_tags,
        required_profession: issue.required_profession.as_deref(),
        required_capabilities: &issue.required_capabilities,
        required_backend: issue.required_backend.as_deref(),
        description: &issue.description,
    };
    nemesis_board::rank_peers(&input, candidates, &load)
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// 匹配器选节点：取 [`rank_dispatch_candidates`] 榜首（先过耗时
/// 次级重排——见 [`duration_weighted_candidates`]）。
pub fn pick_target_by_matcher(
    store: &nemesis_board::store::BoardStore,
    candidates: &[nemesis_board::PeerCandidate],
    issue: &nemesis_board::Issue,
) -> Option<String> {
    duration_weighted_candidates(
        store,
        issue,
        rank_dispatch_candidates(store, candidates, issue),
    )
    .into_iter()
    .next()
}

/// 耗时估计次级重排。匹配器硬条件
/// 排序（分数↓负载↑）之后，按 (worker, required_profession) 历史耗时
/// 中位数把「同类任务跑得快」的节点提前——借鉴前代实现运行时估计器
/// （滑窗中位数 + 欠采样回落全局 + 无数据零干预），数据面 = 本仓现成的
/// `issue_dispatch` 完结派发表（master 侧单钟），无需新计时埋点。
/// 单候选 / 无样本 / 查询失败 → 原序返回（零行为变化红线）。与
/// 指纹稳定加权（成功率，board_review 侧）正交：本函数管速度。
pub fn duration_weighted_candidates(
    store: &nemesis_board::store::BoardStore,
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
            tracing::debug!(
                "[board] duration weighting (category={category}) reordered candidates: {ordered:?}"
            );
            ordered
        }
        Ok(_) => ranked,
        Err(e) => {
            tracing::warn!("[board] duration sample query failed (original order kept): {e}");
            ranked
        }
    }
}

/// 停车场兜底目标（集群完备性加固；三档化）。自动
/// 派发匹配不到节点时，为了任务做下去由「一个客户端」推进。返回
/// `(节点 id, 兜底说明)`；None = 不兜底（调用方走原停车路径）。
///
/// 语义（用户裁决钉住规则 / 三档默认 Role）：
/// - `Off` / 无在线节点 → None（兜底造不出客户端，诚实停车）。
/// - `dispatch_fallback_target` 钉住目标：按 name 或 id 精确匹配在线节点
///   （大小写不敏感）；**钉住的不在线 = None，不悄悄换人**（钉住即点名）。
/// - 未钉住：按档位走松弛阶梯——`Role` 档 ②保职能丢标签 → ③丢职能
///   保角色标签（worker/coordinator 纪律保留）；`Full` 档阶梯全开 ②③④。
///   rank_peers 同分按负载↑、id 字典序，确定性。
pub fn pick_fallback_target(
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    store: &nemesis_board::store::BoardStore,
    candidates: &[nemesis_board::PeerCandidate],
    issue: &nemesis_board::Issue,
) -> Option<(String, &'static str)> {
    use nemesis_config::DispatchFallbackMode;
    // 拓扑约束：file: 锚点单只能本节点执行，兜底候选
    // 全是远端节点——兜底产物必被拓扑闸拒绝，直接 None 走停车路径（与
    // 匹配器无候选同语义）。谓词统一定义 = has_file_anchor。
    if nemesis_board::anchor::has_file_anchor(issue.acceptance_criteria.as_deref().unwrap_or("")) {
        return None;
    }
    let cfg = board_cfg?;
    let depth = match cfg.dispatch_fallback {
        DispatchFallbackMode::Off => return None,
        DispatchFallbackMode::Role => nemesis_board::RelaxDepth::Role,
        DispatchFallbackMode::Full => nemesis_board::RelaxDepth::Full,
    };
    if candidates.is_empty() {
        return None;
    }

    // 1. 钉住目标：name/id 精确匹配在线节点；不在线诚实停车。
    if let Some(want) = cfg.dispatch_fallback_target.as_deref().map(str::trim)
        && !want.is_empty()
    {
        return candidates
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(want) || c.id.eq_ignore_ascii_case(want))
            .map(|c| (c.id.clone(), "指定兜底节点"));
    }

    // 2. 松弛排序（阶梯 = matcher::pick_relaxed：②保职能丢标签 →
    //    ③丢职能（保角色/标签）→ ④全松弛；无职能子单 ② 蜕化为旧「保
    //    角色丢标签」，行为不变）。角色归一走统一定义
    //    normalize_dispatch_role（词表外角色词转 tags——此前这里独家丢词，
    //    松弛丢标签后零约束，任意在线节点可接单）。
    let load = store.count_active_dispatch_by_worker().unwrap_or_default();
    let (role, tags) =
        normalize_dispatch_role(issue.required_role.as_deref(), &issue.required_tags);
    let base = nemesis_board::MatchInput {
        required_role: role.as_deref(),
        required_tags: &tags,
        required_profession: issue.required_profession.as_deref(),
        required_capabilities: &issue.required_capabilities,
        required_backend: issue.required_backend.as_deref(),
        description: &issue.description,
    };
    nemesis_board::pick_relaxed(&base, candidates, &load, depth)
}

/// 匹配失败明细（纯函数，单测直测）：要求 vs 每个候选
/// 差什么（与 rank_peers 同语义：required_role 精确、required_tags 交集
/// 非空；词表外角色词已在 rank_dispatch_candidates 归一进 tags）。
/// 输出人读行集，直接拼进停车评论——「差什么」一眼可见。
///
/// 判定面必须与决策面同构（BUG-20261115-001）：rank_peers 的 6 个硬条件
/// （role/tags/prof/tier/caps/backend）逐项在此有镜像——backend 闸是
/// fail-closed（节点未宣告 = 排除且不参与松弛），明细不查就会产出
/// 「全 ✓ 却无可匹配」的矛盾停车评论（真机 NB-3 实证）。
pub fn match_failure_detail(
    issue: &nemesis_board::Issue,
    candidates: &[nemesis_board::PeerCandidate],
) -> String {
    // 拓扑闸镜像（与 rank_dispatch_candidates 同源谓词 has_file_anchor）：
    // file: 锚点单的候选投影被决策面整体清空（锚点在派发端 workspace 实核，
    // 只能本节点执行），明细不得伪装成「无在线候选节点」误导诊断。
    if nemesis_board::anchor::has_file_anchor(issue.acceptance_criteria.as_deref().unwrap_or("")) {
        return "单子含 file: 类锚点（拓扑约束：锚点在派发端 workspace 实核，只能本节点执行），不参与远端节点匹配".to_string();
    }
    // 角色归一（统一定义 normalize_dispatch_role）：词表外角色词转标签。
    let (required_role, required_tags) =
        normalize_dispatch_role(issue.required_role.as_deref(), &issue.required_tags);
    if candidates.is_empty() {
        return "无在线候选节点".to_string();
    }
    // 职能需求：精确匹配语义 + tier 闸差值都要在停车评论里可见。
    let prof_need = issue
        .required_profession
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(nemesis_prompts::professions::meta::normalize_slug);
    let prof_min_tier = prof_need
        .as_deref()
        .and_then(nemesis_prompts::professions::meta::find_builtin)
        .map(|m| m.min_tier);
    // backend 需求归一（与 rank_peers 硬条件 6 同源：trim + 小写；空 = 不过闸）。
    let backend_need = issue
        .required_backend
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let mut lines = Vec::new();
    for c in candidates {
        let mut missing = Vec::new();
        if let Some(r) = &required_role
            && c.role.to_lowercase() != r.to_lowercase()
        {
            missing.push(format!("role≠{r}"));
        }
        // BUG-20261226-049：与 rank_peers 硬条件 2 同构（交集非空）——零交集才报缺。
        if !required_tags.is_empty()
            && !required_tags
                .iter()
                .any(|t| c.tags.iter().any(|x| x.eq_ignore_ascii_case(t.as_str())))
        {
            let have = if c.tags.is_empty() {
                "—".to_string()
            } else {
                c.tags.join("/")
            };
            missing.push(format!(
                "标签交集为空（需 {}，仅有 {have}）",
                required_tags.join("/")
            ));
        }
        if let Some(need) = &prof_need {
            let hit = c
                .professions
                .iter()
                .any(|p| nemesis_prompts::professions::meta::normalize_slug(p) == *need);
            if !hit {
                missing.push(format!("未宣告职能 {need}"));
            }
        }
        // tier 未知（None）= fail-open，不算缺口。
        if let Some(min_tier) = prof_min_tier
            && let Some(tier) = &c.tier
            && !nemesis_prompts::professions::meta::tier_allows(Some(tier), min_tier)
        {
            missing.push(format!("档位 {tier} 低于门槛 {min_tier}"));
        }
        // 环境能力硬条件：逐项查缺口（大小写不敏感精确词）。
        for need in &issue.required_capabilities {
            let need = need.trim();
            let hit = !need.is_empty()
                && c.capabilities
                    .iter()
                    .any(|x| x.trim().eq_ignore_ascii_case(need));
            if !hit {
                missing.push(format!("缺能力 {need}"));
            }
        }
        // backend 硬条件 6 镜像（fail-closed：节点未宣告 = 排除，与
        // rank_peers 同构；宣告值大小写不敏感精确比对）。
        if let Some(need) = &backend_need {
            let declared = c
                .runtime_backend
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let hit = declared.is_some_and(|b| b.to_lowercase() == *need);
            if !hit {
                match declared {
                    Some(b) => missing.push(format!("backend {b}≠{need}")),
                    None => missing.push(format!(
                        "未宣告 backend（需求 {need}；闸 fail-closed，需节点宣告同值 backend）"
                    )),
                }
            }
        }
        let tag_str = if c.tags.is_empty() {
            "—".to_string()
        } else {
            c.tags.join("/")
        };
        let prof_str = if c.professions.is_empty() {
            "—".to_string()
        } else {
            c.professions.join("/")
        };
        let cap_str = if c.capabilities.is_empty() {
            "—".to_string()
        } else {
            c.capabilities.join("/")
        };
        let backend_str = c
            .runtime_backend
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("—");
        lines.push(format!(
            "{} {}[role={},tags={},prof={},caps={},backend={}]{}",
            if missing.is_empty() { "✓" } else { "✗" },
            c.name,
            c.role,
            tag_str,
            prof_str,
            cap_str,
            backend_str,
            if missing.is_empty() {
                String::new()
            } else {
                format!(" 缺:{}", missing.join(","))
            }
        ));
    }
    lines.join("；")
}

/// 自动派发判定（纯函数，可单测）：config 开关开 **且** 指派对象是 worker。
/// 开关 = `config.json` 的 `board.auto_dispatch`（接口预留，默认 false；
/// 置 true 即激活）。
pub fn should_auto_dispatch(
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    assignee: Option<nemesis_board::AssignmentType>,
) -> bool {
    board_cfg.map(|b| b.auto_dispatch).unwrap_or(false)
        && assignee == Some(nemesis_board::AssignmentType::Worker)
}

#[cfg(test)]
mod tests;
