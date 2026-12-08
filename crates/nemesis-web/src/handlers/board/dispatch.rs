// 机械拆分：本文件内容由 board.rs 原样搬入（纯代码搬家，行为零变更）。

use super::*;

/// 急停发车护栏（F-，真机实证）：estop 生效中一切看板
/// 发车入口一律拒绝。与 `project.resume` 的「护栏三不变：estop 急停中
/// 拒绝恢复发车」同族——手动发车（issue.dispatch / issue.plan /
/// autopilot.run / project.create auto_start）都是发车面，此前唯独它们
/// 漏网（真机实证 estop ENGAGED 时 issue.dispatch 仍成功派出）。评审/
/// 清扫走保险丝挂起（board_review 检查点），语义不同不在此拦。
pub(super) fn refuse_dispatch_when_estopped(ctx: &RequestContext) -> Result<(), String> {
    if ctx
        .state
        .estop
        .as_ref()
        .map(|e| e.is_engaged())
        .unwrap_or(false)
    {
        return Err("⛔ 急停（E-STOP）生效中：派发被拒绝（先释放急停）".to_string());
    }
    Ok(())
}

/// `issue.dispatch` 实现（cluster 编译时）：解析派发目标 →
/// [`dispatch_issue_core`]。先做纯本地校验（目标），状态/重复派发闸在
/// core 内、集群缺失最后报——错误信息更有指向性，且校验矩阵不依赖集群
/// 实例（可单测）。
#[cfg(feature = "cluster")]
pub(super) async fn issue_dispatch(
    store: &Arc<BoardStore>,
    actor: Actor,
    ctx: &RequestContext,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    // F-：急停中拒绝发车（护栏，最便宜也最根本的一闸先行）。
    refuse_dispatch_when_estopped(ctx)?;
    let data = data.ok_or("missing data")?;
    let confirm_intent = data
        .get("confirm_intent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    manual_dispatch_with_intent_gate(store, actor, ctx, &data, confirm_intent, false).await
}

/// C 线意图哈希判定输入快照（挑战回路批 6）：停车档案/入口关闭锚/终结
/// 链数——判定所需的全部读面一次取齐（纯读不落盘）。
#[cfg(feature = "cluster")]
struct ManualResumeInputs {
    parked_intent_hash: Option<String>,
    gate_intent_hash: Option<String>,
    terminal_chain_count: usize,
}

/// C 线判定输入读取。入口关闭锚读 board.db `challenge_gate` 表（批4-4
/// 评论去 IPC 化——与 workspace 在场与否无关；读失败按无锚降级 +
/// warn，判定落到各自的保守臂）。停车档案/终结链数随 workspace 走，
/// workspace 缺席 = None/0（单测/极简装配诚实降级为旧无警告行为）。
#[cfg(feature = "cluster")]
fn manual_resume_inputs(
    store: &BoardStore,
    workspace: Option<&str>,
    issue: &nemesis_board::Issue,
) -> ManualResumeInputs {
    let gate_intent_hash = match store.challenge_gate_of(issue.id) {
        Ok(Some(gate)) => Some(gate.intent_hash),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(
                "[Board] issue {} 入口关闭记录读取失败，按无锚降级：{e}",
                issue.number
            );
            None
        }
    };
    match workspace {
        Some(ws) => {
            let ledger = nemesis_board::ChallengeChainLedger::load(std::path::Path::new(ws));
            let parked =
                nemesis_board::handoff::read_handoff(std::path::Path::new(ws), &issue.number)
                    .ok()
                    .and_then(|doc| {
                        nemesis_board::handoff::handoff_intent_hash(&doc).map(str::to_string)
                    });
            ManualResumeInputs {
                parked_intent_hash: parked,
                gate_intent_hash,
                terminal_chain_count: ledger.terminal_chain_count(issue.id),
            }
        }
        None => ManualResumeInputs {
            parked_intent_hash: None,
            gate_intent_hash,
            terminal_chain_count: 0,
        },
    }
}

/// 意图指纹 8 字符短形态（审计评论人读；全文在停车档案 JSON）。
#[cfg(feature = "cluster")]
fn short_hash(h: &str) -> String {
    h.chars().take(8).collect()
}

/// C 线确认拦截载荷（前端弹确认框后带 `confirm_intent: true` 重发）。
#[cfg(feature = "cluster")]
fn confirmation_payload(
    store: &BoardStore,
    issue: &nemesis_board::Issue,
    check: &nemesis_board::ManualResumeIntentCheck,
) -> Result<serde_json::Value, String> {
    let (reason, message) = match check {
        nemesis_board::ManualResumeIntentCheck::IntentChanged { message, .. } => {
            ("intent_changed", message.clone())
        }
        nemesis_board::ManualResumeIntentCheck::UnchangedWithTerminalChain { message, .. } => {
            ("unchanged_with_terminal_chain", message.clone())
        }
        nemesis_board::ManualResumeIntentCheck::Clear => {
            return Err("内部错误：Clear 不产生确认载荷".into());
        }
    };
    let mut payload = serde_json::json!({
        "confirmation_required": true,
        "require": "confirm_intent",
        "reason": reason,
        "message": message,
        "issue": issue_to_view(store, issue)?,
    });
    if let nemesis_board::ManualResumeIntentCheck::IntentChanged {
        parked_hash,
        current_hash,
        ..
    } = check
    {
        payload["parked_intent_hash"] = serde_json::Value::String(parked_hash.clone());
        payload["current_intent_hash"] = serde_json::Value::String(current_hash.clone());
    }
    if let nemesis_board::ManualResumeIntentCheck::UnchangedWithTerminalChain {
        terminal_chain_count,
        ..
    } = check
    {
        payload["terminal_chain_count"] = serde_json::json!(terminal_chain_count);
    }
    Ok(payload)
}

/// C 线确认审计评论（确认重派留痕——人工决策点进单据时间线）。
#[cfg(feature = "cluster")]
fn record_confirm_audit(
    store: &BoardStore,
    issue_id: i64,
    check: &nemesis_board::ManualResumeIntentCheck,
) {
    let note = match check {
        nemesis_board::ManualResumeIntentCheck::IntentChanged {
            parked_hash,
            current_hash,
            ..
        } => format!(
            "🧭 人工重派确认：需求已变化（intent {} → {}），按新需求重派",
            short_hash(parked_hash),
            short_hash(current_hash)
        ),
        nemesis_board::ManualResumeIntentCheck::UnchangedWithTerminalChain {
            terminal_chain_count,
            ..
        } => format!(
            "🧭 人工重派确认：需求未变且已有 {terminal_chain_count} 条终结挑战链，\
             人工确认原样重派（风险已知）"
        ),
        nemesis_board::ManualResumeIntentCheck::Clear => return,
    };
    if let Err(e) = store.add_comment(NewComment {
        issue_id,
        author: Actor::system("board"),
        content: note,
        parent_id: None,
        ctype: CommentType::System,
    }) {
        tracing::warn!("[Board] 确认审计评论落库失败 issue={issue_id}：{e}（流程照常）");
    }
}

