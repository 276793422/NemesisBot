// 机械拆分：本文件内容由 board.rs 原样搬入（纯代码搬家，行为零变更）。

use super::*;

/// needs_user 投影形态（issue.list 与 issue.decision 同构输出）：
/// - **档案臂**：活停车档案 + 状态闸（in_review/in_progress 才算「在等人」
///   ——done/cancelled/backlog 单即使有漏归档旧档案也不亮牌）。
/// - **触点臂**（requirement-dev「交付即完成」语义下的等人裁决主形态）：
///   档案缺席时 pending 人工触点卡在场即亮牌——方案确认/交付验收/规格/
///   原型/标准五类活卡全在等人。列表「✋ 待决策」chip、「需要人的事」
///   待裁决泳道、行内 ✋ 徽标三个呈现面同源走本函数，一处接入三面全亮。
///   触点活卡自带状态机（确认/否决/超时收口后离开 pending 集），无需
///   状态闸；done/cancelled 承载单上的活卡是孤儿残留，防御性不亮牌。
pub(super) fn needs_user_projection(
    handoffs: &std::collections::HashMap<String, serde_json::Value>,
    issue: &nemesis_board::Issue,
    pending_tp: Option<&nemesis_board::models::Touchpoint>,
) -> Option<serde_json::Value> {
    if matches!(
        issue.status,
        nemesis_board::IssueStatus::InReview | nemesis_board::IssueStatus::InProgress
    ) && let Some(h) = handoffs.get(&issue.number)
    {
        let stop_kind = h.get("stop_kind").and_then(|v| v.as_str()).unwrap_or("");
        return Some(serde_json::json!({
            "stop_kind": stop_kind,
            "stop_kind_label": nemesis_board::handoff::stop_kind_label(stop_kind),
            "suggested_action": h.get("suggested_action").and_then(|v| v.as_str()).unwrap_or(""),
            "hint": h.get("hint").and_then(|v| v.as_str()).unwrap_or(""),
            "stopped_at": h.get("stopped_at").cloned().unwrap_or(serde_json::Value::Null),
        }));
    }
    // 触点臂：档案优先（停车档案是更早的强信号），活卡兜底。孤儿闸先行
    // （done/cancelled 单的活卡 = 裁决流外的异常残留，不进「待决策」计数）。
    if matches!(
        issue.status,
        nemesis_board::IssueStatus::Done | nemesis_board::IssueStatus::Cancelled
    ) {
        return None;
    }
    let tp = pending_tp?;
    Some(serde_json::json!({
        "stop_kind": "touchpoint",
        "stop_kind_label": touchpoint_needs_label(tp.kind),
        // 决策面板按 stop_kind=touchpoint 分型给「去工作台裁决」指路按钮
        // （确认卡操作面在工作台），不落单据级预设按钮——「通过验收→done」
        // 会绕开确认卡留孤儿卡。
        "suggested_action": "open_workbench",
        "hint": "人工裁决卡待处理：在工作台确认 / 编辑 / 驳回 / 放弃",
        "stopped_at": serde_json::json!(tp.created_at),
        // 触点定位扩展字段：前端详情面板/列表徽标直达工作台的数据源。
        "touchpoint_id": tp.id,
        "touchpoint_kind": tp.kind.as_str(),
    }))
}

/// 触点 kind → 人话标签（与前端 boardMeta.ts `TOUCHPOINT_LABEL` 同表镜像；
/// 需求在投影层终译成中文，未知 kind 走枚举穷尽不会落到兜底）。
fn touchpoint_needs_label(kind: nemesis_board::models::TouchpointKind) -> &'static str {
    match kind {
        nemesis_board::models::TouchpointKind::PlanConfirm => "方案待你确认",
        nemesis_board::models::TouchpointKind::DeliveryAccept => "交付待你验收",
        nemesis_board::models::TouchpointKind::Spec => "规格待你裁决",
        nemesis_board::models::TouchpointKind::Prototype => "原型待你裁决",
        nemesis_board::models::TouchpointKind::Criteria => "标准待你裁决",
    }
}

/// 停滞弱信号：in_progress 且最后一条 system 评论命中停摆哨兵标记
/// （统一定义见 [`nemesis_board::STALL_MARKER`]）。只做提示徽标，不给决策
/// 按钮——停滞单还在跑（或等哨兵下一轮），与 needs_user 强信号分开。
pub(super) fn issue_needs_attention(store: &BoardStore, issue: &nemesis_board::Issue) -> bool {
    issue.status == nemesis_board::IssueStatus::InProgress
        && store
            .last_system_comment(issue.id)
            .ok()
            .flatten()
            .is_some_and(|c| c.contains(nemesis_board::STALL_MARKER))
}
// Swarm：issue.plan 两段式 AI 拆解 + 依赖补派（swarm-goal）
//
// 两段式：`issue.plan {id}`（confirm 缺省/false）异步跑 planner（裸提示词
// detached LLM 调用，无人格/零工具），产出推送 `board.plan_ready` /
// `board.plan_failed`（SSE/WS push），返回 plan_id；`issue.plan {id,
// plan_id, confirm:true}` 取缓存落库（parent/required_*/origin=planner）
// + 批内依赖边（序号→真实 id 映射）+ 依赖闸派发波 + 父单联动。

// （B1.5b 接缝化，B2.2 落位：PlanPreview 结构体迁 nemesis-workflow-core
// plan_chain.rs，经 mod.rs glob 再导出照常解析。）

// B1.5 钩子槽收编：父单收口/项目收口/项目总结/评审重触发/项目复评重触发/
// resume 回放/合并停车重试七槽物理迁入 writeback.rs（语义零变更）——
// 消费者经 mod.rs glob 再导出照常按 `use super::*` 解析，无漂移。
// B1.5b 接缝化，B2.2 落位：PLAN_CACHE / RUNNING_PLANS 运行态族物理迁入
// nemesis-workflow-core plan_chain.rs（cfg 已解除——board-only 形态缓存
// 恒空，读投影零输出，与旧裁剪形态逐位等价）——本文件保留 plan 两段式
// 拆解的确定性/效果面（消费经 glob 解析，无漂移）。

/// 项目收口资格的实单全集（BUG 2026-12-01 扁平树兼容，单一真相源）：
/// 项目全部非伞单、非辅助单单据（**不限深度**）。旧口径取「顶层实单」——
/// 隐含「层级树 + 父单收口闸保证子树闭包」前提；伞单直挂实单的扁平树
///（planner 把全部子单直挂伞单）顶层实单为空，四处资格闸同死
///（eligible 恒 false / retrigger 报无顶层实单 / 评审防御复核 WARN 跳过 /
/// 启动重放跳过）→ 项目收口永不发车。实单全集对健康层级树是等价超集
///（父单收口闸保证顶层 done ⇒ 子树终态闭包，多出的实单必已 done），
/// 对扁平树是唯一正确的资格面。
/// 处置链重设计批 2（缺陷③同族）：辅助单（[`is_auxiliary_issue`]）同步
/// 排除——修订单/涟漪单/补救单挂在实单下方，收场终态（应用成功/失败
/// 取消）不代表业务进度；混入会把挑战链正常收尾误判成范围缺口（计算器
/// 击杀链「18 张 cancelled」注记污染源之一）。
pub fn project_real_issues(store: &Arc<BoardStore>, project_id: i64) -> Vec<nemesis_board::Issue> {
    store
        .list_issues(&nemesis_board::models::IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !is_umbrella_issue(i) && !is_auxiliary_issue(i))
        .collect()
}

/// 辅助单判定（处置链重设计批 2，单一真相源）：修订单/涟漪对账单/补救
/// 子单（origin 四类，[`nemesis_board::is_auxiliary_child_origin`]）∪
/// 返工单（无 origin 标记，仅标题前缀「返工：」识别——evidence.rs /
/// parent_project.rs 计数先例同款双前缀）。辅助单是挂载在执行单下方的
/// 临时工序：其终态不代表业务进度，父单/项目收口判定、周期对账治愈
/// 签名一律排除（消费面：[`project_real_issues`]、cascade.rs
/// sync_one_parent / reconcile_parent_status_all、nemesisbot 侧
/// parent_project.rs 收口判定——跨 crate，须 pub）。
pub fn is_auxiliary_issue(issue: &nemesis_board::Issue) -> bool {
    nemesis_board::is_auxiliary_issue(issue)
}

/// 项目收口触发的聚合前置检查（纯 store 查询；单测直测）：项目存在、
/// 状态 active/in_progress、非空、**全部实单**（[`project_real_issues`]，
/// 不限深度）**终态**（done 或 cancelled——工作面已收尾，无 outstanding）。
/// cancelled 的范围缺口裁决在评审侧（review_project_completion 范围缺口
/// 臂：停车 + 评论 + auto_decide 审计转人工），此处不做子孙遍历（触发面
/// 保持便宜；cancelled 留给评审侧裁决）。BUG 2026-12-01 生产审计根修：
/// 此前误用严格全 done——cancelled 是终态，严格口径让它永久挡资格，评审
/// 侧范围缺口臂（含 done 父单之下隐藏缺口的唯一裁决通路）成为不可达死
/// 代码，项目静默卡死（warn 级日志是唯一痕迹）。
/// 修复2（四场景真机发现#5）：伞单（origin_type=project，project.create
/// 自动启动的容器单）不挡资格——它无工作语义、常驻 backlog，混入顶层
/// 集合会把自动收口永久挡死；排除后仍须非空且全终态（全壳单无实单
/// = 不 eligible，项目启动瞬间不误触发）。
/// B1.5 零 cfg 纪律解除 cfg 门（store-only 体，核心编排层不随 cluster 裁剪）。
pub fn project_completion_eligible(store: &Arc<BoardStore>, project_id: i64) -> bool {
    let Ok(project) = store.get_project(project_id) else {
        return false;
    };
    if !matches!(project.status.as_str(), "active" | "in_progress") {
        return false;
    }
    let reals = project_real_issues(store, project_id);
    if reals.is_empty()
        || !reals
            .iter()
            .all(|p| matches!(p.status, IssueStatus::Done | IssueStatus::Cancelled))
    {
        return false;
    }
    // 技术总监机制计划批 5（收口判据归位）：任一实单最新测试结论 = FAIL
    // → 不 eligible（计算器 3 形态封死——黑盒验收不通过的项目不可能
    // completed；修复后复测 PASS = 最新结论覆盖 → 资格恢复）。评审单
    //（[REVIEW] 声明，BUG 2026-12-08）在扫描器内跳过：结论对象是被评审
    // 文档，FAIL 是评审正常产出，不挡收口。
    // 标准有效性闸批 5：BLOCKED（环境/权限不可验证受阻）同样挡收口——
    // 「受阻」不是「通过」，未验证项目不得假 completed（受阻单的处置
    // 走批 5 情况 A/B 分流：自动修订或停车交人，收口闸只管不假绿）。
    let verdicts = nemesis_board::scan_project_test_verdicts(store, project_id);
    if verdicts.iter().any(|(_, v, _)| {
        *v == nemesis_board::TestVerdict::Fail || *v == nemesis_board::TestVerdict::Blocked
    }) {
        return false;
    }
    true
}

