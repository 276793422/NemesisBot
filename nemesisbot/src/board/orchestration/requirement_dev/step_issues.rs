//! 需求开发八步**步骤单**（拍板：每一步都是一个 issue，点开单子看结果）。
//!
//! 职责与不变量：
//! 1. 项目立项时（`on_created`）建齐 8 张步骤单（步骤 1/2/3/4/5/6/7/8，
//!    parent = 伞单，`origin_type = req_step`，`origin_meta.step_no` 标
//!    步骤号），固定不动——步骤单是环节的「户口」，永不新建/重建。
//! 2. **步骤单自己不干活**：需要干活时由步骤单创建子 issue（工单）——
//!    步骤 2 建方案起草单（`req_draft`）、步骤 5 内跑开发子单、步骤 6
//!    执行打包脚本、步骤 7 建验证单、步骤 8 挂人工验收卡。子单干完 →
//!    结果以系统评论返回步骤单（步骤单上能看到每轮产出），由步骤单
//!    呈现给用户；用户打回 → 不新建步骤单，步骤单再建一张**新子单**
//!    再干一轮（如步骤 2 驳回 = 关当前起草单 + 建新一轮起草单）。
//! 3. 步骤流转（进入/完成/回流）由 [`steps::emit_trace`] 驱动
//!    [`sync_step_issue`]：进入 = `in_progress`、完成 = `done`、回流 =
//!    done 单走 [`BoardStore::reopen_done_step_issue`] 旁路重开（状态机
//!    done 是终态，重开是流程纠错特权）。全部幂等：目标状态已满足时
//!    跳过转移**和**评论，防重启 recover 重放刷屏。
//! 4. 每次真实流转在步骤单上落一条可解析步骤行评论
//!    （[`format_step_line`]，🚩/✅/↩ 前缀）——这是「点开单子看结果」
//!    的结果载体；伞单不再收八步堆评论（读侧 [`collect_step_records`]
//!    聚合伞单 ∪ 步骤单双源，兼容老项目）。
//! 5. 步骤单计入辅助单（`is_auxiliary_child_origin` 含 `req_step`）——
//!    不计拆解预算、不进实单收口判定、不触发收口评审。
//! 6. 步骤 4/5 承担索引职责：拆解发车时把子单清单写进步骤 4 单评论，
//!    步骤 5 完成时把开发子单终态清单写进步骤 5 单评论（容器单语义，
//!    不改拆解链的 parent 归属）。

use std::collections::BTreeMap;
use std::sync::Arc;

use nemesis_board::challenge::REQ_STEP_ORIGIN_TYPE;
use nemesis_board::models::{CommentType, Issue, IssueFilter, IssueStatus, NewComment, TaskOrigin};
use nemesis_board::project_steps::{REQDEV_STEP_COUNT, StepAction, StepSpec, format_step_line};
use nemesis_board::{Actor, BoardStore};
use tracing::warn;

/// 步骤单 `origin_meta` 里的步骤号键。
const STEP_NO_META_KEY: &str = "step_no";

/// 各步骤单的固定任务说明（描述段，说明本步做什么、结果落哪里）。
fn step_issue_description(spec: &StepSpec) -> String {
    let base = match spec.no {
        1 => {
            "从项目描述与 docs/requirement.md 识别需求边界；结论写入本单评论。\
              （瞬时环节：立项即完成）"
        }
        2 => {
            "本步创建方案起草子单干活（architecture 职能），起草子单交付后方案 \
              摘要以系统评论返回本单，人工确认卡挂在本单上；打回 = 关闭当前 \
              起草子单、再建一张新起草子单（本单固定不动）。"
        }
        3 => {
            "随方案人工确认冻结验收标准；确认后的权威基准写入本单评论。\
              （瞬时环节：方案确认时完成）"
        }
        4 => "两级任务拆解规格在本步冻结；拆解发车后完成，子单清单见本单评论。",
        5 => {
            "开发子单执行容器：子单在本步内执行，清单与终态索引见本单评论；\
              全部收口后本步完成。"
        }
        6 => {
            "出包节点：执行打包脚本并核验产物声明；核验结果见本单评论，\
              失败回流步骤 5（迭代实现）。"
        }
        7 => {
            "集成验证节点：验证单以 <TEST_VERDICT> 契约回传结论；\
              PASS 后本步完成，FAIL 回流步骤 5。"
        }
        8 => {
            "验收交付：收口评审（本地自动验收）PASS 后挂人工验收卡，\
              人工验收通过才算交付；结论与本步报告见本单评论。"
        }
        _ => "流程步骤载体。",
    };
    format!(
        "# 步骤 {}/{} {}\n\n{base}\n\n\
         本单是需求开发流程的进度单（非执行任务）：流转与结果以系统评论留痕，\
         请勿手动改状态。",
        spec.no, REQDEV_STEP_COUNT, spec.name
    )
}