/// 人工派发共享管线（挑战回路批 6 C 线）：目标解析 → 意图哈希双向警告
/// 闸（警告未确认 = 拦截返回确认载荷，零副作用）→ 挑战终局停车源单解挂
/// （Blocked→Todo）→ [`dispatch_issue_core`] → 失败账清零。
///
/// `skip_intent_changed_warn`：行内编辑「保存并重派」通道传 true（改单
/// 本身即知情确认，免「需求已变化」警告）；「需求未变 + 已终结链」提示
/// 不受该旗标豁免（改单未真改意图的防呆，纯函数语义）。
#[cfg(feature = "cluster")]
pub(super) async fn manual_dispatch_with_intent_gate(
    store: &Arc<BoardStore>,
    actor: Actor,
    ctx: &RequestContext,
    data: &serde_json::Value,
    confirm_intent: bool,
    skip_intent_changed_warn: bool,
) -> Result<Option<serde_json::Value>, String> {
    let id = data
        .get("id")
        .and_then(|v| v.as_i64())
        .ok_or("missing field: id")?;
    let issue = store.get_issue(id)?;

    // 目标解析：显式 target 优先，否则取 worker 指派；manager_self 由
    // coordinator 本机执行（autopilot），不支持远端派发。
    let target = match get_opt_str(data, "target") {
        Some(t) if !t.trim().is_empty() => t.to_string(),
        Some(_) => return Err("target 不能为空".to_string()),
        None => match (&issue.assignee, &issue.assignee_id) {
            (Some(AssignmentType::Worker), Some(wid)) => wid.clone(),
            (Some(AssignmentType::ManagerSelf), _) => {
                return Err("manager_self 指派由 coordinator 本机执行，不支持远端派发".to_string());
            }
            _ => return Err("缺少派发目标：提供 target 或先把 issue 指派给 worker".to_string()),
        },
    };

    // ---- C 线意图哈希双向警告闸（挑战回路批 6）----
    // 纯读判定先行：警告未确认时返回确认载荷（零副作用——解挂/派发都不
    // 发生，用户取消确认框 = 单据原样）。warning 恒不硬阻断：带
    // `confirm_intent: true` 重发即过（审计评论留痕）。
    let inputs = manual_resume_inputs(store, ctx.state.workspace.as_deref(), &issue);
    let current = nemesis_board::intent_fingerprint_in_store(store, &issue, Some(&target));
    let check = nemesis_board::check_manual_resume_intent(
        inputs.parked_intent_hash.as_deref(),
        &current,
        inputs.terminal_chain_count,
        inputs.gate_intent_hash.as_deref(),
        skip_intent_changed_warn,
    );
    if !matches!(check, nemesis_board::ManualResumeIntentCheck::Clear) {
        if !confirm_intent {
            return Ok(Some(confirmation_payload(store, &issue, &check)?));
        }
        record_confirm_audit(store, id, &check);
    }

    // ---- 挑战终局停车源单解挂（挑战回路批 6）----
    // 终结挑战链（或入口关闭记录）在账的 Blocked 单 = 挑战回路终局停车
    // （预算耗尽诊断包 / 人工驳回遗留）——人工重派即明确恢复意图，
    // Blocked→Todo 后走正常派发闸。挑战处理中（活跃修订单在场）不在射程
    // ——dispatch_gates 状态闸以「挑战处理中」专属文案拒绝。无挑战证据的
    // Blocked 单保持旧行为（状态闸拒绝，防误解用户手动拉黑的单）。
    if issue.status == IssueStatus::Blocked && !is_challenge_suspended(store, &issue) {
        let challenge_parked = inputs.terminal_chain_count > 0 || inputs.gate_intent_hash.is_some();
        if challenge_parked {
            store.transition_issue(id, IssueStatus::Todo, &actor)?;
        }
    }

    let cluster = ctx.state.cluster.clone();
    // BUG-20261125-063：core 内含 git 仓库操作（ensure_repo/head_commit_hex/
    // export_head_tree，仓库越大越慢）+ staging 目录清除（remove_dir_all_
    // resilient 退避最坏 ~4.4s），async 上下文直调卡死 tokio worker
    // （BUG-20261118-172 同族纪律：外呼/退避不占 worker），移 spawn_blocking。
    // 派发是每次发车必经的高频路径，worker 卡顿会放大成整批会话排队。
    let out = {
        let store = store.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            dispatch_issue_core(&store, cluster.as_ref(), id, &target, &actor, None)
        })
        .await
        .map_err(|e| format!("派发任务执行失败: {e}"))??
    };
    // D：手动重派 = 人类明确意图 → 失败账清零（「人工处理后计数作废」
    // 在手动路径成真；熔断停车后 reopen 重派不再因存量 count 秒熔断）。
    // 批4-2 清账漏斗（nemesis-board `transient_retry` 三件套齐清）：除盘上
    // 熔断账外，进程内瞬态计数 + unlimited 告警去重集与评审链同进程——
    // 此前只清熔断账，残留计数顶格下一轮自动瞬态重试预算。清账失败不
    // 阻断派发结果（护栏非主路径）。workspace 未注入 = 跳过（测试形态）。
    if let Some(ws) = ctx.state.workspace.as_deref() {
        let mut ledger =
            nemesis_board::fail_streak::FailStreakLedger::load(std::path::Path::new(ws));
        nemesis_board::transient_retry::clear_issue_ledgers(
            &mut ledger,
            std::path::Path::new(ws),
            id,
        );
    }
    Ok(Some(out))
}

// 派发经验注入的检索：本体在 core dispatch（③-c-1；web 编排体
// ③-c-2 随迁 core 后，web 侧不再有调用点——直接用 core 路径）。

// /：基线下发（看板项目档案 goal 合并批）
//
// B1.5b 接缝化：BaselinePusher 族（推送器 + 静态槽 + 安装面 + 基线下发
// 管线）已迁 `cluster_backend.rs`（① 裁定：backend 能力化——类型携带
// nemesis-cluster 传输句柄，随集群外围件住）；estop 闸族（BOARD_ESTOP）
// 已迁 `core_state.rs`（② 裁定：入核心）。消费点经 mod.rs glob 再导出
// 照常解析。

// U-A（停车现场工程）：派发/拆解侧停车档案族（OnceLock 工作区根 +
// 写盘/归档/扫描）已下沉 nemesis-workflow-core funnel（B2.2 ③-b）；
// mod.rs `pub use nemesis_workflow_core::funnel::*` 再导出，
// handlers::board:: 路径与 super:: 引用照常解析。

/// 发车失败统一漏斗②臂：本体在 core funnel（③-b）——cluster_backend.rs
/// 的显式 `use dispatch::{...}` 路径经此再导出保持稳定（B2.4 才翻直连）。
/// 消费方全在 cluster-gated 代码内，board-only 形态不编译此行。
#[cfg(feature = "cluster")]
pub use nemesis_workflow_core::funnel::handle_send_failure;