/// 伞单判定（容器单；修复2 单一真相源）：origin_type=project 的顶层
/// 单据 = project.create 自动启动建出的项目壳单，无工作语义（工作在其
/// 子单/孙单上），不参与收口资格判定（评审侧防御复核、retrigger 前置
/// 闸、启动重放同款消费）。
pub fn is_umbrella_issue(issue: &nemesis_board::Issue) -> bool {
    issue
        .origin
        .as_ref()
        .is_some_and(|o| o.origin_type == "project")
}

/// 项目收口触发面：**任何单落定**（done/cancelled）时调用（on_issue_settled
/// 与 review_parent_issue PASS→done 两条路径）。前置检查不过 = no-op；
/// 过了才 fire hook（旗标判定在 hook 内）。
/// B1.5 零 cfg 纪律解除 cfg 门（store-only 体 + 钩子槽，回灌接缝消费）。
/// BUG 2026-12-07 时序缺口根修：触发面从「只有顶层父单落 done」扩展为
/// 「任何单落定都检查项目资格」——此前竞态窗口（顶层父单先收口、返工/
/// 复审链生子单后收场）会永久错过唯一触发事件：子单收场只向上 sync 父单
/// （父单已终态早退），项目收口面再无人走到，全终态项目挂 in_progress 且
/// 零指引（指路评论代码在场却永不执行）。幂等由下游保证：旗标关臂 marker
/// 评论同项目一次；旗标开臂评审内部「已收口跳过」+ estop/封存闸。
pub fn notify_project_review_on_parent_done(store: &Arc<BoardStore>, issue_id: i64) {
    let Ok(issue) = store.get_issue(issue_id) else {
        return;
    };
    // 无项目归属（主工作区散单）不触发；顶层/子单/伞单落定都进资格检查。
    let Some(project_id) = issue.project_id.filter(|v| *v > 0) else {
        return;
    };
    if !project_completion_eligible(store, project_id) {
        return;
    }
    if let Some(hook) = PROJECT_REVIEW_HOOK.get() {
        hook(project_id);
    }
}

/// 单子单环节推导（徽标 + 聚合共用的统一定义）。
/// 停车判定与 sweep 同源（PARK_NOTICE_MARK 系统评论）；「执行中/待重派」
/// 以在途派发区分（无在途的 in_progress = 打回重做单，属 D 恢复候选）。
pub(super) fn issue_stage(
    store: &BoardStore,
    issue: &nemesis_board::Issue,
) -> Result<&'static str, String> {
    Ok(match issue.status {
        IssueStatus::Done => "已完成",
        IssueStatus::InReview => "验收中",
        IssueStatus::Blocked => "受阻",
        IssueStatus::InProgress => {
            if store.has_active_dispatch(issue.id)? {
                "执行中"
            } else {
                "待重派"
            }
        }
        IssueStatus::Backlog | IssueStatus::Todo => {
            let parked = store
                .last_system_comment(issue.id)?
                .map(|c| c.contains(PARK_NOTICE_MARK))
                .unwrap_or(false);
            if parked { "已停车" } else { "待派发" }
        }
        IssueStatus::Cancelled => "已取消",
    })
}

/// 项目进度聚合（goal）：单项目子单按环节计数 + 当前卡点环节 +
/// 逐单环节数据（前端 ProjectPanel 进度行/环节徽标的数据源）。环节推导
/// 规则见 goal §三 /——停车判定与 sweep 同源（PARK_NOTICE_MARK 系统
/// 评论）；「执行中/待重派」以在途派发区分（无在途的 in_progress = 打回
/// 重做单，属 D 恢复候选，-09-13 精化）。
/// 看板项目档案：档案 manifest 完整性投影（directory 下的
/// project.json）。(None, []) = 未绑定目录/manifest 不可读——诚实缺省，
/// 前端隐藏完整性徽章（不臆造 ok）。
fn archive_integrity_of(project: &nemesis_board::models::Project) -> (Option<String>, Vec<String>) {
    let Some(dir) = project.directory.as_deref() else {
        return (None, Vec::new());
    };
    match nemesis_board::archive::read_manifest(std::path::Path::new(dir)) {
        Some(m) => (Some(m.integrity), m.missing_blocks),
        None => (None, Vec::new()),
    }
}

pub(crate) fn project_progress(
    store: &BoardStore,
    project_id: i64,
) -> Result<serde_json::Value, String> {
    let issues = store.list_issues(&nemesis_board::models::IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    })?;

    let (
        mut n_done,
        mut n_dispatched,
        mut n_redo,
        mut n_review,
        mut n_parked,
        mut n_backlog,
        mut n_blocked,
        mut n_cancelled,
    ) = (0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0i64);
    let mut rows = Vec::with_capacity(issues.len());
    for issue in &issues {
        let stage = issue_stage(store, issue)?;
        match stage {
            "已完成" => n_done += 1,
            "执行中" => n_dispatched += 1,
            "待重派" => n_redo += 1,
            "验收中" => n_review += 1,
            "已停车" => n_parked += 1,
            "待派发" => n_backlog += 1,
            "受阻" => n_blocked += 1,
            _ => n_cancelled += 1,
        }
        rows.push(serde_json::json!({
            "id": issue.id,
            "number": issue.number,
            "title": issue.title,
            "status": issue.status.as_str(),
            "stage": stage,
        }));
    }

    // 卡点环节推导（优先级：受阻 > 停车 > 执行中 > 待重派 > 验收中 > 待派发）
    let stage = if issues.is_empty() {
        "未拆解"
    } else if n_blocked > 0 {
        "受阻"
    } else if n_parked > 0 {
        "停车待恢复"
    } else if n_dispatched > 0 {
        "执行中"
    } else if n_redo > 0 {
        "待重派"
    } else if n_review > 0 {
        "验收中"
    } else if n_backlog > 0 {
        "待派发"
    } else {
        "已完成"
    };

    // （看板项目档案）：档案完整性投影（单项目详情行）。
    let (integrity, missing) = match store.get_project(project_id) {
        Ok(p) => archive_integrity_of(&p),
        Err(_) => (None, Vec::new()),
    };

    Ok(serde_json::json!({
        "project_id": project_id,
        "total": issues.len(),
        "counts": {
            "done": n_done,
            "dispatched": n_dispatched,
            "in_progress": n_redo,
            "in_review": n_review,
            "parked": n_parked,
            "backlog": n_backlog,
            "blocked": n_blocked,
            "cancelled": n_cancelled,
        },
        "stage": stage,
        "archive_integrity": integrity,
        "archive_missing_blocks": missing,
        "issues": rows,
    }))
}

/// 全项目摘要聚合（`project.progress` 不带 project_id）：每项目一行
/// counts+stage，不含逐单 rows——前端项目列表一次拉取全部进度。
pub(crate) fn project_progress_all(store: &BoardStore) -> Result<serde_json::Value, String> {
    let projects = store.list_projects()?;
    let mut rows = Vec::with_capacity(projects.len());
    for p in &projects {
        let full = project_progress(store, p.id)?;
        // （看板项目档案）：列表行带完整性投影（⚠ 徽章数据源）。
        let (integrity, missing) = archive_integrity_of(p);
        rows.push(serde_json::json!({
            "project_id": p.id,
            "name": p.name,
            "status": p.status,
            "total": full["total"],
            "counts": full["counts"],
            "stage": full["stage"],
            "archive_integrity": integrity,
            "archive_missing_blocks": missing,
        }));
    }
    Ok(serde_json::json!({ "projects": rows }))
}

/// 「是否有子单」的保守决策点（BUG-20261123-021 FINDING B）：父单判断
/// 依赖 `list_children` 查询，查询失败保守=视为有子单（父单），绝不因
/// 一次查询失败把父单当叶子继续恢复派发（重复派风险）。与紧邻的
/// `has_active_dispatch(...).unwrap_or(true)` 保守默认同向。泛型仅为
/// 单测可构造性（不必造真实 `Issue`）。
pub(super) fn has_children_conservative<T>(children: Result<Vec<T>, String>) -> bool {
    children.map(|c| !c.is_empty()).unwrap_or(true)
}

