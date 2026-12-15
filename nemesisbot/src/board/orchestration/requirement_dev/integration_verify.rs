//! 需求开发流程（requirement-dev）固定节点③：集成验证节点（步骤 7/8）。
//!
//! 职责边界（批 3 计划 §六.2）：
//! - **可见验证单**（`origin_type = req_verify`，`required_profession = Some("test-blackbox")`）：
//!   与出包节点自动派发的隐藏修复单（`req_fix`）不同，验证单是可见的执行单——
//!   验证者拿到**冻结验收标准 + 打包清单 + 封存提交 SHA + `<TEST_VERDICT>` 契约**，
//!   在真机/真环境执行集成验证并回传结构化结论。
//! - **幂等闸**：同一项目存在未终态 `req_verify` 单时，不再重复建单（sweep/补派触发器接管）。
//! - **结论消费**：复用全量 `review_issue`——验证单交付回写 in_review 后由既有评审
//!   链消费 `<TEST_VERDICT>`（PASS = 收口推进 / FAIL = 回流开发）。评审四分支里
//!   `RouteToDevFix` 臂对本流程特判：验证单 FAIL 时不挂起测试单等修复自动唤醒，
//!   而是（同 [`super::package`] 的回流失效语义）直接退回步骤 5（`phase = Implementing`）
//!   并派生可见 `req_fix`（共享 [`super::package::MAX_FIX_ROUNDS`] 封顶）。
//! - **PASS 收口**：`req_verify` 评审 PASS → `on_subtasks_complete`（全子单收口
//!   钩子）完成步骤 7、进入步骤 8（`phase = Delivering`）并走共享
//!   `trigger_project_completion_with_flag`。

use std::path::Path;

use nemesis_board::models::{
    CommentType, IssueFilter, NewComment, NewIssue, Project, ProjectPhase, TaskOrigin,
};
use nemesis_board::{Actor, Issue, IssueStatus, REQ_VERIFY_ORIGIN_TYPE};
use tracing::{info, warn};

use crate::board::review::BoardReviewDeps;

use super::draft::ensure_umbrella_issue;
use super::package::{MAX_FIX_ROUNDS, PACKAGE_MANIFEST_REL_PATH, count_project_fix_rounds};

/// 验证单标准标题前缀。
const VERIFY_TITLE_PREFIX: &str = "集成验证（步骤 7/8）：";