/// 远端目标的执行 backend 解析（B1.4 ⑤ 混源统一裁决；B1.6 抽象修正 =
/// Option 化，集群缺席不再让核心持 cluster 硬依赖）：
/// 1. 注册表归属（[`owning_backend_for_remote`]，含 can_run 探针兜底）
///    优先——生产装配形态唯一真相源；
/// 2. 注册表全 miss + `cluster` 在场 → 临时 [`ClusterExecutionBackend`]
///    兜底（裸 cluster 直驱面：存量测试形态，经临时 backend 走与生产
///    完全相同的代码路径）；
/// 3. 两者皆缺（零集群调用面 / FakeBackend 全流程自证）= `None`——
///    调用方诚实报「集群未运行」（文案负例回归锁依赖）。
///
/// 核心编排（dispatch_issue_core）只消费本函数返回的 trait 对象，对
/// 「注册表/探针/临时」三个来源零感知——抽象无漏的判据之一。
/// B2.4 起 pub：编排穿透消费方（bot 评审链/conflict_resolver/board_bus/
/// sweep 监察环）在装配表达式内现求值，本体直调核心 pub API。
#[cfg(feature = "cluster")]
pub fn resolve_remote_backend(
    target: &str,
    cluster: Option<&Arc<nemesis_cluster::cluster::Cluster>>,
    store: &Arc<BoardStore>,
) -> Option<Arc<dyn ExecutionBackend>> {
    if let Some(owner) = owning_backend_for_remote(target) {
        return Some(owner);
    }
    cluster.map(|c| {
        Arc::new(ClusterExecutionBackend::new_with_store(
            c.clone(),
            store.clone(),
        )) as Arc<dyn ExecutionBackend>
    })
}

// 发车失败统一漏斗②臂（B1.4 ⑤）：本体已下沉 core funnel（③-b，
// 见上方再导出行）——统一收账语义（finish_dispatch FAILED + 账本 settle +
// 指派回滚 + ⛔ SEND_FAILURE_MARK 评论）单一真相源在 core。

// 派发五闸（B1.4 镜像合一的单一真相源）：estop / 冲突冻结 / 状态 /
// 已有未完结派发 / 未确认计划。本体已下沉 core gates（③-b）——mod.rs
// gates 择名再导出清单已扩 dispatch_gates，handlers::board:: 与 super::
// 路径照常解析。

/// 派发闸 → 登记 task + 派发绑定 → 推进 in_progress → fire-and-forget 发
/// peer_chat RPC。`issue.dispatch`（WSAPI）与 gateway 的 autopilot 定时
/// 触发共用。`target="self"` 在入口即委托本地执行面（五闸单一真相源 =
/// [`dispatch_gates`]，本地臂同源）
/// [`dispatch_issue_local`]（BUG 单点下沉，全部调用方生效）。
/// `cluster` 传 `None` 时本地闸先行、集群缺失
/// 最后报（校验矩阵不依赖集群实例，可单测）。`review_feedback`（Swarm
/// ）为 FAIL 重派专用——验收差距渲染进 dispatch prompt「上轮验收意见」
/// 段；常规派发传 `None`。
///
/// B2.4 编排穿透收敛：编排本体走核心 pub API
/// （`nemesis_workflow_core::dispatch::dispatch_issue_core`）——本薄适配器
/// 降为 pub(super)，只余 web 内部消费方（WSAPI issue_dispatch / rebalance /
/// 测试）；跨 crate 消费方（bot 评审链/board_bus/sweep 监察环）已翻直调。
#[cfg(feature = "cluster")]
pub(super) fn dispatch_issue_core(
    store: &Arc<BoardStore>,
    cluster: Option<&Arc<nemesis_cluster::cluster::Cluster>>,
    issue_id: i64,
    target: &str,
    actor: &Actor,
    review_feedback: Option<&str>,
) -> Result<serde_json::Value, String> {
    // 编排本体已下沉 core dispatch（B2.2 ③-c-2，纯移动零语义）——本薄
    // 适配器保 `handlers::board::dispatch_issue_core` 路径与签名稳定
    // （WSAPI issue_dispatch / sweep 直派 / rebalance / auto_dispatch 与
    // bot 评审链经此调用），内部只做执行面解析（注册表归属 → 临时集群
    // 适配器兜底 → None）后委托内核（解析上提零语义：纯读投影 + Arc
    // 构造，闸序不变）。
    let backend = resolve_remote_backend(target, cluster, store);
    nemesis_workflow_core::dispatch::dispatch_issue_core(
        store,
        backend,
        issue_id,
        target,
        actor,
        review_feedback,
    )
}

/// `issue.dispatch`（未编译 cluster）：派发即发集群 RPC，无从谈起。
#[cfg(not(feature = "cluster"))]
pub(super) async fn issue_dispatch(
    _store: &Arc<BoardStore>,
    _actor: Actor,
    _ctx: &RequestContext,
    _data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    Err("issue.dispatch 需要集群支持（cluster feature 未编译）".to_string())
}

// ---------------------------------------------------------------------------
// 人工通道（挑战回路批 6）：行内编辑保存并重派 + 驳回回灌
// ---------------------------------------------------------------------------