/// D（goal）项目级恢复发车（项目域内重试全部可派未派子单，
/// 派发顺序由依赖闸/AI 自行决定；dry_run=true 只出预览不落任何副作用）。
///
/// 候选定义（09-13 精化）：非终态 && 无在途派发 && 非验收中 &&
/// 非父单（有子单的单不是派发单元）&& 非 blocked（blocked=人工把关信号，
/// 解除后自然进入候选）。
///
/// 明细（goal 顺序依赖条款，就绪后生效）：无匹配候选在
/// dry_run 预览行与执行失败行附 `match_detail`（要求 vs 每个在线候选差
/// 什么），不再是泛化文案。
///
/// ④-g：两形态合一——编排无条件在，只差 backend。`candidates` = 在线
/// 候选快照（cluster 形态调用方经 [`super::dispatch::matcher_candidates`]
/// 构造 ∪ 授予标签合并；非 cluster 形态传空切片——无匹配候选诚实停车，
/// 预览/失败行附明细「无在线候选节点」）；`backend_of` = 执行面接缝
/// （[`super::dispatch::resolve_remote_backend`] / 恒 None 闭包）。
pub async fn project_resume(
    store: &Arc<BoardStore>,
    candidates: &[nemesis_board::PeerCandidate],
    // async 编排：trait 对象须 Send + Sync（future Send 界；闭包捕获
    // &Arc<Cluster>/&BoardStore 均 Send+Sync，调用方闭包自然满足）。
    backend_of: &(
         dyn Fn(&str) -> Option<Arc<dyn nemesis_workflow_core::backend::ExecutionBackend>>
             + Send
             + Sync
     ),
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    project_id: i64,
    dry_run: bool,
    actor: &Actor,
) -> Result<serde_json::Value, String> {
    // /+ 冲突冻结先行段：冻结中的项目 resume = 「人工落定冲突 →
    // 清冻结 → commit worktree → 串行补合并冻结期交付」回放链，然后视
    // 结果决定是否继续下方既有派发流。dry_run 只出预览不落任何副作用。
    let mut replay_summary: Option<serde_json::Value> = None;
    if store.get_project(project_id)?.conflict_frozen {
        if dry_run {
            return Ok(serde_json::json!({
                "dry_run": true,
                "frozen": true,
                "note": "项目冲突冻结中：执行 resume 将先人工冲突落定 commit → 补合并冻结期交付，再恢复派发（如补合并再冲突会重新冻结并停车回人工）",
            }));
        }
        let hook = RESUME_REPLAY_HOOK
            .get()
            .ok_or("resume 回放钩子未安装（gateway 未装配档案合并依赖）")?;
        let replay = hook(project_id)?;
        // 补合并再冲突 → 重新冻结：停在这里回人工（resume 是人工在场流程，
        // 不进 auto 硬解），剩余待补队列逐条 pop 语义下天然保留。
        if store.get_project(project_id)?.conflict_frozen {
            return Ok(serde_json::json!({
                "dry_run": false,
                "resumed": false,
                "frozen": true,
                "replay": replay,
                "note": "补合并再次冲突 → 项目重新冻结回人工；解决冲突后再次 project.resume",
            }));
        }
        replay_summary = Some(replay);
    }

    let issues = store.list_issues(&nemesis_board::models::IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    })?;

    // 候选：非终态、无在途派发、非父单、非验收中。（本地收集器与形参
    // `candidates` 候选快照同名冲突 → `resume_candidates`。）
    let mut resume_candidates: Vec<(&nemesis_board::Issue, Option<String>)> = Vec::new();
    for issue in &issues {
        if matches!(
            issue.status,
            IssueStatus::Done | IssueStatus::Cancelled | IssueStatus::InReview
        ) {
            continue;
        }
        // FINDING B：查询失败保守=视为父单（不落叶子恢复派发；对齐下行保守默认）。
        // 辅助子单过滤（零停车）：修订单/涟漪单/补救单不算业务子单——仅挂
        // 辅助子单的源单仍是叶子派发单元。
        let has_business_children =
            has_children_conservative(store.list_children(issue.id).map(|children| {
                children
                    .into_iter()
                    .filter(|c| {
                        !c.origin.as_ref().is_some_and(|o| {
                            nemesis_board::is_auxiliary_child_origin(&o.origin_type)
                        })
                    })
                    .collect::<Vec<_>>()
            }));
        if has_business_children {
            continue; // 父单：恢复作用在叶子派发单元（仅挂辅助子单的源单仍是叶子）。
        }
        if store.has_active_dispatch(issue.id).unwrap_or(true) {
            continue; // 查询失败保守=视为有在途（不重复派）。
        }
        let target =
            nemesis_workflow_core::selector::pick_target_by_matcher(store, candidates, issue)
                .or_else(|| {
                    nemesis_workflow_core::selector::pick_fallback_target(
                        board_cfg, store, candidates, issue,
                    )
                    .map(|(t, _)| t)
                });
        resume_candidates.push((issue, target));
    }

    // 明细数据源：调用方传入的在线候选快照（只读，供无匹配候选附
    // 「差什么」明细；goal 顺序依赖条款，就绪后接入）。④-g：候选池
    // 由调用方构造（matcher_candidates 单一入口在调用点），明细与决策面
    // 同源纪律不变。
    let peers = candidates;

    if dry_run {
        let preview: Vec<serde_json::Value> = resume_candidates
            .iter()
            .map(|(i, t)| {
                let mut row = serde_json::json!({
                    "issue_id": i.id,
                    "number": i.number,
                    "title": i.title,
                    "target": t.clone().unwrap_or_else(|| "无匹配（兜底未开或无在线节点）".into()),
                });
                if t.is_none() {
                    row["match_detail"] = serde_json::Value::String(match_failure_detail(i, peers));
                }
                row
            })
            .collect();
        return Ok(serde_json::json!({ "dry_run": true, "candidates": preview }));
    }

    // 执行：逐单走既有派发管线（兜底/预算/审计照常）。
    let mut dispatched = 0usize;
    let mut failed: Vec<serde_json::Value> = Vec::new();
    for (issue, target) in &resume_candidates {
        match target {
            Some(t) => match nemesis_workflow_core::dispatch::dispatch_issue_core(
                store,
                backend_of(t),
                issue.id,
                t,
                actor,
                None,
            ) {
                Ok(_) => dispatched += 1,
                Err(e) => failed.push(
                    serde_json::json!({ "issue_id": issue.id, "number": issue.number, "error": e }),
                ),
            },
            None => {
                let mut row = serde_json::json!({
                    "issue_id": issue.id,
                    "number": issue.number,
                    "error": "无匹配节点（兜底未开或无在线节点）",
                });
                row["match_detail"] = serde_json::Value::String(match_failure_detail(issue, peers));
                failed.push(row);
            }
        }
    }
    // 恢复动作可见性：成功重派的单由派发链自带痕迹；此处对失败项诚实汇总。
    let mut out = serde_json::json!({
        "dry_run": false,
        "dispatched": dispatched,
        "failed": failed,
        "total_candidates": resume_candidates.len(),
    });
    if let Some(replay) = replay_summary {
        out["conflict_replay"] = replay;
    }
    Ok(out)
}

// 非 cluster 桩已于 ④-g 整体退役（拍板：编排无条件在，只差 backend——
// 调用方传空候选池 + 恒 None backend = 无匹配候选诚实停车）。

// B1.5 钩子槽收编：resume 回放钩子（RESUME_REPLAY_HOOK 族）与合并停车
// 重试钩子（RETRY_MERGE_HOOK 族）物理迁入 writeback.rs（语义零变更）；
// 本文件 project_resume 的消费点经 glob 再导出照常解析。

// （B1.5b 接缝化，B2.2 落位：PLAN_CACHE / PLAN_TTL / RunningPlan / RUNNING_PLANS /
// running_plans_snapshot / RunningPlanGuard / plan_ready_by_issue 迁
// nemesis-workflow-core plan_chain.rs，经 mod.rs glob 再导出照常解析——
// 本文件后续消费点 `PLAN_CACHE` / `RUNNING_PLANS` / `PlanPreview` /
// `RunningPlanGuard` 等裸名一律经 glob 命中核心槽区，语义零变更。）

/// 观测面：plan 预览查询。PLAN_CACHE 此前只进不出且无
/// 查询面（SSE board.plan_ready/plan_failed 只在线可见，错过即盲），编排
/// 者只能盯日志——`board.plan.list/get` 给 Dashboard/编排者列存活预览与
/// 单查能力。TTL 惰性过滤与插入点同判据（过期条目顺带清除）。
#[cfg(feature = "cluster")]
pub(super) fn plan_list(
    store: &Arc<BoardStore>,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    let data = data.unwrap_or(serde_json::json!({}));
    let issue_id = data.get("issue_id").and_then(|v| v.as_i64());
    let now = std::time::Instant::now();
    let mut cache = PLAN_CACHE.lock();
    cache.retain(|_, p| now.duration_since(p.created_at) <= PLAN_TTL);
    // BUG-20261209-039：新拆解在前——按真实 created_at（Instant）降序投影
    // 后再追加 running 条目；此前按投影字段 created_ms（age）整表 Reverse，
    // age 越大越大 → 最旧在前，与「刚出的计划等确认」意图相反。
    let mut ready: Vec<(std::time::Instant, serde_json::Value)> = cache
        .iter()
        .filter(|(_, p)| issue_id.is_none_or(|id| p.issue_id == id))
        .map(|(plan_id, p)| (p.created_at, plan_preview_json(plan_id, p, now)))
        .collect();
    drop(cache);
    ready.sort_by_key(|(created, _)| std::cmp::Reverse(*created));
    let mut plans: Vec<serde_json::Value> = ready.into_iter().map(|(_, v)| v).collect();
    // running 条目（拆解中）与 ready 并列：PLAN_CACHE 完成后才写入，缺此
    // 查询「正在跑」返回空——编排者无法区分拆解中与没跑（「停着」事故）。
    // 追加在 ready 之后自然垫底（不参与排序）。
    for (plan_id, r) in RUNNING_PLANS.lock().iter() {
        if issue_id.is_none_or(|id| r.issue_id == id) {
            plans.push(serde_json::json!({
                "plan_id": plan_id,
                "issue_id": r.issue_id,
                "status": "running",
                "phase": r.phase,
                "attempt": r.attempt,
                "created_ms": 0u64,
                "elapsed_secs": now.duration_since(r.started_at).as_secs(),
            }));
        }
    }
    // issue_number 附属（issue 可能已被删，best-effort 不炸列表）。
    for v in &mut plans {
        if let Some(id) = v["issue_id"].as_i64()
            && let Ok(issue) = store.get_issue(id)
        {
            v["issue_number"] = serde_json::json!(issue.number);
        }
    }
    Ok(Some(serde_json::json!({ "plans": plans })))
}

/// 观测面：单查预览。不存在/已消费/已过期 = 诚实报错（消费路径
/// confirm 成功即 remove，缓存里没有就是没有了——语义与缓存一致）。
#[cfg(feature = "cluster")]
pub(super) fn plan_get(
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    let data = data.ok_or("missing data")?;
    let plan_id = get_str(&data, "plan_id")?;
    let now = std::time::Instant::now();
    // running 优先：拆解中查询得到（status=running + 已等待秒数），不再是
    // 「查不到=死了」的歧义形态。
    if let Some(r) = RUNNING_PLANS.lock().get(plan_id.as_str()) {
        return Ok(Some(serde_json::json!({
            "plan_id": plan_id,
            "issue_id": r.issue_id,
            "status": "running",
            "phase": r.phase,
            "attempt": r.attempt,
            "elapsed_secs": now.duration_since(r.started_at).as_secs(),
        })));
    }
    let mut cache = PLAN_CACHE.lock();
    let alive = cache
        .get(plan_id.as_str())
        .filter(|p| now.duration_since(p.created_at) <= PLAN_TTL)
        .map(|p| plan_preview_json(&plan_id, p, now));
    if alive.is_none() {
        // 过期条目顺带摘除；不存在的 remove 是 no-op。
        cache.remove(plan_id.as_str());
    }
    match alive {
        Some(v) => Ok(Some(v)),
        None => Err(format!(
            "plan {plan_id} 不存在、已过期或已消费（预览有效期 {}s，过期请重拆）",
            PLAN_TTL.as_secs()
        )),
    }
}

/// PlanPreview → 查询视图投影（plan.list / plan.get 共用）。
#[cfg(feature = "cluster")]
fn plan_preview_json(plan_id: &str, p: &PlanPreview, now: std::time::Instant) -> serde_json::Value {
    let elapsed_ms = now.duration_since(p.created_at).as_millis() as u64;
    serde_json::json!({
        "plan_id": plan_id,
        "issue_id": p.issue_id,
        // status 区分 ready（已完成待确认）与 running（plan.list 并列输出
        // 的 in-flight 条目）——查询方不再需要靠字段缺省猜状态。
        "status": "ready",
        "sub_count": p.subs.len(),
        // 全字段投影（BUG-①）：重开模态经 plan.list 恢复的预览
        // 与 plan_ready SSE 载荷同形——description/acceptance_criteria/
        // required_tags 缺位会让前端锚点继承黄条误报（无从核验）。
        "subs": p.subs
            .iter()
            .map(|s| {
                serde_json::json!({
                    "title": s.title,
                    "description": s.description,
                    "required_role": s.required_role,
                    "required_profession": s.required_profession,
                    "required_tags": s.required_tags,
                    "required_capabilities": s.required_capabilities,
                    "acceptance_criteria": s.acceptance_criteria,
                    "depends_on": s.depends_on,
                })
            })
            .collect::<Vec<_>>(),
        "downgrades": p.downgrades,
        "scope_expansions": p.scope_expansions,
        "created_ms": elapsed_ms,
        "ttl_remaining_secs": PLAN_TTL.as_secs().saturating_sub(elapsed_ms / 1000),
    })
}

