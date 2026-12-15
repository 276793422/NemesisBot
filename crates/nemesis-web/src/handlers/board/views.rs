// 机械拆分：本文件内容由 board.rs 原样搬入（纯代码搬家，行为零变更）。

use super::*;

/// issue → 看板视图 JSON：本体已下沉 core dispatch（B2.2 ③-c-1，store
/// 纯读投影）——本转发保 `views::issue_to_view` / `super::` 路径与
/// pub(super) 签名稳定（消费面含 board-only 形态，转发行不带 cfg）。
pub(super) fn issue_to_view(
    store: &BoardStore,
    issue: &nemesis_board::Issue,
) -> Result<serde_json::Value, String> {
    nemesis_workflow_core::dispatch::issue_to_view(store, issue)
}

pub(super) fn build_filter(data: &serde_json::Value) -> Result<IssueFilter, String> {
    let mut filter = IssueFilter {
        query: get_opt_str(data, "query"),
        ..Default::default()
    };
    if let Some(s) = get_opt_str(data, "status") {
        filter.status = Some(IssueStatus::from_str(&s).ok_or_else(|| format!("未知 status: {s}"))?);
    }
    if let Some((at, aid)) = parse_assignee(data)? {
        filter.assignee = Some((at, aid));
    }
    if let Some(p) = data.get("project_id").and_then(|v| v.as_i64()) {
        filter.project_id = Some(p);
    }
    filter.priority = nemesis_board::models::priority::parse_priority(data.get("priority"))?;
    // /+（看板项目档案 goal）：用户面列表默认排除——归档项目子单 /
    // 已取消单 / hidden 单。前端两个页签（列表/看板）同走 issue.list，一处
    // 默认两处生效；显式 `include_*: true` 才放行。hidden 没有放行口
    // （永久收起语义，goal）；详情接口不走这里（单查不受影响）。
    filter.exclude_archived_projects = !data
        .get("include_archived_projects")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    filter.exclude_cancelled = !data
        .get("include_cancelled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    filter.exclude_hidden = true;
    Ok(filter)
}

/// 拒绝嵌套 patch 形态（`{id, patch:{...}}`）。本模块所有 update 命令只认
/// 扁平形态（字段直接放 data 顶层）；嵌套形态下空 patch 静默不生效还回
/// `updated:true`（前端嵌套形态排障成本高，后端必须 loud
/// 拒绝而不是靠调用方自觉）。
pub(super) fn reject_nested_patch(data: &serde_json::Value) -> Result<(), String> {
    if data.get("patch").is_some_and(|v| v.is_object()) {
        return Err(
            "不支持嵌套 patch 形态：把要更新的字段直接放在 data 顶层（扁平形态），\
             例如 {\"id\":1,\"title\":\"新标题\"}；{\"id\":1,\"patch\":{...}} 不会生效"
                .into(),
        );
    }
    Ok(())
}

pub(super) fn build_patch(data: &serde_json::Value) -> Result<IssuePatch, String> {
    Ok(IssuePatch {
        title: get_opt_str(data, "title"),
        description: get_opt_str(data, "description"),
        priority: nemesis_board::models::priority::parse_priority(data.get("priority"))?,
        project_id: data.get("project_id").and_then(|v| v.as_i64()),
        due_date: data.get("due_date").and_then(|v| v.as_i64()),
        position: data.get("position").and_then(|v| v.as_i64()),
        acceptance_criteria: get_opt_str(data, "acceptance_criteria"),
        parent_issue_id: data.get("parent_issue_id").and_then(|v| v.as_i64()),
    })
}

/// WSAPI issue 载荷 → NewIssue（pub：agent 工具 `board_issue create` 复用
/// 同一份字段解析/默认值/assignee 配对语义——统一定义）。
pub fn build_new_issue(data: &serde_json::Value, actor: Actor) -> Result<NewIssue, String> {
    let mut ni = NewIssue {
        title: get_str(data, "title")?,
        description: get_opt_str(data, "description").unwrap_or_default(),
        priority: nemesis_board::models::priority::parse_priority(data.get("priority"))?
            .unwrap_or(nemesis_board::models::priority::MEDIUM),
        creator: actor,
        acceptance_criteria: get_opt_str(data, "acceptance_criteria"),
        due_date: data.get("due_date").and_then(|v| v.as_i64()),
        parent_issue_id: data.get("parent_issue_id").and_then(|v| v.as_i64()),
        project_id: data.get("project_id").and_then(|v| v.as_i64()),
        ..NewIssue::default()
    };
    if let Some((at, aid)) = parse_assignee(data)? {
        ni.assignee = Some(at);
        ni.assignee_id = Some(aid);
    }
    // 人工触点体系：质量档（标准/体验型——体验型才挂规格+原型
    // 两触点）+ 任务级无人值守覆盖（None=继承项目/全局；Some=显式表态）。
    // 缺键即缺省——存量前端/工具建单行为字节不变。
    if let Some(q) = get_opt_str(data, "quality") {
        ni.quality = q;
    }
    ni.unattended = data.get("unattended").and_then(|v| v.as_bool());
    // 职能 slug 直建单面（planner 之外的手工入口；空串/空白 = 不限）。
    if let Some(p) = get_opt_str(data, "required_profession") {
        ni.required_profession = (!p.trim().is_empty()).then_some(p);
    }
    // 环境能力硬条件（批）：直建单面手工入口；字符串数组、空白项
    // 剔除（形态校验只在 planner 拆解链，这里宽容收纳）。
    if let Some(arr) = data.get("required_capabilities").and_then(|v| v.as_array()) {
        ni.required_capabilities = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim))
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }
    if let Some(o) = get_opt_str(data, "origin_type") {
        // origin_meta 透传（v21；JSON object of string → map，非字符串值
        // 诚实忽略——坐标映射约定 string 值域）。
        let mut origin_meta = std::collections::BTreeMap::new();
        if let Some(m) = data.get("origin_meta").and_then(|v| v.as_object()) {
            for (k, v) in m {
                if let Some(s) = v.as_str() {
                    origin_meta.insert(k.clone(), s.to_string());
                }
            }
        }
        ni.origin = Some(nemesis_board::models::TaskOrigin {
            origin_type: o,
            origin_id: get_opt_str(data, "origin_id").unwrap_or_default(),
            origin_meta,
        });
    }
    Ok(ni)
}