/// `issue.edit_and_dispatch` 实现（cluster 编译时）：行内编辑（描述/AC/
/// 标题等 patch 字段）+「保存并重派」闭环（挑战回路批 6 三通道之一）。
/// 编辑先落盘、后走 [`manual_dispatch_with_intent_gate`] 派发（skip=
/// true：改单本身即知情确认，免「需求已变化」警告）。挑战处理中
/// （活跃修订单在场）在编辑落盘**之前**拒绝——挂起期单据内容由修订
/// 评审生效面独占写，人工行内编辑不允许旁落。
#[cfg(feature = "cluster")]
pub(super) async fn issue_edit_and_dispatch(
    store: &Arc<BoardStore>,
    actor: Actor,
    ctx: &RequestContext,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    // 急停护栏（本命令含派发面，与 issue.dispatch 同闸先行）。
    refuse_dispatch_when_estopped(ctx)?;
    let data = data.ok_or("missing data")?;
    reject_nested_patch(&data)?;
    let id = data
        .get("id")
        .and_then(|v| v.as_i64())
        .ok_or("missing field: id")?;
    let issue = store.get_issue(id)?;
    if is_challenge_suspended(store, &issue) {
        let num = active_amendment_child(store, id)
            .map(|a| a.number)
            .unwrap_or_default();
        return Err(challenge_suspended_status_error(&num));
    }
    let confirm_intent = data
        .get("confirm_intent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // 编辑落盘（扁平 patch 字段复用 build_patch 单一解析；空 patch =
    // 无改动纯重派，合法）。
    let patch = build_patch(&data)?;
    store.update_issue(id, &patch, &actor)?;
    let out = manual_dispatch_with_intent_gate(
        store,
        actor,
        ctx,
        &data,
        confirm_intent,
        true, // 行内编辑通道：免「需求已变化」警告（IntentChanged 臂）
    )
    .await?;
    // 确认拦截 = 派发未发生：停车档案保留（还在等人），原样返回载荷。
    if out
        .as_ref()
        .is_some_and(|v| v.get("confirmation_required").is_some())
    {
        return Ok(out);
    }
    // 派发成功 = 停车已由人工处置收口：归档停车档案（清「在等人」徽标）。
    archive_handoff_best_effort(&issue.number);
    Ok(out)
}

/// `issue.edit_and_dispatch`（未编译 cluster）：同 issue.dispatch。
#[cfg(not(feature = "cluster"))]
pub(super) async fn issue_edit_and_dispatch(
    _store: &Arc<BoardStore>,
    _actor: Actor,
    _ctx: &RequestContext,
    _data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    Err("issue.edit_and_dispatch 需要集群支持（cluster feature 未编译）".to_string())
}

/// `challenge.reject` 实现（cluster 编译时）：驳回回灌（挑战回路批 6，
/// 拍板 #3 无纯否决通道）——驳回理由必须非空，终点 = 源单带反馈重派。
/// 步骤：修订单取消 → 挑战链收口（settled：人工裁定挑战不成立）→
/// 源单解挂（Blocked→Todo）→ 源单带反馈重派（`review_feedback` 走既有
/// 派发提示词「上轮验收意见」段）。全程系统评论留痕。
///
/// 竞态诚实边界：修订单评审在飞时驳回 = 评审后续动作以诚实失败收场
/// （链已收口 → record_round None → 停车档案写 Cancelled 单失败 WARN），
/// 不产生部分修订——生效面只在评审 PASS 后运行，驳回收口先于/并发于
/// 评审结论时评审结论不可达生效面（链状态闸）。
#[cfg(feature = "cluster")]
pub(super) async fn challenge_reject(
    store: &Arc<BoardStore>,
    actor: Actor,
    ctx: &RequestContext,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    // 急停护栏（终点含派发）。
    refuse_dispatch_when_estopped(ctx)?;
    let data = data.ok_or("missing data")?;
    // 驳回理由必填非空（拍板 #3：驳回必须带回信息，无纯否决）。
    let reason = get_opt_str(&data, "reason")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or("驳回必须携带非空 reason（反馈回灌重派，无纯否决通道）")?;
    let issue = if let Ok(number) = get_str(&data, "number") {
        store.get_issue_by_number(&number)?
    } else if let Some(id) = data.get("id").and_then(|v| v.as_i64()) {
        store.get_issue(id)?
    } else {
        return Err("challenge.reject 需要 number（NB-N）或 id 之一".into());
    };
    // 只对「挑战处理中」单生效（活跃修订单在场）；否则诚实拒绝——
    // 对无挑战单调用 = 调用方状态认知错误，不静默当普通重派。
    let Some(order) = active_amendment_child(store, issue.id) else {
        return Err(format!(
            "该单（{}）没有进行中的挑战（无活跃修订单），无需驳回",
            issue.number
        ));
    };
    if !is_challenge_suspended(store, &issue) {
        return Err(format!(
            "该单（{}）修订单 {} 未在挂起期（源单状态 {}），驳回通道不适用",
            issue.number, order.number, issue.status
        ));
    }

    // ① 修订单取消（评审回路随链收口诚实短路——见函数头竞态注记）。
    store.transition_issue(order.id, IssueStatus::Cancelled, &actor)?;
    // ①' 级联阻塞修订单下游依赖单（mixed 悬挂死锁横向扫同类根修；批 2
    // 反转：级联阻塞取代级联取消——环节不可抹除）：直写 Cancelled 不接
    // 级联 = 修订单若有拆解子单/依赖单则同款死链（依赖闸只认 done）。
    // 与 issue.cancel 同一级联机制（传导断路/父单同步/留痕全对齐），
    // 不另搓；下游冻结等待恢复，人工可 reopen/status 回 todo。
    let cascaded =
        super::cascade_block_dependents(store, ctx.state.cluster.as_ref(), order.id, &actor);
    if !cascaded.is_empty() {
        tracing::info!(
            "[Board] 挑战驳回（修订单 {}）级联阻塞下游 {} 单：{}",
            order.number,
            cascaded.len(),
            cascaded.join("、")
        );
    }
    // ② 挑战链收口：人工裁定挑战不成立（原需求正确）→ settled。
    if let Some(ws) = ctx.state.workspace.as_deref() {
        let mut ledger = nemesis_board::ChallengeChainLedger::load(std::path::Path::new(ws));
        ledger.close_chain(issue.id, "settled");
    }
    // ③ 评论留痕：源单（决策 + 反馈全文）+ 修订单（取消原因）。
    if let Err(e) = store.add_comment(NewComment {
        issue_id: issue.id,
        author: Actor::system("board"),
        content: format!(
            "🚫 挑战已人工驳回（修订单 {} 已取消）：按原需求带反馈重派。\n\n**驳回反馈（回灌重派）**：{reason}",
            order.number
        ),
        parent_id: None,
        ctype: CommentType::System,
    }) {
        tracing::warn!("[Board] 驳回评论落库失败 issue={}：{e}（流程照常）", issue.id);
    }
    if let Err(e) = store.add_comment(NewComment {
        issue_id: order.id,
        author: Actor::system("board"),
        content: format!(
            "🚫 修订单取消：挑战被人工驳回（反馈已回灌源单 {} 重派）",
            issue.number
        ),
        parent_id: None,
        ctype: CommentType::System,
    }) {
        tracing::warn!(
            "[Board] 修订单取消评论落库失败 issue={}：{e}（流程照常）",
            order.id
        );
    }
    // ④ 源单解挂（挑战受理挂起的 Blocked 由本通道唯一解除）。
    store.transition_issue(issue.id, IssueStatus::Todo, &Actor::system("board"))?;
    // ⑤ 带反馈重派（拍板 #3 终点）。目标解析同 issue.dispatch
    //（显式 target > worker 指派）。
    let target = match get_opt_str(&data, "target") {
        Some(t) if !t.trim().is_empty() => t.to_string(),
        Some(_) => return Err("target 不能为空".to_string()),
        None => match (&issue.assignee, &issue.assignee_id) {
            (Some(AssignmentType::Worker), Some(wid)) => wid.clone(),
            (Some(AssignmentType::ManagerSelf), _) => {
                return Err("manager_self 指派由 coordinator 本机执行，不支持远端派发".to_string());
            }
            _ => return Err("缺少派发目标：提供 target 或先把 issue 指派给 worker".to_string()),
        },
    };
    let cluster = ctx.state.cluster.clone();
    let store2 = store.clone();
    let target2 = target.clone();
    let reason2 = reason.to_string();
    let source_id = issue.id;
    let out = {
        let actor2 = actor.clone();
        tokio::task::spawn_blocking(move || {
            dispatch_issue_core(
                &store2,
                cluster.as_ref(),
                source_id,
                &target2,
                &actor2,
                Some(&reason2),
            )
        })
        .await
        .map_err(|e| format!("派发任务执行失败: {e}"))?
    };
    // 派发失败（含状态/集群闸拒绝）：收口已生效（修订单取消 + 链 settled +
    // 源单 Todo），评论已留痕——诚实报错，人工按评论续做（Todo 可直接重派）。
    let out = out?;
    // ⑥ 停车档案归档（源单历史停车档案随驳回收口清「在等人」）。
    archive_handoff_best_effort(&issue.number);
    let issue = store.get_issue(issue.id)?;
    Ok(Some(serde_json::json!({
        "rejected": true,
        "cancelled_order": order.number,
        "redispatched": true,
        "feedback": reason,
        "target": target,
        "issue": issue_to_view(store, &issue)?,
        "dispatch": out,
    })))
}

/// `challenge.reject`（未编译 cluster）：同 issue.dispatch。
#[cfg(not(feature = "cluster"))]
pub(super) async fn challenge_reject(
    _store: &Arc<BoardStore>,
    _actor: Actor,
    _ctx: &RequestContext,
    _data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    Err("challenge.reject 需要集群支持（cluster feature 未编译）".to_string())
}
// 项目状态联动（active → in_progress 首派语义，伴生效果失败只 WARN）：
// 本体已下沉 core cascade（B2.2 ③-b，零集群类型 store+project_id 纯效果
// 面）——mod.rs 单名再导出，handlers::board:: 与 super:: 路径照常解析。

/// 准入满载判定 + 停车评论标记：本体已下沉 core selector（B2.2 ③-a，
/// 混源共用单一决策面）；此处再导出保 `handlers::board::` 路径稳定
/// （gateway sweep 监察环 nemesisbot 跨 crate 消费，B37 人优先槽位）。
pub use nemesis_workflow_core::selector::{INFLIGHT_NOTICE_MARK, inflight_full};

/// 子单自动派发（依赖闸 + 匹配器选节点；confirm 派发波、补派触发器与
/// 停车场 sweep 共用的统一定义）。返回：`Ok(Some(out))` 已派出；
/// `Ok(None)` 暂缓（非待派状态 / 已有在途派发 / 依赖未满足 / 无匹配节点）；
/// `Err` 硬错误（派发核心失败；集群缺席 = 候选池空自然停车，不再 Err）。
///
/// `notify_park`：无匹配节点停车时是否做通知性动作（⏸ 系统评论去重落 +
/// 父单受阻联动）。发车波/补派触发器 = true；停车场 sweep 周期重试 =
/// false（静默，不因反复重试刷评论）。
///
/// B2.4 编排穿透收敛：编排本体走核心 pub API
/// （`nemesis_workflow_core::dispatch::dispatch_subissue_auto_core`）——
/// 本薄适配器降为 pub(super) **测试专用**（cfg(test)：生产消费方
/// cascade 补派 / bot 评审链 evidence 已翻直调，生产构建不携带）。
#[cfg(all(test, feature = "cluster"))]
pub(super) fn dispatch_subissue_auto(
    store: &Arc<BoardStore>,
    cluster: Option<&Arc<nemesis_cluster::cluster::Cluster>>,
    issue_id: i64,
    actor: &Actor,
    notify_park: bool,
) -> Result<Option<serde_json::Value>, String> {
    dispatch_subissue_auto_with_config(
        live_board_config().as_ref(),
        store,
        cluster,
        issue_id,
        actor,
        notify_park,
    )
}

/// [`dispatch_subissue_auto`] 的可测内核：board 配置显式入参（测试不碰
/// 进程级全局单例），兜底开关判定也走同一入口。B2.4 起降为 pub(super)
/// **测试专用**（cfg(test)，生产消费方已翻核心直调）。
#[cfg(all(test, feature = "cluster"))]
pub(super) fn dispatch_subissue_auto_with_config(
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    store: &Arc<BoardStore>,
    cluster: Option<&Arc<nemesis_cluster::cluster::Cluster>>,
    issue_id: i64,
    actor: &Actor,
    notify_park: bool,
) -> Result<Option<serde_json::Value>, String> {
    // 编排本体已下沉 core dispatch（③-c-2）——薄适配器：候选池投影
    // （matcher_candidates 单一入口）+ 执行面解析闭包（注册表归属 →
    // 临时集群适配器兜底）后委托内核。候选池上提零语义（纯读投影，
    // 提前求值不写任何状态）；集群缺席 = 候选池空 = 自然停车（台账
    // 裁定：原 Err 臂收敛，负例文案无断言依赖）。
    let candidates = cluster
        .map(|c| matcher_candidates(store, c))
        .unwrap_or_default();
    let backend_of = |t: &str| cluster.and_then(|c| resolve_remote_backend(t, Some(c), store));
    // 测试专用薄壳传空名册：专家阶梯不参与本壳测试（EXPERTS_BRIDGE 是
    // 进程级 OnceLock——专家面测试的 mock 桥会跨测试泄漏，板测试须对
    // 名册投影盲保持确定性 self 语义；生产消费方 cascade/sweep 直调带
    // live_experts_roster 投影）。
    nemesis_workflow_core::dispatch::dispatch_subissue_auto_core(
        board_cfg,
        store,
        &candidates,
        &backend_of,
        &[],
        issue_id,
        actor,
        notify_park,
    )
}

/// 停车场 sweep：对「待派态 + planner 来源或曾被自动派发暂缓」的
/// 候选重试 `dispatch_subissue_auto`（其自带状态/在途/依赖/匹配/兜底闸）。
/// 触发点 = 节点发现回调（gateway 装配接线）——节点上线、身份/tags 变更、
/// 周期 announce 刷新都会触发；重试仍不满足时**静默**（notify_park=false）。
/// 返回 `(候选数, 派出数, 失败数)`（观测用）。
///
/// B2.4 豁免注记：sweep 三件套保留 web 薄壳（装配消费面——bot cluster_init
/// 三横扫经此调用；编排本体在核心 `sweep_parked_dispatches_core`，见
/// `_with_config` 内委托）。
#[cfg(feature = "cluster")]
pub fn sweep_parked_dispatches(
    store: &Arc<BoardStore>,
    cluster: &Arc<nemesis_cluster::cluster::Cluster>,
    actor: &Actor,
) -> (usize, usize, usize) {
    sweep_parked_dispatches_notify(store, cluster, actor, false)
}

/// 周期兜底 ticker（F）专用入口：`notify_park=true`——首次停车落
/// ⏸ 评论 + 父单 blocked 显形（与直派路径同语义；去重保证重复 tick
/// 不刷屏），其余行为与 [`sweep_parked_dispatches`] 完全一致。
#[cfg(feature = "cluster")]
pub fn sweep_parked_dispatches_notify(
    store: &Arc<BoardStore>,
    cluster: &Arc<nemesis_cluster::cluster::Cluster>,
    actor: &Actor,
    notify_park: bool,
) -> (usize, usize, usize) {
    sweep_parked_dispatches_with_config(
        live_board_config().as_ref(),
        store,
        cluster,
        actor,
        notify_park,
    )
}

/// [`sweep_parked_dispatches`] 的可测内核：board 配置显式入参（测试不碰
/// 进程级全局单例）。编排本体已下沉 core dispatch（③-d，纯移动零语义）
/// ——薄适配器：候选池投影（matcher_candidates 单一入口）+ 执行面解析
/// 闭包（注册表归属 → 临时集群适配器兜底）+ LLM 端点封存态现场求值
/// （web 件 super::unavailable::frozen_now）后委托内核；进程级串行锁
/// 随迁 core 单一实例（三路触发源都经本薄层进内核，锁语义不变）。
#[cfg(feature = "cluster")]
pub fn sweep_parked_dispatches_with_config(
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    store: &Arc<BoardStore>,
    cluster: &Arc<nemesis_cluster::cluster::Cluster>,
    actor: &Actor,
    notify_park: bool,
) -> (usize, usize, usize) {
    let candidates = matcher_candidates(store, cluster);
    let backend_of = |t: &str| resolve_remote_backend(t, Some(cluster), store);
    nemesis_workflow_core::dispatch::sweep_parked_dispatches_core(
        board_cfg,
        store,
        &candidates,
        &backend_of,
        &crate::handlers::experts::live_experts_roster(),
        super::unavailable::frozen_now(),
        actor,
        notify_park,
    )
}

/// （goal）重平衡：节点 announce（上线/刷新）时，把其他 worker 手里
/// 「已派未开跑」（dispatched 且未 running）的排队单，按空闲 slot 挪给本
/// 节点——只从超载者（活跃 = 在途+排队 > cap，排队单存在即满载证据）偷
/// 队首；running 单不可迁移。新 worker 需满足该单角色/标签要求（同匹配器
/// 语义）。**file: 锚点单不偷**（[`nemesis_board::anchor::has_file_anchor`]，
/// 拓扑约束：转派远端必被派发拓扑闸拒绝——真机 / 实证取消后无法
/// 重派）。转派失败补偿：原排队派发已被取消，系统评论诚实留痕（issue 保
/// 留可重派状态，人工/autopilot 一发即活），不无声死透。竞态诚实边界：
/// task_cancel 下行到达前旧 worker 已出队开跑 → 任务照跑、其回写因
/// dispatch 已取消被写回幂等早退丢弃、重派新 task_id 正常执行（旧 worker
/// 白跑一轮，结果仍单份）。返回挪动单数。
#[cfg(feature = "cluster")]
pub async fn rebalance_queued_to_worker(
    store: &Arc<BoardStore>,
    cluster: &Arc<nemesis_cluster::cluster::Cluster>,
    target_worker_id: &str,
    actor: &Actor,
) -> usize {
    // 容量问询（B1.4 ④）：backend 报告在途上限（集群 backend 接 config
    // 读数，config 缺席 = 1）；None（不限）投影为 0 = 准入不生效，重平衡
    // 无意义。
    let cap = resolve_remote_backend(target_worker_id, Some(cluster), store)
        .and_then(|b| b.max_inflight(target_worker_id))
        .map(i64::from)
        .unwrap_or(0);
    if cap <= 0 {
        return 0; // 0=不限：准入不生效，重平衡无意义。
    }
    let Ok(load) = store.count_active_dispatch_by_worker() else {
        return 0;
    };
    let target_load = load.get(target_worker_id).copied().unwrap_or(0);
    if target_load >= cap as usize {
        return 0; // 目标已满载，无处可挪。
    }
    let free = cap as usize - target_load;
    let Ok(queued) = store.list_queued_dispatches_excluding(target_worker_id) else {
        return 0;
    };
    if queued.is_empty() {
        return 0;
    }
    // 可执行性校验：新 worker 需满足该单角色/标签要求（同匹配器语义，
    // 候选走 matcher_candidates 单一入口——授予标签参与判定）。
    let candidates: Vec<nemesis_board::PeerCandidate> = matcher_candidates(store, cluster)
        .into_iter()
        .filter(|c| c.id == target_worker_id)
        .collect();
    if candidates.is_empty() {
        return 0;
    }
    let target_candidate = candidates[0].clone();
    let Some(rpc) = cluster.rpc_client_arc() else {
        return 0;
    };

    let mut moved = 0usize;
    for d in queued {
        if moved >= free {
            break;
        }
        let from_load = load.get(&d.worker_id).copied().unwrap_or(0);
        if from_load <= cap as usize {
            continue; // 只从超载者（活跃 = 在途+排队 > cap，见函数注释）偷；普通欠载的排队单不动。
        }
        let Ok(issue) = store.get_issue(d.issue_id) else {
            continue;
        };
        // 拓扑约束（根）：file: 锚点单只能在派发端
        // workspace 实核，转派远端必被 dispatch_issue_core 拓扑闸拒绝——
        // 而本函数 cancel 先行、失败不可逆。跳过不偷（留在原队列，原节点
        // 空闲后自然出队），谓词统一定义 = has_file_anchor。
        if nemesis_board::anchor::has_file_anchor(
            issue.acceptance_criteria.as_deref().unwrap_or(""),
        ) {
            continue;
        }
        let (required_role, required_tags) =
            normalize_dispatch_role(issue.required_role.as_deref(), &issue.required_tags);
        let input = nemesis_board::MatchInput {
            required_role: required_role.as_deref(),
            required_tags: &required_tags,
            required_profession: issue.required_profession.as_deref(),
            required_capabilities: &issue.required_capabilities,
            required_backend: issue.required_backend.as_deref(),
            description: &issue.description,
        };
        // 新 worker 需满足要求（rank 命中才挪——重平衡不是无脑搬运）。
        if nemesis_board::rank_peers(&input, std::slice::from_ref(&target_candidate), &load)
            .is_empty()
        {
            continue;
        }

        // ① 取消旧排队派发：store 终态（dispatched → cancelled）+ task_cancel
        //    下行（fire-and-forget；竞态窗口=cancel 到达前已出队开跑 → 白跑，
        //    其回写被写回幂等早退丢弃）。
        //    Err（锁中毒/SQLite 故障）与 Ok(None)（竞态输了）语义分臂：
        //    两者都跳过本单重平衡（store 状态未变，保守退化 + 下轮 sweep 兜底），
        //    但 Err 必须留痕——否则 store 故障期重平衡全体静默空转排查无门。
        match store.cancel_dispatch(&d.task_id, actor) {
            Err(ce) => {
                tracing::warn!(
                    "[Board] 重平衡取消旧派发 store 失败 task_id={}：{ce}（跳过本单重平衡，留待下轮 sweep）",
                    d.task_id
                );
                continue;
            }
            Ok(None) => continue, // 已被终结（回报/超时先行）→ 跳过。
            Ok(Some(_)) => {}
        }
        let cancel_req = nemesis_cluster::rpc_types::RPCRequest {
            id: format!("rebalance-cancel-{}", d.task_id),
            action: nemesis_cluster::rpc_types::ActionType::Custom("task_cancel".to_string()),
            payload: serde_json::json!({ "task_id": d.task_id }),
            source: cluster.node_id().to_string(),
            target: Some(d.worker_id.clone()),
        };
        let _ = rpc.call(&d.worker_id, cancel_req).await;

        // ② 重派给新 worker（既有派发管线：拓扑硬闸/审计/经验注入照常）。
        match dispatch_issue_core(
            store,
            Some(cluster),
            d.issue_id,
            target_worker_id,
            actor,
            None,
        ) {
            Ok(_) => {
                moved += 1;
                if let Err(ce) = store.add_comment(nemesis_board::NewComment {
                    issue_id: d.issue_id,
                    author: nemesis_board::Actor::system("board"),
                    content: format!(
                        "↳ D0b 重平衡：排队单从 {from}（在途 {from_load}>{cap}）转派至 {target_worker_id}",
                        from = d.worker_id,
                        from_load = from_load,
                        cap = cap
                    ),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                }) {
                    tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", d.issue_id);
                }
            }
            Err(e) => {
                tracing::warn!("[Board] D0b 重平衡重派 issue {} 失败：{e}", d.issue_id);
                // 补偿（根）：取消已落库且不可逆，
                // issue 此时无活跃派发——系统评论诚实留痕，把「无声死透」
                // 变成「可见停车」。状态机 in_progress → todo 非法（不走
                // 回退）；issue 保留 in_progress 可被 dispatch_issue_core
                // 直接重派（人工/autopilot 一发即活）。评论失败不影响主流程
                // （数据已破坏，能留多少痕留多少痕）。
                if let Err(ce) = store.add_comment(nemesis_board::NewComment {
                    issue_id: d.issue_id,
                    author: nemesis_board::Actor::system("board"),
                    content: format!(
                        "⛔ D0b 重平衡转派失败：{e}\n原排队派发（{worker}）已被取消且无法自动恢复，issue 无活跃派发。\
可重新派发（issue 当前状态允许直派）；若因验收锚点形态导致，请调整锚点后重试。",
                        worker = d.worker_id
                    ),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                }) {
                    tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", d.issue_id);
                }
            }
        }
    }
    moved
}

/// 在线节点 → PeerCandidate 投影（core selector
/// [`nemesis_workflow_core::selector::rank_dispatch_candidates`] 与兜底
/// 松弛排序 [`pick_fallback_target`] 共用的候选来源）：数据源 = 注册表
/// 真实 tags ∪ category（后 announce/静态 peers/get_info 的 tags 全链
/// 落地；曾长期降级为 `tags:= [category]`，planner 的 required_tags 天然
/// 不可满足 → 全部停车）。
#[cfg(feature = "cluster")]
pub fn project_dispatch_candidates(
    cluster: &nemesis_cluster::cluster::Cluster,
) -> Vec<nemesis_board::PeerCandidate> {
    let peers = cluster.get_online_peers_excluding_self();
    peers
        .iter()
        // #56 处置联动（W3 批二）：暂停中的 worker 不进派发候选（id/名
        // 双匹配——集合存派发/处置时的原样字符串，运行时身份是节点 id，
        // 两族不同源双匹配一次收编）。单一闸点：matcher_candidates 与
        // 兜底排序全部经本投影，paused 过滤在这里即全派发路径继承。
        .filter(|p| !cluster.is_paused_node(&p.base.id) && !cluster.is_paused_node(&p.base.name))
        .map(|p| nemesis_board::PeerCandidate {
            id: p.base.id.clone(),
            name: p.base.name.clone(),
            role: match p.base.role {
                nemesis_types::cluster::NodeRole::Coordinator => "coordinator",
                nemesis_types::cluster::NodeRole::Worker => "worker",
            }
            .to_string(),
            // announce 携带的 tags 已落注册表——投影 = 真实 tags ∪
            // category（category 保留兜底：无 tags 的老节点行为不变）。
            tags: {
                let mut t = p.tags.clone();
                let c = p.base.category.trim();
                if !c.is_empty() && !t.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                    t.push(c.to_string());
                }
                t
            },
            capabilities: p.capabilities.clone(),
            // announce/静态 peers 携带的职能与档位已落注册表——同
            // tags 先例投影进 matcher（tier None = 闸 fail-open）。
            professions: p.professions.clone(),
            tier: p.tier.clone(),
            // announce/静态 peers 携带的 backend 宣告已落注册表——
            // 同 tags/tier 先例投影进 matcher（None = 闸 fail-closed）。
            runtime_backend: p.runtime_backend.clone(),
        })
        .collect()
}