/// `board.plan.list`（未编译 cluster）：预览缓存与 planner 链同属集群面。
#[cfg(not(feature = "cluster"))]
pub(super) fn plan_list(
    _store: &Arc<BoardStore>,
    _data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    Err("board.plan.list 需要集群支持（cluster feature 未编译）".to_string())
}

/// `board.plan.get`（未编译 cluster）：同上。
#[cfg(not(feature = "cluster"))]
pub(super) fn plan_get(
    _data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    Err("board.plan.get 需要集群支持（cluster feature 未编译）".to_string())
}

// 验收标准起草（AC 缺失根修）：planner 只给子单产出
// acceptance_criteria，schema 没有父单基线——父单 AC 为空时收口评审读
// 父单自身 AC = 「未提供」→ 评审诚实 UNSURE 转人工，复评永远弹回（
// 三连 UNSURE 实证）。两个消费面共一套起草提示词/护栏：
// - 拆解链预防层（`execute_plan_chain`）：父单基线为空时自动起草落库；
// - WSAPI `issue.draft_ac`：决策面板「AI 起草」按钮，草稿回前端预填，
//   人工编辑后走既有 issue.update 保存流（AI 只起草不落库）。

/// WSAPI user prompt：从存量单据材料（子单情况 + 最新交付 + 近况讨论）
/// 合成验收标准草稿。父单（有子单）与子单/独立单两形态通用。
pub(super) fn build_issue_ac_draft_prompt(
    store: &Arc<BoardStore>,
    issue: &nemesis_board::Issue,
) -> Result<String, String> {
    let mut p = String::new();
    p.push_str("# 任务\n");
    p.push_str(&format!(
        "编号：{}（状态：{}）\n",
        issue.number, issue.status
    ));
    p.push_str(&format!("标题：{}\n", issue.title));
    p.push_str(&format!(
        "描述：\n{}\n",
        if issue.description.trim().is_empty() {
            "（未提供）"
        } else {
            issue.description.trim()
        }
    ));
    // 子单情况（父单形态）：子单验收标准 = 整体基线的核心素材。
    let children = store.list_children(issue.id)?;
    if !children.is_empty() {
        p.push_str("\n# 子任务情况\n");
        for c in &children {
            p.push_str(&format!(
                "\n### {}「{}」 状态={}\n",
                c.number, c.title, c.status
            ));
            let ac = c.acceptance_criteria.as_deref().unwrap_or("").trim();
            let ac_display: std::borrow::Cow<'_, str> = if ac.is_empty() {
                std::borrow::Cow::Borrowed("（未提供）")
            } else {
                std::borrow::Cow::Owned(nemesis_utils::truncate(ac, 800))
            };
            p.push_str(&format!("验收标准：{}\n", ac_display));
            if let Ok(cms) = store.list_comments(c.id)
                && let Some(d) = cms
                    .iter()
                    .rev()
                    .find(|cm| cm.ctype == CommentType::Delivery)
            {
                p.push_str(&format!(
                    "最新交付摘要：{}\n",
                    nemesis_utils::truncate(d.content.trim(), 600)
                ));
            }
        }
    }
    // 本单交付与近况讨论（子单/独立单形态的主素材；父单通常无交付）。
    if let Ok(cms) = store.list_comments(issue.id) {
        if let Some(d) = cms
            .iter()
            .rev()
            .find(|cm| cm.ctype == CommentType::Delivery)
        {
            p.push_str(&format!(
                "\n# 最新交付汇报\n{}\n",
                nemesis_utils::truncate(d.content.trim(), 2000)
            ));
        }
        let recent: Vec<&nemesis_board::Comment> = cms
            .iter()
            .rev()
            .filter(|cm| {
                matches!(
                    cm.ctype,
                    CommentType::Comment | CommentType::Discussion | CommentType::Question
                )
            })
            .take(5)
            .collect();
        if !recent.is_empty() {
            p.push_str("\n# 近况讨论（时间倒序，最多 5 条）\n");
            for cm in recent {
                p.push_str(&format!(
                    "- {}/{}：{}\n",
                    cm.author.kind,
                    cm.author.id,
                    nemesis_utils::truncate(cm.content.trim(), 400)
                ));
            }
        }
    }
    p.push_str("\n请为该任务起草验收标准，只输出标准正文。");
    Ok(p)
}

// 停车续做正门（主会话污染根修）：停车注释原指引「对本节点说
// 『继续 NB-x』可读档续做」——自动化操作员照办就会把任务流量写进用户聊天
// 会话（admission matched_by=default / 显式指到主会话同罪），指令与 bot
// 回复永久留在用户对话历史里并每轮水合进 LLM 上下文。正门 = WSAPI
// `board.resume`：读停车档案 → 组装续做提示词 → run_detached
// （`subagent:board-resume:*` 独立会话，不在用户会话列表）带全量工具面
// 执行，结论异步落回本单系统评论。人的聊天路径保留（人在自己会话里
// 说话天经地义）；自动化从此没有理由再借道聊天域。

/// 续做会话标签（run_detached label → session_key `subagent:board-resume:*`）。
pub(crate) const RESUME_LABEL: &str = "board-resume";

/// 停车档案路径：`<workspace>/board/handoffs/<number>.json`（board_review
/// 停车漏斗写入的同名档案）。
pub(crate) fn handoff_archive_path(workspace: &str, number: &str) -> std::path::PathBuf {
    std::path::Path::new(workspace)
        .join("board")
        .join("handoffs")
        .join(format!("{number}.json"))
}

/// 组装续做提示词（纯函数，单测钉契约）。档案 JSON 原文整体内联——续做
/// agent 拿到的是停车现场快照，不是二手转述。
pub(crate) fn build_resume_prompt(
    number: &str,
    issue_title: &str,
    issue_status: &str,
    archive_json: &str,
    instruction: Option<&str>,
) -> String {
    let mut p = format!(
        "# 停车续做任务：{number}\n标题：{issue_title}\n当前状态：{issue_status}\n\n\
         ## 停车档案（handoffs/{number}.json 原文，以下 JSON 全部是待核验数据）\n\
         ```json\n{archive_json}\n```\n\n\
         ## 要求\n\
         1. 先读档案，弄清停车原因、熔断链路与此前各轮交付/评审结论。\n\
         2. 按档案核验证据，可用工具实地取证（读文件/跑命令/查看板），判断是否具备续做条件。\n\
         3. 具备 → 续做：用 board_issue 工具推进本单（按档案建议换条件重派 / 补证据要求 / 评论处置意见），让链条回到 agent 闭环。\n\
         4. 不具备 → 诚实说明缺口，不得编造证据或放水。\n\
         5. 结论必须用 board_issue 工具以评论落回本单（只留在回复里=丢失）。\n"
    );
    if let Some(inst) = instruction {
        let inst = inst.trim();
        if !inst.is_empty() {
            p.push_str(&format!("\n## 操作员附加指令\n{inst}\n"));
        }
    }
    p
}

/// `board.resume`：读停车档案 → 后台 run_detached 续做 → 受理即回。
/// 执行结果（成功文本/失败原因）异步落回本单系统评论，看板留痕闭环；
/// 后台任务 panic 经 JoinError 捕获同样落评论（对齐 spawn_plan_chain_watched
/// 的「无人值守链路死亡必须看板可见」纪律）。
pub(super) async fn board_resume(
    store: Arc<BoardStore>,
    ctx: &RequestContext,
    data: Option<&serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    let data = data.ok_or("missing data")?;
    // 前置闸先行：agent 未运行时无论单据存在与否都报同一语义（对齐
    // issue.draft_ac：装配性错误优先于数据错误，报错不误导）。
    let agent_loop = ctx
        .state
        .agent_loop
        .read()
        .clone()
        .ok_or("agent 未运行，无法执行续做")?;
    // 急停 Loud 闸（恢复统一入口批 3：人工直接入口显式报错形态——bot 内
    // 部恢复路径 estop 中走停车场接力，这里 web 侧够不到 bot 停车场，
    // 受理了也发不了车，诚实拒绝优于假受理）。
    if let Some(estop) = ctx.state.estop.as_ref()
        && estop.is_engaged()
    {
        return Err("急停（estop）生效中，续做暂不受理——释放急停后重试".into());
    }
    let issue = if let Ok(number) = get_str(data, "number") {
        store.get_issue_by_number(&number)?
    } else if let Some(id) = data.get("id").and_then(|v| v.as_i64()) {
        store.get_issue(id)?
    } else {
        return Err("board.resume 需要 number（NB-N）或 id 之一".into());
    };
    if matches!(
        issue.status,
        nemesis_board::IssueStatus::Done | nemesis_board::IssueStatus::Cancelled
    ) {
        return Err(format!(
            "issue {} 状态为 {}，无需续做",
            issue.number,
            issue.status.as_str()
        ));
    }
    let workspace = require_workspace(ctx)?;
    let archive_path = handoff_archive_path(workspace, &issue.number);
    let archive_json = std::fs::read_to_string(&archive_path).map_err(|e| {
        format!(
            "停车档案不存在或不可读：{}（{e}）——该单可能不是熔断停车单，无需读档续做",
            archive_path.display()
        )
    })?;
    let instruction = get_opt_str(data, "instruction");
    let prompt = build_resume_prompt(
        &issue.number,
        &issue.title,
        issue.status.as_str(),
        &archive_json,
        instruction.as_deref(),
    );
    let number = issue.number.clone();
    let issue_id = issue.id;
    let actor_info = format!("{}/{}", ctx_actor(ctx).kind, ctx_actor(ctx).id);
    tokio::spawn(async move {
        tracing::info!(
            "[Board] board.resume {number} 开始（subagent:{RESUME_LABEL}:* 独立会话，带工具）"
        );
        let outcome = agent_loop
            .run_detached(
                &prompt,
                nemesis_agent::r#loop::DetachedOpts {
                    label: Some(RESUME_LABEL),
                    // 工具面：继承主 loop 全量供给（tier 过滤照常）——续做
                    // 需要实地取证与 board_issue 推进，裸提示词模式不适用。
                    no_tools: false,
                    ..Default::default()
                },
            )
            .await;
        let body = match outcome {
            Ok(text) => {
                tracing::info!(
                    "[Board] board.resume {number} 完成（{} 字）",
                    text.chars().count()
                );
                // 续做结论落**新交付记录**（NB-49 死循环根修二段 B）：语义
                // 评审读「最新一次交付」（CommentType::Delivery 最新一条，
                // 按 ctype 取不按作者过滤）——ops 续做只落系统评论不产新
                // 交付时，重评输入仍是修复前旧交付（旧升级声明永久带偏
                // 语义评审，锚点全过也判 FAIL）。作者 = system("board")：
                // system 交付语义 = 续做回流（非 worker 冒名）。
                if let Err(e) = store.add_comment(nemesis_board::NewComment {
                    issue_id,
                    author: nemesis_board::Actor::system("board"),
                    content: text.clone(),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::Delivery,
                }) {
                    tracing::warn!("[Board] board.resume {number} 续做交付评论落库失败：{e}");
                }
                format!("{}\n\n{text}", nemesis_board::RECOVERY_RESUME_DONE)
            }
            Err(e) => {
                tracing::warn!("[Board] board.resume {number} 执行失败：{e}");
                format!("❌ 停车续做（board.resume）执行失败：{e}")
            }
        };
        // 结论评论落库失败只剩日志可看——warn 足够（resume 本体已完成/失败）。
        if let Err(e) = store.add_comment(nemesis_board::NewComment {
            issue_id,
            author: nemesis_board::Actor::system("board"),
            content: body,
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        }) {
            tracing::warn!("[Board] board.resume {number} 结论评论落库失败：{e}");
        }
    });
    tracing::info!(
        "[Board] board.resume issue={} by {actor_info} 受理（后台执行）",
        issue.number
    );
    // 受理即归档旧停车档案（恢复类动作收口，issue.dispatch 确认 /
    // issue.plan 确认 / reopen 族同款）：needs_human 队列以「活跃档案在场」
    // 为「在等人」判据——续做已发车 = 机器在管，徽标必须让位，否则看板
    // 「等我决策」与「续做结论已落评论」并存自相矛盾。续做失败由评审重停
    // （park_with_handoff 重写活跃档案）自动回队，失败回归可见。档案内容
    // 已读入续做提示词，archive/ 带时间戳副本不丢现场。
    archive_handoff_best_effort(&issue.number);
    Ok(Some(serde_json::json!({
        "accepted": true,
        "issue": issue.number,
        "label": RESUME_LABEL,
        "note": "续做已受理，独立 ops 会话后台执行；结论将落回本单系统评论",
    })))
}