/// 项目是否存在未终态验证单（幂等闸）。
fn has_active_verify_issue(deps: &BoardReviewDeps, project_id: i64) -> Result<bool, String> {
    let issues = deps.store.list_issues(&IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    Ok(issues.iter().any(|i| {
        i.origin
            .as_ref()
            .is_some_and(|o| o.origin_type == REQ_VERIFY_ORIGIN_TYPE)
            && !matches!(i.status, IssueStatus::Done | IssueStatus::Cancelled)
    }))
}

/// 组装集成验证单任务描述（冻结 AC + 打包清单 + 封存 SHA + `<TEST_VERDICT>` 契约）。
pub(crate) fn build_verify_description(
    project: &Project,
    manifest_json: Option<&str>,
    commit_sha: Option<&str>,
    fix_rounds_used: usize,
) -> String {
    let ac = if project.acceptance_criteria.trim().is_empty() {
        "（项目未冻结验收标准——请对照 docs/requirement.md 与 docs/plan.md 全量验证）".to_string()
    } else {
        project.acceptance_criteria.trim().to_string()
    };

    let manifest_section = match manifest_json {
        Some(m) if !m.trim().is_empty() => format!(
            "## 打包清单（docs/{PACKAGE_MANIFEST_REL_PATH}）\n\n```json\n{}\n```\n",
            m.trim()
        ),
        _ => "## 打包清单\n\n（无打包清单——按源代码形态验证）\n".to_string(),
    };

    let commit_section = commit_sha
        .map(|s| format!("## 封存提交\n\n`{s}`\n"))
        .unwrap_or_else(|| "## 封存提交\n\n（本环节未执行封存提交）\n".to_string());

    format!(
        "## 职责\n\n\
         你是集成验证执行者。请在本机对项目交付做**集成级验证**：按冻结验收标准逐条执行、\
         记录每条的客观验证命令与完整输出（含退出码），并给出最终结构化结论。\n\n\
         ## 冻结验收标准（逐条必验）\n\n{ac}\n\n\
         {manifest_section}\n{commit_section}\n\
         ## 修复上下文\n\n\
         本轮为此前第 {fix_rounds_used}/{MAX_FIX_ROUNDS} 轮开发修复后的验证。\n\n\
         ## 结论契约（必须遵守）\n\n\
         汇报正文必须以一行结构化结论收尾，格式：\n\n\
         ```\n<TEST_VERDICT verdict=PASS|FAIL|BLOCKED failed=\"未通过的验收标准编号或摘要\" blocked=\"受阻原因摘要\"/>\n\
         ```\n\n\
         - `PASS` = 全部验收标准均客观通过（附逐条证据）；\n\
         - `FAIL` = 存在未通过项（`failed` 必填，列出具体未通过条目与证据）；\n\
         - `BLOCKED` = 环境/权限受阻无法验证（`blocked` 必填，说明受阻原因）。\n\n\
         证据纪律：只结论不构成验收证据——每条验收标准都要给出执行的命令原文与关键输出（含退出码）。",
        ac = ac,
    )
}

/// 派发集成验证单（复用引擎 `dispatch_subissue_auto_core`，无节点可派时留痕等补派）。
fn dispatch_verify_issue(deps: &BoardReviewDeps, verify_issue_id: i64, actor: &Actor) {
    let candidates = nemesis_web::handlers::board::matcher_candidates(&deps.store, &deps.cluster);
    let backend_of = |t: &str| {
        nemesis_web::handlers::board::resolve_remote_backend(t, Some(&deps.cluster), &deps.store)
    };
    match nemesis_workflow_core::dispatch::dispatch_subissue_auto_core(
        nemesis_web::handlers::board::live_board_config().as_ref(),
        &deps.store,
        &candidates,
        &backend_of,
        &nemesis_web::handlers::experts::live_experts_roster(),
        verify_issue_id,
        actor,
        true,
    ) {
        Ok(Some(_)) => {}
        Ok(None) => {
            let _ = deps.store.add_comment(NewComment {
                issue_id: verify_issue_id,
                author: actor.clone(),
                content:
                    "⏸ 集成验证单暂缓派发：当前无可用执行节点，将在节点上线后由 sweep 自动派发"
                        .to_string(),
                parent_id: None,
                ctype: CommentType::System,
            });
        }
        Err(e) => {
            warn!("[ReqDev] 集成验证单 {verify_issue_id} 自动派发失败：{e}");
        }
    }
}

/// 进入步骤 7/8（集成验证）：创建可见集成验证单并自动派发（幂等）。
///
/// 步骤留痕统一走 [`super::steps::complete_step6_enter_step7`]：返回 `true` =
/// 步骤 6 完成、确实迁入步骤 7（正常推进，发 🧪 评论）；返回 `false` = 原先已
/// 在步骤 7（重启恢复补建验证单，发 🔁 恢复评论，不重复步骤留痕）。
///
/// `step6_note`：步骤 6（验证构建）的收尾注记（出包成功/诚实跳过/恢复复跑），
/// `None` 时用恢复缺省文案。
///
/// 返回 `Ok(Some(issue))` = 新建验证单；`Ok(None)` = 幂等命中（已有活跃验证单）。
pub(crate) fn enter_integration_verify(
    deps: &BoardReviewDeps,
    project_id: i64,
    step6_note: Option<&str>,
) -> Result<Option<Issue>, String> {
    let project = deps.store.get_project(project_id)?;
    if has_active_verify_issue(deps, project_id)? {
        info!("[ReqDev] 项目 {project_id} 已有活跃集成验证单，跳过重复建单（幂等）");
        return Ok(None);
    }

    let system = Actor::system("board");
    let umbrella = ensure_umbrella_issue(&deps.store, &project, &system)?;
    let fresh_step7 = super::steps::complete_step6_enter_step7(
        &deps.store,
        project.id,
        step6_note.unwrap_or("重启恢复：复跑出包后进入"),
        "集成验证单派发执行",
    );

    // 验证单是步骤 7（集成验证）的工单：parent 挂步骤 7 固定步骤单（拍板：
    // 步骤单创建子 issue 干活、结果返回步骤单），缺席回落伞单。
    let verify_parent = super::step_issues::find_step_issue(&deps.store, project.id, 7)
        .ok()
        .flatten()
        .map(|s7| s7.id)
        .unwrap_or(umbrella.id);

    // 读取打包清单与封存 SHA（出包节点产物；缺席诚实注记）。
    let manifest_json = read_manifest_json(&project);
    let commit_sha = manifest_json
        .as_deref()
        .and_then(extract_commit_sha_from_manifest);
    let fix_rounds_used = count_project_fix_rounds(deps, project.id)?;

    let description = build_verify_description(
        &project,
        manifest_json.as_deref(),
        commit_sha.as_deref(),
        fix_rounds_used,
    );

    let verify_issue = deps.store.create_issue(NewIssue {
        title: format!("{VERIFY_TITLE_PREFIX}{}", project.name),
        description,
        priority: nemesis_board::models::priority::HIGH,
        creator: system.clone(),
        project_id: Some(project.id),
        parent_issue_id: Some(verify_parent),
        required_profession: Some("test-blackbox".to_string()),
        acceptance_criteria: Some(
            "完成集成验证并以一行 <TEST_VERDICT .../> 结构化结论收尾（PASS 附逐条证据；\
             FAIL 列出未通过项；BLOCKED 说明受阻原因）。"
                .to_string(),
        ),
        origin: Some(TaskOrigin {
            origin_type: REQ_VERIFY_ORIGIN_TYPE.to_string(),
            origin_id: format!("project:{}:verify", project.id),
            origin_meta: Default::default(),
        }),
        ..Default::default()
    })?;

    let comment = if fresh_step7 {
        format!(
            "🧪 步骤 6/8（验证构建）完成，进入步骤 7/8（集成验证）——已创建验证单 {}\
             （职能 test-blackbox，携带冻结验收标准与打包清单，挂本单）。",
            verify_issue.number
        )
    } else {
        format!(
            "🔁 重启恢复：集成验证单缺席，已补建验证单 {}（职能 test-blackbox，\
             携带冻结验收标准与打包清单，挂本单）。",
            verify_issue.number
        )
    };
    let _ = deps.store.add_comment(NewComment {
        issue_id: verify_parent,
        author: system,
        content: comment,
        parent_id: None,
        ctype: CommentType::System,
    });

    dispatch_verify_issue(deps, verify_issue.id, &Actor::system("board"));
    Ok(Some(verify_issue))
}

/// 读取打包清单 JSON 原文（供验证单任务描述内嵌）。
fn read_manifest_json(project: &Project) -> Option<String> {
    let dir = project.directory.as_deref()?.trim();
    if dir.is_empty() {
        return None;
    }
    let raw =
        std::fs::read_to_string(Path::new(dir).join(super::package::PACKAGE_MANIFEST_REL_PATH))
            .ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 从打包清单 JSON 抽取 `commit_sha` 字段（文本级容忍——清单损坏时验证仍可推进）。
fn extract_commit_sha_from_manifest(manifest_json: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(manifest_json)
        .ok()?
        .get("commit_sha")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
}

/// 集成验证单 FAIL 回流处置（评审 `RouteToDevFix` 臂特判消费）：
/// 取消过期验证单（cancelled）→ `phase` 退回 `Implementing` → 派生可见 `req_fix`
///（共享 [`super::package::MAX_FIX_ROUNDS`] 封顶；超限停车转人工由
/// [`super::package::spawn_dev_fix_issue`] 统一裁决）。
pub(crate) fn handle_verify_failure(
    deps: &BoardReviewDeps,
    verify_issue: &Issue,
    failed_acs: &[String],
    report_excerpt: &str,
) -> Result<(), String> {
    let project_id = verify_issue.project_id.ok_or_else(|| {
        format!(
            "集成验证单 {} 无项目归属，无法回流（数据形态异常）",
            verify_issue.number
        )
    })?;
    let project = deps.store.get_project(project_id)?;
    let system = Actor::system("board");

    // 取消过期验证单（下轮重验会新建）。
    if verify_issue.status != IssueStatus::Cancelled {
        let _ = deps
            .store
            .transition_issue(verify_issue.id, IssueStatus::Cancelled, &system);
    }

    let failed_desc = if failed_acs.is_empty() {
        "（验证者未列明具体失败项——请按报告全文排查）".to_string()
    } else {
        failed_acs.join("、")
    };
    let diagnostic_body = format!(
        "### 未通过的验收项\n\n{failed_desc}\n\n### 验证报告证据摘要\n\n{}",
        super::package::tail_utf8(report_excerpt, 2048)
    );

    match super::package::spawn_dev_fix_issue(
        deps,
        &project,
        "步骤 7/8（集成验证）",
        7,
        "验证检出缺陷",
        &diagnostic_body,
    )? {
        Ok(fix_issue) => {
            info!(
                "[ReqDev] 项目 {} 集成验证 FAIL → 已派生修复单 {}（退回 implementing）",
                project.id, fix_issue.number
            );
            Ok(())
        }
        Err(stop_msg) => {
            warn!(
                "[ReqDev] 项目 {} 集成验证 FAIL 回流超预算停车：{stop_msg}",
                project.id
            );
            Ok(())
        }
    }
}

/// 重启恢复（步骤 7/8 集成验证段）：`phase = Integrating` 且无活跃验证单的项目
/// 补建验证单（挂卡/派发窗口被重启打断的自愈）；有活跃验证单时交由 sweep 接管。
/// `phase = Delivering` 但收口未走完的项目 → 走共享收口触发器复评。
/// 终态项目（人工收口/归档）一律不再接手续跑。
pub(crate) fn recover_integration_verify(deps: &BoardReviewDeps) {
    let Ok(projects) = deps.store.list_projects() else {
        return;
    };
    for project in projects
        .into_iter()
        .filter(|p| p.project_type == nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV)
        .filter(|p| !super::steps::is_terminal_project_status(&p.status))
    {
        if project.phase == ProjectPhase::Integrating.as_str() {
            match has_active_verify_issue(deps, project.id) {
                Ok(false) => {
                    if let Err(e) = enter_integration_verify(deps, project.id, None) {
                        warn!("[ReqDev] 恢复：项目 {} 补建集成验证单失败：{e}", project.id);
                    }
                }
                Ok(true) => {}
                Err(e) => warn!("[ReqDev] 恢复：项目 {} 验证单幂等检查失败：{e}", project.id),
            }
            continue;
        }
        if project.phase == ProjectPhase::Delivering.as_str() {
            super::super::trigger_project_completion_with_flag(deps, project.id);
        }
    }
}

#[cfg(test)]
#[path = "integration_verify_tests.rs"]
mod integration_verify_tests;