// required_role 归一（词表外角色词转 tags）与授予标签合并：本体已下沉
// core selector（B2.2 ③-a）；web 剩余消费方 = rebalance 重平衡 /
// matcher_candidates 候选入口（B2.4 随装配迁移后归 core）。消费方全部
// cluster-gated，use 同闸（board-only 裁剪构建零死代码）。
#[cfg(feature = "cluster")]
use nemesis_workflow_core::selector::{merge_granted_tags, normalize_dispatch_role};

// B2.4 编排穿透收敛：web rank 适配器（候选投影 + core 决策内核的二行
// 组合）退役——跨 crate 消费方（bot 评审链 decision/conflict_resolver、
// gateway sweep pick_sweep_switch_target）与 web 测试全部改走
// `matcher_candidates` + `nemesis_workflow_core::selector::rank_dispatch_candidates`
// 直调（候选上提零语义：纯读投影，调用点现求值）。

/// 耗时次级重排（纯 store 内核）：本体已下沉 core selector（B2.2 ③-a）；
/// 此处再导出保 `super::` 测试路径稳定（签名不变，测试零改动；消费测试
/// cluster-gated，use 同闸）。
#[cfg(feature = "cluster")]
pub use nemesis_workflow_core::selector::duration_weighted_candidates;

/// 匹配器候选投影的单一入口（BUG-20261115-001 横扫收敛）：在线节点投影
/// ∪ master 授予标签合并。此前 rank 侧带标签合并、停车明细/兜底取候选侧
/// 用裸投影——明细会把已授予标签误报成缺口（反向撒谎）。决策面
/// （core [`nemesis_workflow_core::selector::rank_dispatch_candidates`]）与
/// 观测面（明细）从此吃同一份候选。
/// （授予标签合并内核已下沉 core selector；本入口保留 web——在线节点
/// 投影是集群形态职责，B2.4 随装配迁移改走 backend declares。）
/// B2.4 起 pub：装配投影库——编排穿透消费方（bot 评审链/conflict_resolver/
/// flow_engine sweep）在装配表达式内现求值（`matcher_candidates(store, &cluster)`
/// → core rank/dispatch 直调）。
#[cfg(feature = "cluster")]
pub fn matcher_candidates(
    store: &BoardStore,
    cluster: &nemesis_cluster::cluster::Cluster,
) -> Vec<nemesis_board::PeerCandidate> {
    // 混源开关每次现读（与 board_config_set 消费点「每次现读」热生效
    // 契约一致）；测试/CLI 无单例 = None = 关（缺省语义）。
    matcher_candidates_with_flag(
        store,
        cluster,
        live_board_config()
            .map(|c| c.allow_local_dispatch)
            .unwrap_or(false),
    )
}