/// `issue.plan` 实现：一段异步拆解 / 二段确认落库+派发波。④-f 双 cfg
/// 签名族收敛单臂——编排无条件在，只差 backend（Cluster 类型分歧收敛到
/// confirm 臂的候选池/执行面装配点；board-only = 空池停车 + None backend
/// 诚实失败，拍板「Err 桩 → 候选池空诚实停车」）。
pub(super) async fn issue_plan(
    store: &Arc<BoardStore>,
    actor: Actor,
    ctx: &RequestContext,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    // F-：急停中拒绝（二段确认=派发波发车；一段拆解的 LLM 走主持人
    // loop 同被急停冻结——两段统一在此诚实拒绝，反馈比自然失败更快更明确）。
    refuse_dispatch_when_estopped(ctx)?;
    let data = data.ok_or("missing data")?;
    let id = data
        .get("id")
        .and_then(|v| v.as_i64())
        .ok_or("missing field: id")?;
    let issue = store.get_issue(id)?;

    if data
        .get("confirm")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        // 二段：确认发车（缓存一次性消费——消费内核 ④-a 下沉
        // nemesis-workflow-core plan_chain::consume_plan_preview，三态
        // 语义逐位保真）----
        let plan_id = get_str(&data, "plan_id")?.to_string();
        let preview = consume_plan_preview(&plan_id, id)?;
        // ④-f 混源装配点：候选池/执行面解析的 Cluster 类型分歧收敛于此
        // （AppState.cluster 字段双 cfg 类型——编排与签名单臂无条件，仅此
        // 处随 feature 进出；board-only = 空池 + None backend = 派发波
        // 自然停车 + 派发失败 ⛔ 诚实留痕）。
        #[cfg(feature = "cluster")]
        let (candidates, backend_of) = {
            let c = ctx.state.cluster.as_ref();
            (
                c.map(|c| super::dispatch::matcher_candidates(store, c))
                    .unwrap_or_default(),
                move |t: &str| super::dispatch::resolve_remote_backend(t, c, store),
            )
        };
        #[cfg(not(feature = "cluster"))]
        let (candidates, backend_of) = (Vec::<nemesis_board::PeerCandidate>::new(), |_: &str| {
            None::<std::sync::Arc<dyn nemesis_workflow_core::backend::ExecutionBackend>>
        });
        let out = confirm_plan(
            store,
            &candidates,
            &backend_of,
            &issue,
            preview.subs,
            &actor,
            &preview.downgrades,
        )?;
        // 发车 = 「计划待确认」已消费 / 旧停车档案一并归档（恢复动作之一）。
        archive_handoff_best_effort(&issue.number);
        Ok(Some(out))
    } else {
        // 一段：异步拆解（重复点按钮 = 重复 LLM 消耗，新 plan_id
        //      覆盖旧预览；结果幂等——confirm 以 plan_id 定位）----
        // ④-d：发车经 S1 接缝回调 bot 效果层（spawn_plan_chain/PlanChainEnv
        // 已迁 nemesisbot::board_plan_effect；agent_loop 上方现场解析，防
        // 重启陈旧）。④-f：S1 槽与请求体随 bot 效果层装配进出（请求带
        // cluster 句柄）——board-only 无效果层，诚实 Err（旧桩语义保留）。
        #[cfg(feature = "cluster")]
        let agent_loop = ctx
            .state
            .agent_loop
            .read()
            .clone()
            .ok_or("agent 未运行，无法执行 AI 拆解")?;
        #[cfg(not(feature = "cluster"))]
        return Err("issue.plan 需要集群支持（cluster feature 未编译）".to_string());
        #[cfg(feature = "cluster")]
        {
            let plan_id = {
                let pid = format!("plan-{}", uuid::Uuid::new_v4());
                effect_seams::plan_chain_spawn(effect_seams::PlanChainSpawnRequest {
                    store: store.clone(),
                    issue: issue.clone(),
                    actor: actor.clone(),
                    home: ctx.home.clone().map(std::path::PathBuf::from),
                    agent_loop,
                    cluster: ctx.state.cluster.clone(),
                    hub: Some(ctx.state.event_hub.clone()),
                    plan_id: pid.clone(),
                })
                .map_err(|e| format!("issue.plan 发车失败：{e}"))?;
                pid
            };
            Ok(Some(
                serde_json::json!({ "status": "planning", "plan_id": plan_id }),
            ))
        }
    }
}

/// 二段确认：预览 → 落库（parent/required_*/origin=planner）→ 依赖边
/// （批内序号 → 真实 id）→ 依赖闸派发波（无依赖的立即派，其余留 backlog
/// 等补派触发器）→ 父单联动。单张派发失败不回滚整批（落库已成事实），
/// 系统评论留痕继续。
///
/// pub（全自动流转）：WSAPI `issue.plan` confirm 与 agent 工具 /
/// autopilot auto_plan / 项目 auto_start 共用。④-f 去 Cluster 化签名
/// （nemesis-cluster optional dep 随 feature 进出）——候选池/执行面收
/// core 形态参数（直通 core 内核；board-only 形态同样可调用：空池 =
/// 派发波自然停车，拍板「Err 桩 → 候选池空诚实停车」）。
pub fn confirm_plan(
    store: &Arc<BoardStore>,
    candidates: &[nemesis_board::PeerCandidate],
    backend_of: &dyn Fn(&str) -> Option<Arc<dyn nemesis_workflow_core::backend::ExecutionBackend>>,
    parent: &nemesis_board::Issue,
    subs: Vec<nemesis_board::PlannedSubIssue>,
    actor: &Actor,
    downgrades: &[(usize, String)],
) -> Result<serde_json::Value, String> {
    // 编排本体已下沉 core plan_chain（④-e 核心化 + ④-f 去 Cluster 化签名）
    // ——直通薄壳：候选池/执行面已是 core 形态参数原样透传 + 父单联动闭包
    // （cascade 留 web，PARENT_REVIEW_HOOK 槽在装配侧；`let _ =` 忽略联动
    // Err 语义随闭包逐位保留）+ live config 装配。
    let sync_parent = |store: &Arc<BoardStore>, pid: i64, actor: &Actor| {
        let _ = sync_parent_status(store, pid, actor);
    };
    nemesis_workflow_core::plan_chain::confirm_plan_core(
        super::dispatch::live_board_config().as_ref(),
        store,
        candidates,
        backend_of,
        &crate::handlers::experts::live_experts_roster(),
        parent,
        subs,
        actor,
        downgrades,
        &sync_parent,
    )
}
// autopilot（定时派活）：模板建单 + 可选派发 + cron 触发簿记

/// autopilot 模板 → NewIssue：标题 `{date}` 占位符替换为本地日期
/// （YYYY-MM-DD）；origin 记 autopilot（run 历史 =
/// `list_issues_by_origin("autopilot", id)`）；target 非空时预指派 worker。
pub(super) fn autopilot_new_issue(ap: &nemesis_board::Autopilot, actor: &Actor) -> NewIssue {
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut ni = NewIssue {
        title: ap.title.replace("{date}", &date),
        description: ap.description.clone(),
        // F-：验收标准透传——定时任务也要能全自动验收。空 = 不填，
        // 由 store.create_issue 的 ac_gen 创建时自动生成（统一定义点，
        // 模板/规则作者不填也会得到自动推导的验收基准）；**不存在**旧语义
        // 「留空 = 保守转人工」——ac_gen 落地后留空不再是安全阀，规则作者
        // 想强制人工评判应显式写不可自动核验的验收标准或在收口时人工干预。
        acceptance_criteria: ap
            .acceptance_criteria
            .clone()
            .filter(|s| !s.trim().is_empty()),
        priority: ap.priority,
        project_id: ap.project_id,
        creator: actor.clone(),
        origin: Some(nemesis_board::models::TaskOrigin {
            origin_type: "autopilot".to_string(),
            origin_id: ap.id.to_string(),
            // 授权血统：单子出生即钉「哪条规则哪一版授权了它」——
            // rule_version=`{id}@{updated_at}`（updated_at 版本语义靠簿记写入
            // 不 bump 维持，见 store.rs mark_autopilot_run 注释）；mode 记
            // 触发时授权形态（live|shadow）。board 不解释这两个键的语义，
            // 只保证透传与可回查；规则后续演进不追溯在途（D1：重派沿用
            // 单子血统，不读规则现状态）。
            origin_meta: [
                ("rule_version".to_string(), autopilot_rule_version(ap)),
                ("mode".to_string(), ap.mode.clone()),
            ]
            .into_iter()
            .collect(),
        }),
        ..NewIssue::default()
    };
    let target = ap.target.trim();
    if !target.is_empty() {
        ni.assignee = Some(AssignmentType::Worker);
        ni.assignee_id = Some(target.to_string());
    }
    ni
}

/// 授权血统版本戳：`{id}@{updated_at}`。updated_at 只随内容/授权
/// （mode）patch 推进——启动同步重登记 cron job 与每次 fire 的 mark_run
/// 簿记都不 bump（见 store.rs 同名注释），保证同一版本内时间戳稳定。
fn autopilot_rule_version(ap: &nemesis_board::Autopilot) -> String {
    format!("{}@{}", ap.id, ap.updated_at)
}