// B35「需要人的事」（注意力经济：聚合面只显示需要人的信号，避免前端
// 四处信号四连发拉全量）---

/// 单子级「需要人」归组（排他，优先级 escalated > fused > plan_failed；
/// 终态 done/cancelled 一律不归组——已收口的单不需要人）。
/// 判据（最后一条 system 评论是转人工/熔断类终态动作的落点，之后不会再有
/// system 评论直到人工介入，子串判据可靠）：
/// - 🤷 评审侧无法定案/故障转人工（board_review 三落点共用的标记）
/// - 🛑 自治重派熔断冻结停车（sweep 冻结漏斗标记）
/// - 「拆解失败」/「拆解超时」planner 链耗尽（可手动重拆或人工建子单）
fn needs_human_group_for(
    last_system_comment: Option<&str>,
    status: nemesis_board::IssueStatus,
) -> Option<&'static str> {
    use nemesis_board::IssueStatus;
    if matches!(status, IssueStatus::Done | IssueStatus::Cancelled) {
        return None;
    }
    let c = last_system_comment?;
    if c.contains('🤷') {
        Some("escalated")
    } else if c.contains('🛑') {
        Some("fused")
    } else if c.contains("拆解失败") || c.contains("拆解超时") {
        Some("plan_failed")
    } else {
        None
    }
}

/// 截断系统评论为 reason 摘要（单行 + 160 字上限）。
fn truncate_reason(c: &str) -> String {
    let one_line: String = c
        .chars()
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
        .collect();
    one_line.chars().take(160).collect()
}