/// 混源池合并内核（纯函数；开关显式入参——测试不碰进程级 config 单例，
/// `auto_dispatch_with_config` 同款纪律）：集群在线节点投影 ∪（开关开启
/// 时）注册表非集群 backend 的 declares()。
///
/// 冒烟 A 发现的生产接线缺口修复：B2.2/B3.3 的混源合并语义此前只在
/// core 测试成型，生产候选入口从未接线——本地单机部署（注册表只有
/// local backend、集群零在线节点）候选池恒空，自动派发全部「无在线
/// 候选节点」停车。本内核即计划终态「候选池 = Σ backend.declares() →
/// matcher → submit」的生产落点，全部 12 个 matcher_candidates 消费点
/// 单点继承。
///
/// 缺省关（`allow_local_dispatch=false`）= 现网派发面零变化（集群部署
/// 不会突然把任务派到本机——local_dispatch 装配注记的显式开门纪律）。
#[cfg(feature = "cluster")]
pub fn matcher_candidates_with_flag(
    store: &BoardStore,
    cluster: &nemesis_cluster::cluster::Cluster,
    allow_local_dispatch: bool,
) -> Vec<nemesis_board::PeerCandidate> {
    let mut pool = project_dispatch_candidates(cluster);
    if allow_local_dispatch {
        for b in nemesis_workflow_core::backend::execution_backends() {
            // 集群 backend 的候选 = 同一在线节点投影（declares 同源），
            // 跳过防双计。
            if b.id() == "cluster" {
                continue;
            }
            // 可用性问询（status 契约：Err = 本轮候选池合并跳过该
            // backend）——执行体未就绪不进池，诚实停车优于发车撞墙。
            if b.status().is_err() {
                continue;
            }
            for c in b.declares() {
                // 首宣告者胜出（owner_backend_of_node 同语义）：集群投影
                // 已含同 id 节点时不重复入池。
                if !pool.iter().any(|p| p.id == c.id) {
                    pool.push(nemesis_board::PeerCandidate {
                        id: c.id,
                        name: c.name,
                        role: c.role,
                        tags: c.tags,
                        capabilities: c.capabilities,
                        professions: c.professions,
                        tier: c.tier,
                        runtime_backend: c.runtime_backend,
                    });
                }
            }
        }
    }
    merge_granted_tags(store, pool)
}