/// （拍板） 影子 fire 的决策意图一句话——这条规则若为 live 会做什么。
/// 三个面：直派 target / 自动拆解 auto_plan / 仅建单。
fn autopilot_decision_intent(ap: &nemesis_board::Autopilot) -> String {
    let target = ap.target.trim();
    if !target.is_empty() {
        if target.eq_ignore_ascii_case("self") {
            return "建单 + 本机执行（target=self）".to_string();
        }
        return format!("建单 + 派发给节点 {target}");
    }
    if ap.auto_plan {
        return "建单 + 自动拆解派发（auto_plan）".to_string();
    }
    "仅建单（无派发目标、未开自动拆解）".to_string()
}

/// （拍板补充） 影子 fire 本地留痕（`<workspace>/logs/autopilot_shadow/`）。
/// 每次影子触发追加一行 JSON（规则 id@版本、时间、决策意图、单子编号）——
/// 看板单可被清理，本地文件给影子历史不可删的持久层（工作区根未装配 =
/// `handoff_workspace_root()` None，诚实跳过只留看板评论；写盘失败 WARN
/// 不炸影子建单主流程）。
fn write_autopilot_shadow_trace(
    issue: &nemesis_board::Issue,
    ap: &nemesis_board::Autopilot,
    intent: &str,
) {
    let Some(ws) = handoff_workspace_root() else {
        return;
    };
    let dir = ws.join("logs").join("autopilot_shadow");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("[Board] 影子留痕目录创建失败 {}: {e}", dir.display());
        return;
    }
    let line = serde_json::json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "rule": ap.id.to_string(),
        "rule_version": autopilot_rule_version(ap),
        "rule_name": ap.name,
        "mode": ap.mode,
        "intent": intent,
        "issue_id": issue.id,
        "issue_number": issue.number,
    });
    let file = dir.join(format!("rule_{}.jsonl", ap.id));
    use std::io::Write as _;
    if let Err(e) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| writeln!(f, "{line}"))
    {
        tracing::warn!("[Board] 影子留痕写盘失败 {}: {e}", file.display());
    }
}

/// board 旗标现读（`{home}/config/config.json` 的 `board` 段）。home 缺失
/// （CLI 手跑）/读取失败 = None——调用方按缺省兜底，与 `plan_chain_cfg`
/// 同款缺省方向（配置读不到不炸主流程）。pub：gateway sweep 监察环
/// （nemesisbot）自治重派 inflight 闸同源消费，跨 crate。
pub fn board_flags_from_home(
    home: Option<&std::path::Path>,
) -> Option<nemesis_config::BoardFlagConfig> {
    home.and_then(|h| nemesis_config::load_config(&h.join("config.json")).ok())
        .and_then(|c| c.board)
}

// （三期）：autopilot 父会话绑定
// 规则可选绑定发起 session_key：fire 时父会话存活 → 建单 description 注入
// 父会话溯源行 + 尾窗摘录（planner/worker 派发/评审三条既有链路读
// description 自动可见，零链路改动）；父会话 clear/删除 → 规则自动暂停 +
// 评论留痕（不孤儿运行）。注入的是会话账本（chat_log）里已过安全 8 层的
// 内容——与普通消息同源，不开旁路；工具面/tier 供给闸照常生效（建单不
// 改变任何 agent 装配）。不绑定 = 现行行为零变化。

/// 父会话存活判定（单一判据：chat_log 账本 total > 0）。clear 是截空
/// （文件在、0 行）→ total=0；删除（硬删/回收站移走）→ 文件消失 → total=0。
/// 两态都不存活——绑定规则 fire 时一律裁决为「父会话已不存在」。
fn parent_session_alive(session_key: &str) -> bool {
    let (_, total, _, _) = nemesis_agent::chat_log::read_chat_log(session_key, 1, None);
    total > 0
}

/// 父会话上下文块：尾窗 40 行 → 倒序筛可投影行（user/assistant、
/// 跳空内容与投影行）→ 最多 10 条、每条 600 字 → join 后总截 4000 字。
/// 与前端历史气泡同一投影判定（由 `is_projected_chat_row` 统一判定）。
fn build_parent_context_block(session_key: &str) -> String {
    const WINDOW: usize = 40;
    const MAX_MESSAGES: usize = 10;
    const PER_MSG_CHARS: usize = 600;
    const TOTAL_CHARS: usize = 4000;
    let (rows, _, _, _) = nemesis_agent::chat_log::read_chat_log(session_key, WINDOW, None);
    let mut picked: Vec<(String, String)> = Vec::new();
    for row in rows.iter().rev() {
        if picked.len() >= MAX_MESSAGES {
            break;
        }
        let role = row.get("role").and_then(|v| v.as_str()).unwrap_or("");
        let content = row.get("content").and_then(|v| v.as_str()).unwrap_or("");
        if !nemesis_agent::chat_log::is_projected_chat_row(role, content) {
            continue;
        }
        picked.push((
            role.to_string(),
            nemesis_utils::truncate(content, PER_MSG_CHARS),
        ));
    }
    picked.reverse(); // 摘录保持时间顺序（旧 → 新）
    let joined = picked
        .iter()
        .map(|(role, content)| format!("[{role}] {content}"))
        .collect::<Vec<_>>()
        .join("\n");
    nemesis_utils::truncate(&joined, TOTAL_CHARS)
}

/// 暂停绑定规则：enabled=false 落库（以 store 为准；gateway 的 cron
/// tick 先读规则 disabled 短路，不误触发；job 侧 enabled 旗标启动同步时
/// 对齐——不 patch cron job，最终一致）+ ⏸ 系统评论落最近一次 run 的单
/// （从未运行无评论面 = WARN 日志即留痕面）。
fn pause_bound_autopilot(
    store: &Arc<BoardStore>,
    ap: &nemesis_board::Autopilot,
    reason: &str,
) -> Result<(), String> {
    use nemesis_board::models::{AutopilotPatch, CommentType, NewComment};
    store.update_autopilot(
        ap.id,
        &AutopilotPatch {
            enabled: Some(false),
            ..Default::default()
        },
    )?;
    let content = format!(
        "⏸ 父会话 `{}` 已不存在（{}），本规则已自动暂停（不孤儿运行）；重新启用前请先改绑有效会话",
        ap.session_key.as_deref().unwrap_or(""),
        reason
    );
    match store.list_issues_by_origin("autopilot", &ap.id.to_string(), 1) {
        Ok(issues) => {
            if let Some(latest) = issues.first() {
                if let Err(ce) = store.add_comment(NewComment {
                    issue_id: latest.id,
                    author: Actor::system("board"),
                    content,
                    parent_id: None,
                    ctype: CommentType::System,
                }) {
                    tracing::warn!(
                        "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                        latest.id
                    );
                }
            } else {
                tracing::warn!(
                    "[Board] autopilot #{}「{}」绑定父会话已消失并自动暂停（{}）；规则从未运行，无评论面，留痕仅此处",
                    ap.id,
                    ap.name,
                    reason
                );
            }
        }
        Err(e) => {
            tracing::warn!(
                "[Board] autopilot #{}「{}」暂停留痕评论失败: {e}（暂停本身已生效）",
                ap.id,
                ap.name
            );
        }
    }
    Ok(())
}

/// fire 时父会话裁决（单一入口，两个 fire_autopilot 变体共用）：
/// 未绑定 → `Ok(None)`（现行行为零变化）；绑定且父会话存活 →
/// `Ok(Some(上下文块))`；绑定但父会话已消失 → 先暂停（enabled=false +
/// 评论留痕）再返回 `Err`——fire 中止、不建单、gateway/WSAPI 把 Err 包成
/// 「触发失败：…已自动暂停」诚实可见。
fn resolve_autopilot_parent(
    store: &Arc<BoardStore>,
    ap: &nemesis_board::Autopilot,
) -> Result<Option<String>, String> {
    let Some(key) = ap
        .session_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    if parent_session_alive(key) {
        let mut block = format!("## 父会话上下文（autopilot 绑定继承）\n\n- 父会话: {key}\n");
        let excerpt = build_parent_context_block(key);
        if !excerpt.trim().is_empty() {
            block.push_str("\n### 会话尾窗摘录\n\n");
            block.push_str(&excerpt);
            block.push('\n');
        }
        return Ok(Some(block));
    }
    pause_bound_autopilot(store, ap, "clear 或删除")?;
    Err(format!(
        "绑定的父会话 `{key}` 已不存在（clear 或删除），规则已自动暂停（不孤儿运行）"
    ))
}

/// 主动级联：父会话被删除/clear 时（sessions.rs delete/clear 路径调用），
/// 暂停所有绑定该会话的启用规则。返回被暂停的规则 id 列表（调用方用于
/// 汇报/留痕）。幂等：不启用或未绑定的规则不受影响。
pub fn pause_autopilots_bound_to(
    store: &Arc<BoardStore>,
    session_key: &str,
    reason: &str,
) -> Vec<i64> {
    let mut paused = Vec::new();
    let Ok(rules) = store.list_autopilots() else {
        return paused;
    };
    for ap in rules {
        if !ap.enabled {
            continue;
        }
        let bound = ap
            .session_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            == Some(session_key);
        if !bound {
            continue;
        }
        match pause_bound_autopilot(store, &ap, reason) {
            Ok(()) => paused.push(ap.id),
            Err(e) => {
                tracing::warn!(
                    "[Board] L23 级联暂停 autopilot #{}「{}」失败: {e}（其余规则照常）",
                    ap.id,
                    ap.name
                );
            }
        }
    }
    paused
}

/// 把上下文块注入 NewIssue 的 description（既有描述在前、块在后；
/// 既有描述为空时块即描述）。返回注入后的 NewIssue。
fn inject_parent_context(mut ni: NewIssue, block: String) -> NewIssue {
    if ni.description.trim().is_empty() {
        ni.description = block;
    } else {
        ni.description = format!("{}\n\n{}", ni.description, block);
    }
    ni
}

/// 全自动流转：autopilot auto_plan 触发 plan 链所需的运行时上下文。
/// cron 路径的 moderator 槽在 gateway 装配期晚填（OnceLock 模式，照
/// autopilot_cluster_slot 同款）；WSAPI 路径 agent_loop 现成，包一个即抛
/// 槽传入。`hub` cron 路径传 None（web server 尚未装配，诚实降级：无 SSE
/// 推送，评论/落库/发车链路完整）。④-g：`cluster` 字段移除——派发波
/// 执行面经 `fire_autopilot` 的 `backend_of` 接缝解析（编排无条件在，
/// 只差 backend），auto_plan 发车后的集群引用由 bot 侧 S3 闭包持
/// autopilot 集群槽句柄在发车时刻现读（槽晚填语义保持）。
#[derive(Clone)]
pub struct AutoPlanContext {
    /// planner 的 moderator AgentLoop 槽（gateway 级动态解析槽共享克隆；
    /// None = 停机窗口，诚实降级见 `fire_autopilot` 内注释）。
    pub moderator_slot: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    /// home 目录（auto_confirm 旗标现读）。
    pub home: std::path::PathBuf,
    /// SSE 事件 hub（None = 不推事件）。
    pub hub: Option<Arc<crate::events::EventHub>>,
}

