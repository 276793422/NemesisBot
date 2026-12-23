// ---------------------------------------------------------------------------
// board autopilot cron 触发 + 派发超时 sweep
// ---------------------------------------------------------------------------

// 唯一消费者 sweep_dispatch_timeouts 为 all(board,cluster) 门——随门收放，
// 免 board-only 裁剪构建 unused import。
#[cfg(all(feature = "board", feature = "cluster"))]
use tracing::warn;

/// 解析 `board-ap:{id}` → (store, autopilot)；store 不可用或 id 非法时报错。
#[cfg(feature = "board")]
fn resolve_autopilot_job<'a>(
    job_name: &str,
    board_store: Option<&'a std::sync::Arc<nemesis_board::BoardStore>>,
) -> Result<
    (
        &'a std::sync::Arc<nemesis_board::BoardStore>,
        nemesis_board::Autopilot,
    ),
    String,
> {
    let ap_id: i64 = nemesis_web::handlers::board::autopilot_id_from_job_name(job_name)
        .ok_or_else(|| format!("autopilot job 名无法解析: {job_name}"))?;
    let store = board_store.ok_or("board service not available (autopilot)")?;
    let ap = store
        .get_autopilot(ap_id)
        .map_err(|e| format!("autopilot #{ap_id} 加载失败: {e}"))?;
    Ok((store, ap))
}

/// cron on_job 的 board autopilot 分支（job 名 `board-ap:{id}`）：按规则
/// 模板建单（target 非空时经 backend_of 派发）并落 last_run_at；返回值进
/// job run 历史。disabled 规则到点跳过（启停是用户意图，不算故障）。
/// 全自动流转：auto_plan 规则经 moderator 槽自动拆解（槽晚填 OnceLock；
/// hub 传 None——cron 装配早于 web server，诚实降级无 SSE 推送）。
/// ④-g 统一编排（单变体）：backend_of = web 侧 `owning_backend_for_remote`
/// （执行体注册表空 = 集群未装配 = None；board-only 形态注册表恒空，
/// 「集群未运行，无法派发」语义与旧非 cluster 变体等价）。
#[cfg(feature = "board")]
pub(crate) fn fire_board_autopilot(
    job_name: &str,
    board_store: Option<&std::sync::Arc<nemesis_board::BoardStore>>,
    auto_plan: Option<&nemesis_web::handlers::board::AutoPlanContext>,
) -> Result<String, String> {
    let (store, ap) = resolve_autopilot_job(job_name, board_store)?;
    if !ap.enabled {
        return Ok(format!("autopilot「{}」已停用，跳过", ap.name));
    }
    let backend_of = |t: &str| nemesis_workflow_core::backend::owning_backend_for_remote(t);
    let out = nemesis_web::handlers::board::fire_autopilot(
        store,
        &backend_of,
        &ap,
        &nemesis_board::Actor::system("autopilot"),
        auto_plan,
    )
    .map_err(|e| format!("autopilot「{}」触发失败: {e}", ap.name))?;
    Ok(format!("autopilot「{}」已触发: {out}", ap.name))
}