/// 匹配失败明细（纯函数）：本体已下沉 core selector（B2.2 ③-a，候选
/// 切片签名不变——判定面与决策面同构纪律随迁）；此处再导出保
/// `super::`/裸名测试与 plan.rs 消费路径稳定（测试零改动）。
pub use nemesis_workflow_core::selector::match_failure_detail;
/// 自动派发判定（纯函数）：本体已下沉 core selector（B2.2 ③-a）；
/// 此处再导出保消费路径稳定。
pub use nemesis_workflow_core::selector::should_auto_dispatch;

/// 读 live config 的 board 段（全局 ConfigStore 单例；测试/CLI 无单例 →
/// None → 判定恒 false，与「默认关」语义一致）。B2.4 起 pub：编排穿透
/// 消费方（bot flow_engine/evidence/local_dispatch sweep）装配表达式内
/// 现求值 board_cfg 后直调核心 pub API。
pub fn live_board_config() -> Option<nemesis_config::BoardFlagConfig> {
    nemesis_config::load_live().and_then(|c| c.board)
}

/// 指派成功后的自动派发（`issue.assign` 末尾调用；.5 接口预留）。走
/// core [`nemesis_workflow_core::dispatch::dispatch_issue_core`] 单一派发
/// 入口。失败**不回滚指派**：warn + ⛔ 系统评论留痕（与派发 RPC 送达失败
/// 同语义）。返回是否实际派发（调用方据此重取 issue 保证响应反映派发后
/// 的 in_progress 态）。
///
/// ④-f 双 cfg 签名族收敛单臂：编排无条件在，只差 backend——执行面解析
/// 经 `backend_of` 接缝注入（原 `cluster: Option<&Arc<Cluster>>` 参数随
/// nemesis-cluster optional dep 进出，收敛为 core 形态闭包；board-only
/// 形态传恒 None 闭包 = 「集群未运行」诚实失败 ⛔ 留痕，替代旧 warn 桩）。
pub(super) fn auto_dispatch_after_assign(
    store: &Arc<BoardStore>,
    backend_of: &dyn Fn(&str) -> Option<Arc<dyn ExecutionBackend>>,
    issue: &nemesis_board::Issue,
    actor: &Actor,
) -> bool {
    auto_dispatch_with_config(
        live_board_config().as_ref(),
        store,
        backend_of,
        issue,
        actor,
    )
}