/// 聚合（四组一次返回）：
/// - **escalated 待裁决**：停车档案在场（✋ 强信号，与 needs_user 同源投影；
///   状态闸 InReview|InProgress——档案是漏归档残留则不亮牌）或最后
///   system 评论含 🤷。
/// - **fused 冻结**：最后 system 评论含 🛑（重派熔断，转人工处置）。
/// - **plan_failed 拆解失败**：最后 system 评论含「拆解失败」/「拆解超时」。
/// - **challenge_pending 挑战挂起**（挑战回路批 3）：Blocked + 活跃修订单
///   在场（与派发闸挂起文案同判定）——回路自锁无需人工（评审通过自动
///   恢复），但注意力面应当可见修订进展（判定与评论子串解耦：结构化
///   谓词不随文案漂移）。
/// - **shadow 影子待 promote**（规则维度，B34/D2-D3 拍板产物）：mode=shadow
///   且触发过（last_run_at 在场）且启用的规则——单子历史按 origin 反查，
///   这里给规则清单。
pub(super) fn aggregate_needs_human(
    store: &BoardStore,
    handoffs: &std::collections::HashMap<String, serde_json::Value>,
) -> Result<serde_json::Value, String> {
    // 归档项目排除（A2 同口径）：归档是可恢复的暂停——辖下待裁决/熔断/
    // 拆解失败/挑战挂起单不进「需要人的事」与页签红点；恢复项目后原样
    // 回来。
    let issues = store.list_issues(&nemesis_board::models::IssueFilter {
        exclude_archived_projects: true,
        ..Default::default()
    })?;
    // 触点臂批量投影（needs_user_projection 触点臂的输入）：活卡一次查询，
    // per-issue 只做 map 命中（同 issue.list 依赖/触点徽标模式，不 N+1）。
    let mut pending_tp_by_issue: std::collections::HashMap<i64, nemesis_board::models::Touchpoint> =
        std::collections::HashMap::new();
    for tp in store.list_pending_touchpoints()? {
        pending_tp_by_issue.entry(tp.issue_id).or_insert(tp);
    }
    let mut escalated = Vec::new();
    let mut fused = Vec::new();
    let mut plan_failed = Vec::new();
    let mut challenge_pending = Vec::new();
    for issue in &issues {
        // ⓪ 挑战挂起：Blocked + 活跃修订单（子单里 origin_type=
        // challenge_amendment 且未到终态）——与 dispatch_gates 挑战挂起
        // 文案同一谓词；终态已在上游 needs_human_group_for 排除，这里
        // 再挡一次（Blocked 非终态恒真，防御性一致）。
        if issue.status == nemesis_board::IssueStatus::Blocked
            && store
                .list_children(issue.id)
                .unwrap_or_default()
                .iter()
                .any(|c| {
                    c.origin.as_ref().is_some_and(|o| {
                        o.origin_type == nemesis_board::AMENDMENT_ORIGIN_TYPE
                            && !matches!(
                                c.status,
                                nemesis_board::IssueStatus::Done
                                    | nemesis_board::IssueStatus::Cancelled
                            )
                    })
                })
        {
            challenge_pending.push(serde_json::json!({
                "id": issue.id,
                "number": issue.number,
                "title": issue.title,
                "status": issue.status.as_str(),
                "priority": issue.priority,
                "reason": "挑战处理中：活跃修订单正在修订单据，评审通过后自动恢复派发",
            }));
            continue;
        }
        // ① 待裁决：档案在场（needs_user_projection 自带状态闸）优先；
        // 触点活卡兜底（同函数触点臂——requirement-dev 等人裁决主形态）。
        let nu = needs_user_projection(handoffs, issue, pending_tp_by_issue.get(&issue.id));
        let last_sys = store.last_system_comment(issue.id)?;
        let group = if nu.is_some() {
            Some("escalated")
        } else {
            needs_human_group_for(last_sys.as_deref(), issue.status)
        };
        let Some(group) = group else { continue };
        let row = serde_json::json!({
            "id": issue.id,
            "number": issue.number,
            "title": issue.title,
            "status": issue.status.as_str(),
            "priority": issue.priority,
            "reason": last_sys.as_deref().map(truncate_reason).unwrap_or_default(),
            "needs_user": nu,
        });
        match group {
            "escalated" => escalated.push(row),
            "fused" => fused.push(row),
            _ => plan_failed.push(row),
        }
    }
    let shadow: Vec<serde_json::Value> = store
        .list_autopilots()?
        .into_iter()
        .filter(|ap| {
            ap.enabled
                && ap.mode == nemesis_board::models::AUTOPILOT_MODE_SHADOW
                && ap.last_run_at.is_some()
        })
        .map(|ap| {
            serde_json::json!({
                "id": ap.id,
                "name": ap.name,
                "title": ap.title,
                "cron": ap.cron,
                "last_run_at": ap.last_run_at,
            })
        })
        .collect();
    let total =
        escalated.len() + fused.len() + plan_failed.len() + challenge_pending.len() + shadow.len();
    Ok(serde_json::json!({
        "groups": {
            "escalated": escalated,
            "fused": fused,
            "plan_failed": plan_failed,
            "challenge_pending": challenge_pending,
            "shadow": shadow,
        },
        "total": total,
    }))
}