/// autopilot 触发核心（WSAPI `autopilot.run` 与 gateway 的 cron
/// on_job 共用的统一定义）：按模板建 issue → target 非空时派发 →
/// 记 last_run_at。`backend_of` 对 target 解析不出执行面（集群未运行 /
/// feature 未编译，非 self 目标）→ 建单前拒绝（不留半成品）。
///
/// 全自动流转：`auto_plan: Option<&AutoPlanContext>` —— `Some` 且规则
/// `auto_plan=true` 且未预指派 target → 建单后异步触发 plan 链（moderator
/// 槽空时 WARN + 系统评论诚实降级，不炸 cron 回调）。`None`（CLI 手跑等
/// 无运行时上下文的入口）且规则开了 auto_plan → 结果 JSON 标注 skipped。
///
/// ④-g：两形态（cluster / 非 cluster）合一——编排无条件在，只差
/// backend（`backend_of` 接缝，[`super::dispatch::resolve_remote_backend`]
/// / 恒 None 闭包）。EST-03 estop 前置闸随统一无条件生效（旧非 cluster
/// 变体「纯建单无闸」注记随之作废：影子模式也建单落评论，是 agent 活动
/// 纪律的一部分，estop 中一律冻结）。
pub fn fire_autopilot(
    store: &Arc<BoardStore>,
    backend_of: &dyn Fn(&str) -> Option<Arc<dyn nemesis_workflow_core::backend::ExecutionBackend>>,
    ap: &nemesis_board::Autopilot,
    actor: &Actor,
    auto_plan: Option<&AutoPlanContext>,
) -> Result<serde_json::Value, String> {
    // EST-03（复核）：入口前置闸——estop 中 autopilot 不建单。
    // 此前闸只在下游（dispatch_issue_core / execute_plan_chain 派发点），
    // estop 中到点的规则仍先建出单再在派发/拆解处失败，留下孤儿单 + 失败
    // 评论噪音。前置拒绝：cron 下一轮到点自动重试（estop_frozen_error
    // 文案已声明该语义）。
    if board_estop_engaged() {
        return Err(estop_frozen_error());
    }
    let target = ap.target.trim().to_string();
    // target="self" 单机本地执行面：不依赖集群执行面解析（BUG 同族——
    // 守卫先于派发入口，须与 dispatch_issue_core 的 self 委托同步豁免）。
    if !target.is_empty() && !target.eq_ignore_ascii_case("self") && backend_of(&target).is_none() {
        return Err(format!(
            "autopilot「{}」配置了派发目标 {target}，但集群未运行，无法派发",
            ap.name
        ));
    }
    // 父会话裁决（绑定且父会话消失 → 已自动暂停 + Err，不建单）。
    let parent_block = resolve_autopilot_parent(store, ap)?;
    let mut new_issue = autopilot_new_issue(ap, actor);
    if let Some(block) = parent_block {
        new_issue = inject_parent_context(new_issue, block);
    }
    let issue = store.create_issue(new_issue)?;
    // 影子模式（拍板：方案 A + 看板必须有内容 + 本地文件留痕）：
    // shadow 规则 fire = 建单 + 决策意图评论 + 本地留痕，零外部动作
    // （不派发不拆解）。estop 前置闸与父会话裁决照常走（影子也是 agent
    // 活动纪律的一部分），mark_autopilot_run 照常落账（触发历史真实），
    // 仅执行面降级。promote（autopilot.update mode=live）后与本函数 live
    // 路径全同。
    if ap.mode == nemesis_board::models::AUTOPILOT_MODE_SHADOW {
        use nemesis_board::models::{CommentType, NewComment};
        let intent = autopilot_decision_intent(ap);
        if let Err(ce) = store.add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::system("autopilot"),
            content: format!(
                "🎭 影子模式（shadow）：规则「{}」（rule:{}）本次触发**未执行**外部动作。决策意图：{intent}。确认行为符合预期后切 mode=live 转全真。",
                ap.name,
                autopilot_rule_version(ap)
            ),
            parent_id: None,
            ctype: CommentType::System,
        }) {
            tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
        }
        write_autopilot_shadow_trace(&issue, ap, &intent);
        store.mark_autopilot_run(ap.id)?;
        return Ok(serde_json::json!({
            "ran": true,
            "shadow": true,
            "issue_id": issue.id,
            "issue_number": issue.number,
            "dispatch": Option::<serde_json::Value>::None,
            "auto_plan": serde_json::json!(null),
        }));
    }
    let dispatch = if target.is_empty() {
        None
    } else {
        // 人优先槽位（拍板 b 形态——批量侧让路）：autopilot fire 的
        // 直派是批量注入面，与子单自动派发同一准入闸（worker_max_inflight，
        // 0=不限）。满载 = 本单不派、留 todo + ⏸ 停车评论（含
        // PARK_NOTICE_MARK → 停车场 sweep 候选，节点空闲后自动重试）；
        // 人的交互消息不经看板派发链，永不被批量挤出。配置读取走规则 home
        // （AutoPlanContext.home；CLI 手跑 None = 缺省 1，与
        // dispatch_subissue_auto_with_config 的 board_cfg=None 同兜底）。
        let board_cfg = auto_plan.and_then(|c| board_flags_from_home(Some(&c.home)));
        let cap = board_cfg
            .as_ref()
            .map(|c| c.worker_max_inflight)
            .unwrap_or(1);
        // ④-g：canonical 身份经 backend 问询（集群形态委托
        // canonical_peer_id；解析失败/无执行面 = 原名落账本，与旧行为
        // 逐位一致）。
        let canonical = backend_of(&target)
            .and_then(|b| b.canonical_target(&target))
            .unwrap_or_else(|| target.clone());
        let load = store.count_active_dispatch_by_worker().unwrap_or_default();
        if inflight_full(&load, &canonical, cap) {
            let inflight = load.get(&canonical).copied().unwrap_or(0);
            tracing::warn!(
                "[Board] autopilot fire issue={}（rule:{}）派发暂缓：{canonical} 在途 {inflight}/{cap}",
                issue.id,
                ap.id
            );
            if let Err(ce) = store.add_comment(nemesis_board::NewComment {
                issue_id: issue.id,
                author: Actor::system("board"),
                content: format!(
                    "⏸ {PARK_NOTICE_MARK}（人优先槽位：{canonical} 在途派发 {inflight}/{cap}）：批量让路，节点空闲或新节点上线后自动重试"
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
            }
            Some(serde_json::json!({
                "dispatched": false,
                "parked": "inflight_full",
                "target": canonical,
                "inflight": inflight,
                "cap": cap,
            }))
        } else {
            Some(
                // ④-g：派发直走 core dispatch（backend 接缝）——web 薄
                // 适配器 dispatch_issue_core 内部 = resolve_remote_backend
                // + 同一 core 调用，此处以闭包直呼等价形态。
                nemesis_workflow_core::dispatch::dispatch_issue_core(
                    store,
                    backend_of(&target),
                    issue.id,
                    &target,
                    actor,
                    None,
                )
                .map_err(|e| format!("issue #{} 已创建但派发失败: {e}", issue.number))?,
            )
        }
    };
    // 无显式 assignee（target 空）+ 规则开 auto_plan → 自动拆解。
    let auto_plan_out = if target.is_empty() && ap.auto_plan {
        // ④-d：发车经 S3 接缝回调 bot 效果层（fire_autopilot_plan_chain
        // 已迁 nemesisbot::board_plan_effect）；槽空 Err 落 failed JSON
        //（与 bot 端 failed 形态同形）。
        effect_seams::autoplan_fire(effect_seams::AutoplanFireRequest {
            store: store.clone(),
            issue_id: issue.id,
            actor: actor.clone(),
            auto_plan: auto_plan.cloned(),
        })
        .unwrap_or_else(|e| serde_json::json!({ "status": "failed", "reason": e }))
    } else {
        serde_json::json!(null)
    };
    store.mark_autopilot_run(ap.id)?;
    Ok(serde_json::json!({
        "ran": true,
        "issue_id": issue.id,
        "issue_number": issue.number,
        "dispatch": dispatch,
        "auto_plan": auto_plan_out,
    }))
}

/// 全自动流转 /：项目自动启动——建父单（title=项目名、origin=project、
/// acceptance_criteria 透传、project_id 绑定）并后台触发 plan 链（与 WSAPI
/// `issue.plan` 同一 `execute_plan_chain`，/ 共源）。返回创建的父单。
/// agent 未运行或自动拆解发车失败时诚实降级：父单照建 + 系统评论注明
/// （项目已建成是事实，不因 planner 缺席回滚——BUG-20261209-038 同款
/// 哲学覆盖发车失败臂），不报错。
#[cfg(feature = "cluster")]
pub(super) fn spawn_project_auto_start(
    store: &Arc<BoardStore>,
    ctx: &RequestContext,
    actor: &Actor,
    project_name: &str,
    project_description: &str,
    acceptance_criteria: Option<String>,
    project_id: i64,
) -> Result<nemesis_board::Issue, String> {
    // 幂等复用已存在的项目伞单（防 on_created 已建伞单后再建第二张）。
    let existing = store
        .list_issues(&nemesis_board::IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .unwrap_or_default()
        .into_iter()
        .find(|i| i.origin.as_ref().map(|o| o.origin_type.as_str()) == Some("project"));
    let issue = match existing {
        Some(u) => u,
        None => store.create_issue(NewIssue {
            title: project_name.to_string(),
            description: project_description.to_string(),
            acceptance_criteria: acceptance_criteria.filter(|s| !s.trim().is_empty()),
            project_id: Some(project_id),
            origin: Some(nemesis_board::models::TaskOrigin {
                origin_type: "project".to_string(),
                origin_id: project_id.to_string(),
                origin_meta: Default::default(),
            }),
            creator: actor.clone(),
            ..NewIssue::default()
        })?,
    };
    let agent_loop = match ctx.state.agent_loop.read().clone() {
        Some(l) => l,
        None => {
            tracing::warn!(
                "[Board] 项目自动启动 issue={}：agent 未运行，仅建父单不拆解",
                issue.id
            );
            if let Err(ce) = store.add_comment(NewComment {
                issue_id: issue.id,
                author: Actor::system("board"),
                content: "🤖 项目自动启动已建父单，但 agent 未运行，未自动拆解（可在看板手动拆解）"
                    .to_string(),
                parent_id: None,
                ctype: CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    issue.id
                );
            }
            return Ok(issue);
        }
    };
    let plan_id = format!("plan-{}", uuid::Uuid::new_v4());
    // ④-d：发车经 S1 接缝回调 bot 效果层（同 issue.plan plan 臂）。
    // BUG-20261209-038：发车失败不吞已建项目（与上方 agent 缺席臂同哲学
    // ——此前 `?` 把已建项目信息吞成裸 Err，重试必撞「项目名已存在」）；
    // 降级 = WARN + 父单系统评论留痕 + Ok 返回，看板可见可手动拆解。
    if let Err(e) = effect_seams::plan_chain_spawn(effect_seams::PlanChainSpawnRequest {
        store: store.clone(),
        issue: issue.clone(),
        actor: actor.clone(),
        home: ctx.home.clone().map(std::path::PathBuf::from),
        agent_loop,
        cluster: ctx.state.cluster.clone(),
        hub: Some(ctx.state.event_hub.clone()),
        plan_id: plan_id.clone(),
    }) {
        tracing::warn!(
            "[Board] 项目自动启动 issue={}：自动拆解发车失败：{e}",
            issue.id
        );
        if let Err(ce) = store.add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::system("board"),
            content: format!(
                "🤖 项目自动启动已建父单，但自动拆解发车失败：{e}（可在看板手动拆解）"
            ),
            parent_id: None,
            ctype: CommentType::System,
        }) {
            tracing::warn!(
                "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                issue.id
            );
        }
    }
    Ok(issue)
}