/// [`auto_dispatch_after_assign`] 的可测内核：config 显式入参（测试不碰
/// 进程级全局单例），判定 + 派发 + 失败留痕全部在此。
pub(super) fn auto_dispatch_with_config(
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    store: &Arc<BoardStore>,
    backend_of: &dyn Fn(&str) -> Option<Arc<dyn ExecutionBackend>>,
    issue: &nemesis_board::Issue,
    actor: &Actor,
) -> bool {
    if !should_auto_dispatch(board_cfg, issue.assignee) {
        return false;
    }
    let Some(target) = issue.assignee_id.clone() else {
        return false;
    };
    match nemesis_workflow_core::dispatch::dispatch_issue_core(
        store,
        backend_of(&target),
        issue.id,
        &target,
        actor,
        None,
    ) {
        Ok(_) => {
            tracing::info!(
                "[Board] auto-dispatch: issue #{} → {target}（board.auto_dispatch）",
                issue.number
            );
            true
        }
        Err(e) => {
            tracing::warn!(
                "[Board] auto-dispatch failed for issue #{}: {e}",
                issue.number
            );
            if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: issue.id,
                author: nemesis_board::Actor::system("board"),
                content: format!("⛔ 自动派发失败：{e}"),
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

// flow 导入单的自动派发（外循环域剥离后唯一消费方 = flow 引擎 board_land 步）
// B2.4 编排穿透收敛：web flow 薄壳两臂退役（唯一跨 crate 消费方 bot
// flow_engine 已翻直调）——self 臂与集群缺席臂语义在消费方本体逐位保留
// （self 臂 = 核心内核 byte 同形；集群缺席臂 = 装配语义 warn 留 backlog，
// 与核心空候选臂的 ⏸ 停车评论不同语义，不随迁）。编排本体 =
// `nemesis_workflow_core::dispatch::dispatch_issue_for_flow_core`。

// target="self" 单机本地执行面（一等公民，与集群是否启用无关）
// B1.2：旧 `LocalDispatchRequest`/`LocalDispatchExecutor` trait/OnceLock
// 单槽已退役——本地执行体现经 [`crate::handlers::board::ExecutionBackend`]
// 注册表接入（nemesisbot local_dispatch.rs `GatewayLocalExecutor` 套壳
// 适配，`register_gateway_local_executor` 装配）。

/// target="self" 单机本地派发：本体已下沉 core dispatch（B2.2 ③-c-2，
/// 纯移动零语义）——本 re-export 保 `handlers::board::dispatch_issue_local`
/// 路径稳定（bot board_review / prototype_gate 的 "self" 重派分臂 + flow
/// self 臂经此调用；消费方全在 all(board, cluster) 闸内，cfg 与旧定义
/// 对齐）。
#[cfg(feature = "cluster")]
pub use nemesis_workflow_core::dispatch::dispatch_issue_local;