/// 步骤单标题（`步骤 N/8 <拍板环节名>`）。
fn step_issue_title(spec: &StepSpec) -> String {
    format!("步骤 {}/{} {}", spec.no, REQDEV_STEP_COUNT, spec.name)
}

/// 按步骤号找步骤单：`origin_meta.step_no` 匹配的 `req_step` 单
/// （8 张固定单，含步骤 2；起草子单等工单不是步骤单）。
pub(crate) fn find_step_issue(
    store: &BoardStore,
    project_id: i64,
    step_no: u8,
) -> Result<Option<Issue>, String> {
    let issues = store.list_issues(&IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    Ok(issues.into_iter().find(|i| {
        i.origin.as_ref().is_some_and(|o| {
            o.origin_type == REQ_STEP_ORIGIN_TYPE
                && o.origin_meta
                    .get(STEP_NO_META_KEY)
                    .and_then(|v| v.parse::<u8>().ok())
                    == Some(step_no)
        })
    }))
}

/// 项目立项建齐 8 张步骤单（幂等：已存在的跳过）。失败 best-effort：单张
/// 建单失败记 WARN 继续其余（sync 自愈会按需补建）。
pub(crate) fn ensure_step_issues(store: &Arc<BoardStore>, project_id: i64) {
    let system = Actor::system("board");
    for spec in nemesis_board::project_steps::REQDEV_STEPS.iter() {
        match find_step_issue(store, project_id, spec.no) {
            Ok(Some(_)) => {}
            Ok(None) => {
                let project = match store.get_project(project_id) {
                    Ok(p) => p,
                    Err(e) => {
                        warn!("[ReqDev] 项目 {project_id} 读项目失败，步骤单建齐中止：{e}");
                        return;
                    }
                };
                let umbrella = match super::draft::ensure_umbrella_issue(store, &project, &system) {
                    Ok(u) => u,
                    Err(e) => {
                        warn!("[ReqDev] 项目 {project_id} 保障伞单失败，步骤单建齐中止：{e}");
                        return;
                    }
                };
                let mut origin_meta = BTreeMap::new();
                origin_meta.insert(STEP_NO_META_KEY.to_string(), spec.no.to_string());
                let res = store.create_issue(nemesis_board::models::NewIssue {
                    title: step_issue_title(spec),
                    description: step_issue_description(spec),
                    priority: nemesis_board::models::priority::MEDIUM,
                    creator: system.clone(),
                    parent_issue_id: Some(umbrella.id),
                    project_id: Some(project_id),
                    origin: Some(TaskOrigin {
                        origin_type: REQ_STEP_ORIGIN_TYPE.to_string(),
                        origin_id: format!("project:{project_id}:step:{}", spec.no),
                        origin_meta,
                    }),
                    ..Default::default()
                });
                if let Err(e) = res {
                    warn!(
                        "[ReqDev] 项目 {project_id} 建步骤单（步骤 {}/{}）失败：{e}",
                        spec.no, REQDEV_STEP_COUNT
                    );
                }
            }
            Err(e) => warn!(
                "[ReqDev] 项目 {project_id} 查步骤单（步骤 {}/{}）失败：{e}",
                spec.no, REQDEV_STEP_COUNT
            ),
        }
    }
}

/// 步骤流转同步（[`steps::emit_trace`] 唯一调用点）。幂等语义：
/// - `Enter`：done → 旁路重开（Back 后新一轮进入）；backlog/todo/blocked →
///   正常转移 `in_progress`；已在 in_progress/in_review → 跳过（转移与
///   评论都不重复）；cancelled → 跳过并 WARN。
/// - `Complete`：非 done → 转移 `done` + 完成行评论；已 done → 跳过。
/// - `Back`：done → 旁路重开 + 回流行评论；其余状态只补回流行评论
///   （不倒转状态——目标步骤的 `Enter` 随后接手）。
pub(crate) fn sync_step_issue(
    store: &Arc<BoardStore>,
    project_id: i64,
    step_no: u8,
    action: StepAction,
    detail: &str,
) {
    let issue = match find_step_issue(store, project_id, step_no) {
        Ok(Some(i)) => i,
        Ok(None) => {
            // 步骤单缺席（老项目/建单失败）：按需自愈补建后再同步。
            ensure_step_issues(store, project_id);
            match find_step_issue(store, project_id, step_no) {
                Ok(Some(i)) => i,
                _ => {
                    warn!("[ReqDev] 项目 {project_id} 步骤 {step_no} 步骤单缺席，跳过同步");
                    return;
                }
            }
        }
        Err(e) => {
            warn!("[ReqDev] 项目 {project_id} 查步骤单（步骤 {step_no}）失败：{e}");
            return;
        }
    };
    let system = Actor::system("board");
    let line = format_step_line(step_no, action, detail);
    let transition = |to: IssueStatus| -> bool {
        match store.transition_issue(issue.id, to, &system) {
            Ok(_) => true,
            Err(e) => {
                warn!(
                    "[ReqDev] 步骤单 {}（{}）转移 {} 失败：{e}",
                    issue.number, issue.status, to
                );
                false
            }
        }
    };
    match action {
        StepAction::Enter => match issue.status {
            IssueStatus::Done => {
                // Back 后新一轮进入：旁路重开（幂等：非 done 返回 false）。
                let reason = if detail.trim().is_empty() {
                    "新一轮进入".to_string()
                } else {
                    format!("新一轮进入：{detail}")
                };
                if let Err(e) = store.reopen_done_step_issue(issue.id, &reason) {
                    warn!("[ReqDev] 步骤单 {} 重开失败：{e}", issue.number);
                }
            }
            IssueStatus::Backlog | IssueStatus::Todo | IssueStatus::Blocked => {
                if transition(IssueStatus::InProgress) {
                    write_step_comment(store, issue.id, &line, &system);
                }
            }
            IssueStatus::InProgress | IssueStatus::InReview => {}
            IssueStatus::Cancelled => {
                warn!("[ReqDev] 步骤单 {} 已取消，跳过进入同步", issue.number)
            }
        },
        StepAction::Complete => match issue.status {
            IssueStatus::Done => {}
            IssueStatus::Cancelled => {
                warn!("[ReqDev] 步骤单 {} 已取消，跳过完成同步", issue.number)
            }
            _ => {
                if transition(IssueStatus::Done) {
                    write_step_comment(store, issue.id, &line, &system);
                }
            }
        },
        StepAction::Back => {
            if issue.status == IssueStatus::Done
                && let Err(e) = store.reopen_done_step_issue(issue.id, detail.trim())
            {
                warn!("[ReqDev] 步骤单 {} 回流重开失败：{e}", issue.number);
            }
            write_step_comment(store, issue.id, &line, &system);
        }
    }
}

/// 步骤单上落一条系统评论（best-effort）。
fn write_step_comment(store: &Arc<BoardStore>, issue_id: i64, line: &str, system: &Actor) {
    if let Err(e) = store.add_comment(NewComment {
        issue_id,
        author: system.clone(),
        content: line.to_string(),
        parent_id: None,
        ctype: CommentType::System,
    }) {
        warn!("[ReqDev] 步骤单 {issue_id} 写步骤行评论失败：{e}");
    }
}

/// 业务子单清单（步骤 4/5 索引评论用）：项目内排除伞单（origin=project）与
/// 全部辅助单（步骤单/起草单/修订单/涟漪/补救等）后的单据，按编号排序。
fn list_work_subissues(store: &Arc<BoardStore>, project_id: i64) -> Vec<Issue> {
    let Ok(issues) = store.list_issues(&IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    }) else {
        return Vec::new();
    };
    let mut out: Vec<Issue> = issues
        .into_iter()
        .filter(|i| {
            let is_umbrella = i.parent_issue_id.is_none()
                && i.origin
                    .as_ref()
                    .is_some_and(|o| o.origin_type == "project");
            !is_umbrella && !nemesis_board::is_auxiliary_issue(i)
        })
        .collect();
    out.sort_by_key(|i| i.id);
    out
}

/// 步骤 4/5 索引评论：把业务子单清单（含状态）写进对应步骤单（best-effort）。
/// `heading` 说明清单视角（如「拆解子单清单」/「收口终态索引」）。
pub(crate) fn write_subissue_index(
    store: &Arc<BoardStore>,
    project_id: i64,
    step_no: u8,
    heading: &str,
) {
    let Some(issue) = find_step_issue(store, project_id, step_no).ok().flatten() else {
        return;
    };
    let subs = list_work_subissues(store, project_id);
    if subs.is_empty() {
        return;
    }
    let mut content = format!("📋 {heading}（{} 单）：\n", subs.len());
    for s in &subs {
        content.push_str(&format!("- {} 【{}】{}\n", s.number, s.status, s.title));
    }
    let system = Actor::system("board");
    write_step_comment(store, issue.id, content.trim_end(), &system);
}