/// 一轮派发超时清扫（①②，board 派发无人回报时的兜底）。逐条
/// dispatched 记录判定：
///   ① 派发超过 `timeout_secs` 未回报 → 超时失败；
///   ② worker 在注册表且明确离线、且距派发 ≥ 离线宽限期（600s，容忍抖动）
///      → 离线失败。peer 缺失不判——未发现的 worker 可能只是还没上线，
///      保守等超时。
/// `fail_dispatch_checked` 是竞态闸（state IN dispatched/running + generation
/// 等值，双闸代际扩展）：赢者补 ⛔ 系统评论 + dispatch_failed
/// 站内通知；输者（worker 恰好回报/代际已变）不动，下一轮自然不再列出。
///
/// （机制加固）：assisted 模式下清扫失败的 issue **回流验
/// 收决策链**——推进 in_progress → in_review 并把 issue_id 返回给调用方
/// spawn 标准评审 agent 定案。
///
/// （sweep 策略化）：`autonomous=true` 时失败判定不再一律落
/// 终态+回流，改走监察环自治链：
///   - 监察环预算（独立于 unlimited_mode 的硬防线）：派发轮次（派发行数
///     − 1）≥ `max_redispatch`（0=关自动重派）→ 🛑 冻结停车（评论+通知+
///     审计漏斗），**不回流评审链**（autonomous 前置 unlimited=true，评审
///     重派环会绕过本硬防线）；
///   - 冻结类失败分类（unknown_side_effect / token_budget）→ 🛑 冻结停车
///     （同形态）；
///   - 离线触发 / 环境类·能力类分类 → 换节点重派（加权 ranked 排除失败
///     worker），经 `dispatch_issue_core` 单一入口；
///   - 超时且瞬态类/无分类 → 同节点重派（现状预算逻辑语义）；
///   - 重派成功 → 🔁 审计评论 + record_auto_decide 单一审计漏斗，不回流
///     （等 worker 正常写回走标准评审）；无候选/重派失败 → 回落 assisted
///     骨架（回流评审链定夺）。
///
/// estop 不变量：急停生效中不做任何自治动作（整体回落 assisted）。
/// 返回值 = 需 spawn 评审的 issue_id 列表（assisted 路径 + 自治回落路径）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) fn sweep_dispatch_timeouts(
    deps: &crate::board::review::BoardReviewDeps,
    timeout_secs: u64,
    autonomous: bool,
    max_redispatch: u32,
) -> Vec<i64> {
    use crate::board::review::{
        FailClassPolicy, pick_sweep_switch_target, redispatch_policy, resolve_latest_fail_class,
    };

    // B1.5 漏斗收编：竞态赢者落定三件套（原 sweep_fail_settle）与回流
    // （原 sweep_reflow_to_review）已迁 nemesis_web::handlers::board::writeback
    //（结果回灌单一漏斗臂②③），本函数内调用点改走漏斗单一出口。

    /// 自治冻结停车：🛑 System 评论 + dispatch_failed 通知 +
    /// in_review 冻结（**不回流评审链**——autonomous 前置 unlimited=true，
    /// 评审重派环会绕过监察环硬防线）+ record_auto_decide 审计漏斗留痕。
    fn sweep_freeze_park(
        deps: &crate::board::review::BoardReviewDeps,
        rec: &nemesis_board::models::DispatchRecord,
        reason: &str,
        note: &str,
    ) {
        let store = &deps.store;
        if let Err(ce) = store.add_comment(nemesis_board::NewComment {
            issue_id: rec.issue_id,
            author: nemesis_board::Actor::system("board-sweep"),
            content: format!(
                "🛑 {reason}；{note}（task {}）。冻结转人工处置。",
                rec.task_id
            ),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        }) {
            warn!(
                "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                rec.issue_id
            );
        }
        if let Err(e) = store.notify_dispatch_event(
            rec.issue_id,
            nemesis_board::notification_kind::DISPATCH_FAILED,
            &format!("{reason}；{note}"),
        ) {
            warn!("[Board][Sweep] notify freeze (task {}): {e}", rec.task_id);
        }
        let _ = nemesis_web::handlers::board::reflow_to_review(store, rec.issue_id);
        crate::board::review::record_auto_decide(
            deps,
            rec.issue_id,
            "escalate_human",
            "fail",
            serde_json::json!({
                "source": "sweep",
                "reason": reason,
                "note": note,
                "task_id": rec.task_id,
            }),
        );
        warn!(
            "[Board][Sweep] issue {} 自治冻结停车：{reason}；{note}",
            rec.issue_id
        );
        // 触发点③：自治冻结停车 → 重规划起草（建议≠授权；
        // 本函数是同步 fn，spawn_replan_draft 内部有 runtime 在场闸——
        // 无 runtime 的直调方诚实跳过）。
        crate::board::replan::spawn_replan_draft(deps.clone(), rec.issue_id, "sweep_freeze");
    }

    const OFFLINE_GRACE_SECS: u64 = 600;
    let store = &deps.store;
    let cluster = &deps.cluster;
    let records = match store.list_active_dispatches() {
        Ok(r) => r,
        Err(e) => {
            warn!("[Board][Sweep] list active dispatches failed: {e}");
            return Vec::new();
        }
    };
    if records.is_empty() {
        return Vec::new();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // estop 不变量：急停生效中不做任何自治动作——整体回落 assisted 骨架
    // （评审链自会按 estop 停车语义处置）。
    let autonomous = autonomous && !deps.estop.is_engaged();
    let mut for_review: Vec<i64> = Vec::new();
    for record in records {
        let age = now.saturating_sub(record.dispatched_at.max(0) as u64);
        let offline = cluster
            .get_peer(&record.worker_id)
            .map(|p| !p.is_online())
            .unwrap_or(false);
        let timed_out = age >= timeout_secs;
        let offline_expired = offline && age >= OFFLINE_GRACE_SECS;
        if !timed_out && !offline_expired {
            continue;
        }
        // 离线优先定性（两者同真时离线语义更强：天然换节点类）。
        let offline_triggered = offline_expired;
        let reason = if offline_expired {
            format!("worker 离线（{age}s 无回报且节点已离线）")
        } else {
            format!("派发超时（{timeout_secs}s 无回报）")
        };
        // ---- 人优先槽位（拍板 b 形态）：自治重派前置闸 ----
        // 目标 worker 若已满载（在途派发 ≥ `board.worker_max_inflight`），
        // 本 tick **不 fail 不重派**（record 保持 active）：超时只是观测
        // 阈值，worker 可能仍在跑原任务；一旦 fail，issue 停在 in_progress
        //（状态机不允 in_progress→todo），而停车场候选只捞 backlog/todo
        // —— fail 之后再想停车就是死胡同。满载 skip + 去重 ⏸ 评论，下
        // tick 目标空闲自然走正常处置链。负载按「fail 后」口径算：被清扫
        // 记录自己占的槽先扣除（fail 正要释放它），否则单记录超时会被自己
        // 顶满的 cap 永久卡死。TOCTOU 小窗可接受——闸是 load-shedding
        // 启发式，不是正确性不变量（真派发还过 dispatch_issue_core 的
        // estop/状态/在途闸）。estop 已含在 autonomous 判定里。
        if autonomous {
            let cap = nemesis_web::handlers::board::board_flags_from_home(Some(&deps.home))
                .map(|c| c.worker_max_inflight)
                .unwrap_or(1);
            if cap > 0 {
                // 前置目标预选（与下方自治臂同款判定）：换节点类先挑候选
                //（此刻本 round 的 ⛔ 还没落，fail_class 只含此前轮次；
                // 漏斗 settle_dispatch_failure_checked 不写 fail_class 标记
                // 行 → 预选与臂内判定同源同值）；瞬态/无分类按原 worker 重试。
                let switch_pre = offline_triggered
                    || matches!(
                        resolve_latest_fail_class(
                            // 列优先（批4-1）：此刻本 round 写回未落（记录仍
                            // dispatched），列恒 NULL → 评论 parse 回落（此前
                            // 轮次）；与臂内判定同源同值。
                            &store.list_dispatches(record.issue_id).unwrap_or_default(),
                            &store.list_comments(record.issue_id).unwrap_or_default()
                        ),
                        Some(f) if redispatch_policy(f) != FailClassPolicy::TransientRetry
                    );
                let tentative = if switch_pre {
                    store
                        .get_issue(record.issue_id)
                        .ok()
                        .and_then(|i| pick_sweep_switch_target(deps, &i, &record.worker_id))
                } else {
                    Some(record.worker_id.clone())
                };
                if let Some(tentative) = tentative {
                    // 身份口径统一（dispatch_subissue_auto 同款）：归一化到
                    // 节点 id 后再查负载——防 name/id 双键分裂计数。
                    let canonical = cluster
                        .canonical_peer_id(&tentative)
                        .unwrap_or_else(|| tentative.clone());
                    let rec_key = cluster
                        .canonical_peer_id(&record.worker_id)
                        .unwrap_or_else(|| record.worker_id.clone());
                    let mut load = store.count_active_dispatch_by_worker().unwrap_or_default();
                    if let Some(slot) = load.get_mut(&rec_key) {
                        *slot = slot.saturating_sub(1);
                    }
                    // 超时豁免（满载互卡死锁根修）：load 里同样「已超时/离线
                    // 过期」的其他 dispatched 记录是假占用——执行链活着会在
                    // deadline 写回，超时即执行已死的证据，它们自己就是本
                    // sweep 的待收场对象，不该阻塞本记录处置。不剔除的话，
                    // 同 worker 多条孤儿互相占槽（cap=1 时 A 卡 B、B 卡 A），
                    // sweep 永不处置 → 死锁（实录 2026-12-05：进程被杀留下
                    // 双孤儿，NB-81/NB-82 每 20s 双暂缓循环永不解）。
                    // - 判据与主判定同口径；`timeout_secs > 0` 前置：0=不限
                    //   时没有「超时」概念（生产 0=关 sweep 不进来；测试用
                    //   0 造「全部立即超时」夹具语义，豁免不生效保住满载闸
                    //   测试面）；离线过期（OFFLINE_GRACE_SECS）是独立死亡
                    //   证据，不受此前置约束。
                    // - 遍历用现查（与 count 同源同时点），不用 tick 快照——
                    //   同 tick 内先前记录可能已被 settle（快照还是
                    //   dispatched），拿快照豁免会过度扣除真载荷槽位。
                    // - record 自己已在上方扣除，不重复；未超时记录照常计数
                    //   （worker 真载荷不被打扰）。TOCTOU 小窗同既有闸语义：
                    //   load-shedding 启发式，不是正确性不变量。
                    if timeout_secs > 0
                        && let Ok(actives) = store.list_active_dispatches()
                    {
                        for other in actives.iter() {
                            if other.task_id == record.task_id {
                                continue;
                            }
                            let other_age = now.saturating_sub(other.dispatched_at.max(0) as u64);
                            let other_offline = cluster
                                .get_peer(&other.worker_id)
                                .map(|p| !p.is_online())
                                .unwrap_or(false);
                            let other_expired = other_age >= timeout_secs
                                || (other_offline && other_age >= OFFLINE_GRACE_SECS);
                            if !other_expired {
                                continue;
                            }
                            let other_key = cluster
                                .canonical_peer_id(&other.worker_id)
                                .unwrap_or_else(|| other.worker_id.clone());
                            if let Some(slot) = load.get_mut(&other_key) {
                                *slot = slot.saturating_sub(1);
                            }
                        }
                    }
                    if nemesis_workflow_core::selector::inflight_full(&load, &canonical, cap) {
                        // 去重：最后一条 system 评论已是满载暂缓说明 → 不
                        // 重复落（20s 一 tick，不刷屏；与 dispatch_subissue_auto
                        // 共用 INFLIGHT_NOTICE_MARK，互见即去重）。
                        let already_noted = store
                            .last_system_comment(record.issue_id)
                            .ok()
                            .flatten()
                            .map(|c| {
                                c.contains(nemesis_workflow_core::selector::INFLIGHT_NOTICE_MARK)
                            })
                            .unwrap_or(false);
                        if !already_noted
                            && let Err(ce) = store.add_comment(nemesis_board::NewComment {
                                issue_id: record.issue_id,
                                author: nemesis_board::Actor::system("board-sweep"),
                                content: format!(
                                    "⏸ {}（{canonical} 在途 {inflight}/{cap}）：自动派发暂缓，监察环本 tick 不失败不重派，目标空闲后自动重估（task {}）",
                                    nemesis_workflow_core::selector::INFLIGHT_NOTICE_MARK,
                                    record.task_id,
                                    inflight = load.get(&canonical).copied().unwrap_or(0),
                                ),
                                parent_id: None,
                                ctype: nemesis_board::CommentType::System,
                            })
                        {
                            warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", record.issue_id);
                        }
                        warn!(
                            "[Board][Sweep] task {} 目标 {canonical} 在途派发已满（{}/{}），本 tick 暂缓失败处置",
                            record.task_id,
                            load.get(&canonical).copied().unwrap_or(0),
                            cap
                        );
                        continue;
                    }
                }
            }
        }
        // 竞态闸（双闸之一，代际扩展）：赢者才能收尾/自治。落定三件套
        //（账本收账 + ⛔ 评论 + dispatch_failed 通知）收编进漏斗
        // settle_dispatch_failure_checked 单一出口（B1.5 臂③）。
        let Some(rec) =
            nemesis_web::handlers::board::settle_dispatch_failure_checked(store, &record, &reason)
        else {
            continue;
        };
        if !autonomous {
            // assisted（现状行为，零回归）：回流验收决策链。
            if nemesis_web::handlers::board::reflow_to_review(store, rec.issue_id) {
                for_review.push(rec.issue_id);
            }
            continue;
        }

        // ---- 自治臂----
        // 监察环预算（独立于 unlimited_mode 的硬防线）：派发轮次 = 派发行数 − 1。
        let rounds = store
            .list_dispatches(rec.issue_id)
            .map(|v| v.len())
            .unwrap_or(1)
            .saturating_sub(1) as u64;
        if max_redispatch == 0 || rounds >= u64::from(max_redispatch) {
            sweep_freeze_park(
                deps,
                &rec,
                &reason,
                &format!("监察环重派预算耗尽（已 {rounds} 轮 ≥ 上限 {max_redispatch}）"),
            );
            continue;
        }
        // 失败分类 → 冻结类（unknown_side_effect / token_budget）不自动重派。
        let comments = store.list_comments(rec.issue_id).unwrap_or_default();
        let dispatches = store.list_dispatches(rec.issue_id).unwrap_or_default();
        let fc = resolve_latest_fail_class(&dispatches, &comments);
        if fc.map(redispatch_policy) == Some(FailClassPolicy::Freeze) {
            sweep_freeze_park(
                deps,
                &rec,
                &reason,
                &format!(
                    "失败分类 {} 判定冻结（副作用后果不明/预算语义），不自动重派",
                    fc.unwrap_or("?")
                ),
            );
            continue;
        }
        // 目标选取：离线触发 / 环境类·能力类分类 → 换节点（排除失败 worker）；
        // 瞬态类/无分类 → 同节点（现状预算逻辑语义）。
        let switch_first = offline_triggered
            || matches!(fc, Some(f) if redispatch_policy(f) != FailClassPolicy::TransientRetry);
        let issue = match store.get_issue(rec.issue_id) {
            Ok(i) => i,
            Err(e) => {
                warn!(
                    "[Board][Sweep] issue {} 读取失败（回落评审链）：{e}",
                    rec.issue_id
                );
                if nemesis_web::handlers::board::reflow_to_review(store, rec.issue_id) {
                    for_review.push(rec.issue_id);
                }
                continue;
            }
        };
        let target = if switch_first {
            pick_sweep_switch_target(deps, &issue, &rec.worker_id)
        } else {
            Some(rec.worker_id.clone())
        };
        let Some(target) = target else {
            // 无可换节点：自治重派不可行 → 回落评审链（预算/同因熔断/转人工
            // 漏斗接管——「无可换节点转人工」语义由评审链兑现）。
            if let Err(ce) = store.add_comment(nemesis_board::NewComment {
                issue_id: rec.issue_id,
                author: nemesis_board::Actor::system("board-sweep"),
                content: format!(
                    "🔁 {reason}；监察环无可用换节点候选（排除 {} 后空），回落验收评审链定夺（task {}）。",
                    rec.worker_id, rec.task_id
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", rec.issue_id);
            }
            if nemesis_web::handlers::board::reflow_to_review(store, rec.issue_id) {
                for_review.push(rec.issue_id);
            }
            continue;
        };
        // 自治重派走派发单一入口（EST-01/02 estop 闸 / 目标校验 / 拓扑
        // 闸全生效）；review_feedback 带失败原因（worker 侧可）。
        // B2.4 编排穿透收敛：执行面解析装配侧现求值，编排本体走核心 pub API。
        let backend =
            nemesis_web::handlers::board::resolve_remote_backend(&target, Some(cluster), store);
        match nemesis_workflow_core::dispatch::dispatch_issue_core(
            store,
            backend,
            rec.issue_id,
            &target,
            &nemesis_board::Actor::system("board-sweep"),
            Some(&reason),
        ) {
            Ok(_) => {
                // 🔁 审计评论 + 单一审计漏斗（对齐评审重派臂：成功后留痕）。
                // 不回流评审链：重派已发车，等 worker 正常写回走标准评审。
                if let Err(ce) = store.add_comment(nemesis_board::NewComment {
                    issue_id: rec.issue_id,
                    author: nemesis_board::Actor::system("board-sweep"),
                    content: format!(
                        "🔁 {reason}；监察环自动重派 → {target}（task {} 发起新派发）。",
                        rec.task_id
                    ),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                }) {
                    warn!(
                        "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                        rec.issue_id
                    );
                }
                crate::board::review::record_auto_decide(
                    deps,
                    rec.issue_id,
                    "redispatch",
                    "fail",
                    serde_json::json!({
                        "source": "sweep",
                        "trigger": if offline_triggered { "worker_offline" } else { "timeout" },
                        "target": target,
                        "task_id": rec.task_id,
                        "prior_rounds": rounds,
                        "fail_class": fc,
                    }),
                );
            }
            Err(e) => {
                // 派发 Err 三分诊（单实现）：estop / 竞态在途静默让位
                // （评审链自会按 estop 停车、并发触发源数秒内自己发车——
                // 对瞬时态写「回落评审链」评论是撒谎）；真失败诚实留痕 +
                // 回落评审链。
                match crate::board::review::triage_dispatch_err(
                    deps,
                    rec.issue_id,
                    "sweep 自治重派",
                    &e,
                ) {
                    crate::board::review::DispatchErrTriage::EstopFrozen => {}
                    crate::board::review::DispatchErrTriage::RaceYield => {}
                    crate::board::review::DispatchErrTriage::RealFailure => {
                        if let Err(ce) = store.add_comment(nemesis_board::NewComment {
                            issue_id: rec.issue_id,
                            author: nemesis_board::Actor::system("board-sweep"),
                            content: format!(
                                "🔁 {reason}；监察环自动重派 → {target} 失败：{e}；回落验收评审链定夺（task {}）。",
                                rec.task_id
                            ),
                            parent_id: None,
                            ctype: nemesis_board::CommentType::System,
                        }) {
                            warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", rec.issue_id);
                        }
                        if nemesis_web::handlers::board::reflow_to_review(store, rec.issue_id) {
                            for_review.push(rec.issue_id);
                        }
                    }
                }
            }
        }
    }
    for_review
}

// BUG-20261219-022：cov_tests 用例全部以 board 为前提，随 board feature 闸（裁剪配置下测试目标可编译）。
#[cfg(all(test, feature = "board"))]
mod cov_tests;