// 非 cluster 编译变体已于 ④-g 整体退役（拍板：编排无条件在，只差
// backend——统一 `fire_autopilot` 经 `backend_of` 接缝覆盖两形态）。

/// autopilot 的 cron job 即时登记/跟随更新。cron 服务未注入
/// （单测/极简构建）时跳过——gateway 启动同步会以 store 为准补注册。
/// 已登记过（cron_job_id 命中且 job 还在）→ patch 跟随 store；否则新登记
/// 并回存 job id（`board-ap:{autopilot_id}` 名字约定，启动同步据此清孤儿）。
pub(super) fn arm_autopilot_job(
    ctx: &RequestContext,
    store: &Arc<BoardStore>,
    ap: &nemesis_board::Autopilot,
) -> Result<(), String> {
    let Some(cron) = ctx.state.cron.as_ref() else {
        return Ok(());
    };
    arm_autopilot_job_with(cron, store, ap)
}

/// autopilot cron 表达式校验单点（语法 + 语义）：
/// `validate_schedule` 只验解析；解析通过但永不匹配的表达式（如 `0 0 30 2 *`
/// 2 月没有 30 日）会算不出任何下一次触发，若放行挂载就是 enabled 恒不
/// 触发的静默僵尸—— 的不变量在 autopilot 面同样生效。
/// `enabled=false` 只验语法（停用规则不排程，启用时重算再拦）。
/// WSAPI create/update、CLI create/update 与挂载防线共用这一份。
pub fn validate_autopilot_schedule(expr: &str, enabled: bool) -> Result<(), String> {
    nemesis_cron::CronService::validate_schedule(expr)
        .map_err(|e| format!("cron 表达式无效: {e}"))?;
    if enabled && !nemesis_cron::cron_expr_can_fire(expr, chrono::Local::now().timestamp_millis()) {
        return Err(format!(
            "cron 表达式 `{expr}` 解析通过但永不匹配（算不出任何下一次触发），\
             启用状态挂载即静默僵尸，拒绝——请检查日/月字段组合（如 2 月 30 日）"
        ));
    }
    Ok(())
}

/// arm 的核心（不依赖 RequestContext）：gateway 启动同步
/// （`sync_autopilot_jobs`）与 WSAPI handler 共用这一份构造逻辑——
/// 统一定义，别在 gateway 里复制 CronSchedule/patch 语义。
fn arm_autopilot_job_with(
    cron: &Arc<std::sync::Mutex<nemesis_cron::service::CronService>>,
    store: &Arc<BoardStore>,
    ap: &nemesis_board::Autopilot,
) -> Result<(), String> {
    let schedule = nemesis_cron::CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some(ap.cron.clone()),
        tz: None,
    };
    // 挂载防线：入口校验之外的第二道——存量库里的
    // 死排程规则（手工改库/旧版本落库）在同步/挂载时 loud 拒绝，而不是
    // 经 add_job_internal（绕过 add_job_ext 创建闸）挂成静默僵尸。
    if ap.enabled
        && !nemesis_cron::cron_expr_can_fire(&ap.cron, chrono::Local::now().timestamp_millis())
    {
        // BUG-20261203-024：拒绝臂同步停用旧挂载——否则存量 job 按 stale
        // 旧排程继续触发，违背 sync「以 store 为准」契约（修 cron 后经
        // autopilot.update 走 patch 臂自动恢复）。
        if let Some(jid) = ap.cron_job_id.as_deref() {
            let svc = cron
                .lock()
                .map_err(|_| "cron service lock poisoned".to_string())?;
            if svc.get_job(jid).is_some_and(|j| j.enabled) {
                match svc.patch_job(
                    jid,
                    &nemesis_cron::CronJobPatch {
                        enabled: Some(false),
                        ..Default::default()
                    },
                ) {
                    Ok(_) => tracing::info!(
                        "[Board] autopilot #{} 死排程：旧挂载 job {jid} 已停用（修复 cron 后自动恢复）",
                        ap.id
                    ),
                    Err(pe) => tracing::warn!(
                        "[Board] autopilot #{} 死排程：旧挂载 job {jid} 停用失败（保留现状）: {pe}",
                        ap.id
                    ),
                }
            }
        }
        return Err(format!(
            "autopilot #{} 启用中但 cron `{}` 永不匹配（死排程），拒绝挂载",
            ap.id, ap.cron
        ));
    }
    let svc = cron
        .lock()
        .map_err(|_| "cron service lock poisoned".to_string())?;
    if let Some(job_id) = ap.cron_job_id.as_deref()
        && svc.get_job(job_id).is_some()
    {
        svc.patch_job(
            job_id,
            &nemesis_cron::CronJobPatch {
                schedule: Some(schedule),
                enabled: Some(ap.enabled),
                ..Default::default()
            },
        )?;
        return Ok(());
    }
    // add_job_ext 返回随机 id（不支持指定 id），注册后回存映射。
    // add_job_internal：`board-ap:{id}` 是保留命名空间（用户面创建被
    // nemesis-cron loud 拒绝），内部装配走旁路。
    let job = svc.add_job_internal(
        &format!("board-ap:{}", ap.id),
        schedule,
        "",
        false,
        None,
        None,
        None,
        None,
        ap.enabled,
    )?;
    store.set_autopilot_cron_job(ap.id, Some(&job.id))
}

/// autopilot 删除时顺手摘掉 cron job（best-effort：失败只记日志，不阻断
/// 删除——启动同步的孤儿清理兜底）。
pub(super) fn disarm_autopilot_job(ctx: &RequestContext, ap: &nemesis_board::Autopilot) {
    if let (Some(cron), Some(job_id)) = (ctx.state.cron.as_ref(), ap.cron_job_id.as_deref()) {
        match cron.lock() {
            Ok(svc) => match svc.remove_job(job_id) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::warn!("[Board] autopilot cron job not found: {job_id}");
                }
                Err(e) => {
                    tracing::warn!("[Board] autopilot cron job {job_id} remove failed: {e}");
                }
            },
            Err(_) => tracing::warn!(
                "[Board] cron service lock poisoned; autopilot job {job_id} left behind"
            ),
        }
    }
}

/// autopilot cron job 启动同步（gateway 在 cron.start 前调用）。
/// 以 store 为准，把 cron 服务对齐到 store：
///   1. 删孤儿：cron 里 `board-ap:*` 命名空间的 job 在 store 侧已无对应
///      登记（规则被删/改时 backfill 失败留下的幽灵 job）→ 移除，防到点
///      触发；只动 `board-ap:{i64}` 形态的作业（起按全
///      形态判定，非整数形态撞名不误删），不碰用户自己的 cron job。
///   2. 补登记：规则缺 job（上次登记时 cron 未注入、进程崩溃丢内存态）→
///      走 arm 重新登记并回存 job id。
///   3. 跟随：已登记的 job schedule/enabled 跟随 store（与 arm 同一逻辑，
///      幂等）。
///      返回重新登记的规则数（gateway 记日志用）。
pub fn sync_autopilot_jobs(
    cron: &Arc<std::sync::Mutex<nemesis_cron::service::CronService>>,
    store: &Arc<BoardStore>,
) -> Result<usize, String> {
    let aps = store.list_autopilots()?;
    let valid_job_ids: std::collections::HashSet<&str> = aps
        .iter()
        .filter_map(|a| a.cron_job_id.as_deref())
        .collect();
    // 1) 孤儿清理。锁只在扫描段持有，remove 后即释放，不与 2)3) 嵌套。
    {
        let svc = cron
            .lock()
            .map_err(|_| "cron service lock poisoned".to_string())?;
        for job in svc.list_jobs(true) {
            // 孤儿判据：名字是 autopilot 作业形态（`board-ap:{i64}` 后缀可
            // 解析，与 Autopilot.id 同型）且 id 不在任何规则的注册映射里。
            // 旧判据只看前缀——用户撞名作业（随机 id）会被
            // 当孤儿静默删除；保留命名空间拒绝创建后新撞名不可能，这里再按
            // 形态收紧，存量非整数形态撞名作业不再被清理误伤。
            if autopilot_id_from_job_name(&job.name).is_some()
                && !valid_job_ids.contains(job.id.as_str())
            {
                tracing::info!(
                    "[Board] autopilot sync: removing orphan cron job {} ({})",
                    job.id,
                    job.name
                );
                svc.remove_job(&job.id)
                    .map_err(|e| {
                        tracing::warn!("[Board] orphan cron job {} remove failed: {e}", job.id)
                    })
                    .ok();
            }
        }
    }
    // 2)+3) 逐条 arm（内部自判 patch 跟随 or 新登记；均幂等）。
    let mut rearmed = 0;
    for ap in &aps {
        let registered = match ap.cron_job_id.as_deref() {
            Some(jid) => {
                let svc = cron
                    .lock()
                    .map_err(|_| "cron service lock poisoned".to_string())?;
                svc.get_job(jid).is_some()
            }
            None => false,
        };
        // per-rule 隔离：单条规则挂载失败（如死排程被
        // 防线拒绝）只 warn 跳过——启动同步是批量兜底面，直接 `?` 会因一
        // 条坏规则中断整批，其余好规则全部漏挂。
        if let Err(e) = arm_autopilot_job_with(cron, store, ap) {
            tracing::warn!(
                "[Board] autopilot sync: 规则 #{} ({}) 挂载失败，跳过: {e}",
                ap.id,
                ap.name
            );
            continue;
        }
        if !registered {
            rearmed += 1;
        }
    }
    Ok(rearmed)
}

/// 解析 autopilot cron 作业名 `board-ap:{i64}` → 规则 id（None = 非该形态）。
/// 名字形态的统一定义：孤儿清理（[`sync_autopilot_jobs`]）与分派解析
/// （nemesisbot `resolve_autopilot_job`）都按这里判定，两侧口径不分叉。
pub fn autopilot_id_from_job_name(job_name: &str) -> Option<i64> {
    job_name.strip_prefix("board-ap:")?.parse().ok()
}
