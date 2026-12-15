//! 需求开发（`requirement-dev`）拍板八步单一真相源。
//!
//! 定义拍板八步表（编号 1..=8 + 拍板原文环节名 + 对应 `ProjectPhase` +
//! 是否瞬时环节），以及伞单步骤评论 / 档案时间线事件 / 项目汇报包与
//! 收口总结共用的格式化、解析与表格渲染函数。
//!
//! 写侧（`nemesisbot::board::orchestration::requirement_dev::steps`）与
//! 读侧（`wrapup`、`parent_project::build_summary_facts`）共享同一套
//! 常量与行格式，禁止各处手拼环节名或编号。

use std::fmt::Write as _;

use crate::models::{CommentType, IssueFilter, ProjectPhase, ProjectStatus};
use crate::store::BoardStore;

/// 拍板八步总步数（固定 8 步，不允许省略瞬时环节）。
pub const REQDEV_STEP_COUNT: u8 = 8;

/// 单个步骤的拍板元信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepSpec {
    /// 1-based 步骤编号（1..=8）。
    pub no: u8,
    /// 拍板环节名（逐字对齐计划 §二，不得按实现重命名）。
    pub name: &'static str,
    /// 进入本步骤时写入 `project.phase` 的主枚举值。
    pub entry_phase: ProjectPhase,
    /// 是否瞬时环节（一期进入即完成，但仍必须落 phase 与步骤留痕，
    /// 后续可在原位补全实际工作而不改变流程骨架）。
    pub instant: bool,
}

/// 需求开发拍板八步表（唯一真相源，环节名与编号逐字对齐原计划 §二）。
pub const REQDEV_STEPS: [StepSpec; REQDEV_STEP_COUNT as usize] = [
    StepSpec {
        no: 1,
        name: "需求识别",
        entry_phase: ProjectPhase::Identifying,
        instant: true,
    },
    StepSpec {
        no: 2,
        name: "方案设计+方案确认",
        entry_phase: ProjectPhase::Drafting,
        instant: false,
    },
    StepSpec {
        no: 3,
        name: "验收设计",
        entry_phase: ProjectPhase::AcceptanceDesigning,
        instant: true,
    },
    StepSpec {
        no: 4,
        name: "规格冻结",
        entry_phase: ProjectPhase::Planning,
        instant: false,
    },
    StepSpec {
        no: 5,
        name: "迭代实现",
        entry_phase: ProjectPhase::Implementing,
        instant: false,
    },
    StepSpec {
        no: 6,
        name: "验证构建",
        entry_phase: ProjectPhase::Packaging,
        instant: false,
    },
    StepSpec {
        no: 7,
        name: "集成验证",
        entry_phase: ProjectPhase::Integrating,
        instant: false,
    },
    StepSpec {
        no: 8,
        name: "验收交付+报告回写",
        entry_phase: ProjectPhase::Delivering,
        instant: false,
    },
];

/// 按 1-based 编号查步骤元信息。
pub fn step_spec(no: u8) -> Option<&'static StepSpec> {
    if (1..=REQDEV_STEP_COUNT).contains(&no) {
        Some(&REQDEV_STEPS[(no - 1) as usize])
    } else {
        None
    }
}

/// 按 1-based 编号查拍板环节名。
pub fn step_name(no: u8) -> Option<&'static str> {
    step_spec(no).map(|s| s.name)
}

/// 步骤留痕动作类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepAction {
    /// 进入本步骤。
    Enter,
    /// 完成本步骤。
    Complete,
    /// 本步骤未通过，回流到前序步骤。
    Back,
}

impl StepAction {
    pub fn icon(self) -> &'static str {
        match self {
            StepAction::Enter => "🚩",
            StepAction::Complete => "✅",
            StepAction::Back => "↩",
        }
    }

    pub fn verb(self) -> &'static str {
        match self {
            StepAction::Enter => "进入",
            StepAction::Complete => "完成",
            StepAction::Back => "回流",
        }
    }

    pub fn parse_verb(s: &str) -> Option<Self> {
        match s {
            "进入" => Some(StepAction::Enter),
            "完成" => Some(StepAction::Complete),
            "回流" => Some(StepAction::Back),
            _ => None,
        }
    }
}

/// 格式化伞单系统评论单行（带图标 + `步骤 N/8 <拍板名>：<动作>[——<说明>]`）。
///
/// 写侧合成多行步骤评论时，逐行拼装再以 `\n` 连接，保证读侧
/// [`parse_step_line`] 逐行精确回读。
pub fn format_step_line(step_no: u8, action: StepAction, detail: &str) -> String {
    let name = step_name(step_no).unwrap_or("未知步骤");
    let detail = detail.trim();
    if detail.is_empty() {
        format!(
            "{} 步骤 {step_no}/{REQDEV_STEP_COUNT} {name}：{}",
            action.icon(),
            action.verb()
        )
    } else {
        format!(
            "{} 步骤 {step_no}/{REQDEV_STEP_COUNT} {name}：{}——{detail}",
            action.icon(),
            action.verb()
        )
    }
}

/// 格式化项目档案 `timeline.jsonl` 的 `kind="step"` 事件摘要（无 emoji，
/// 便于机器检视与 `timeline.md` 展示）。
pub fn format_step_timeline_summary(step_no: u8, action: StepAction, detail: &str) -> String {
    let name = step_name(step_no).unwrap_or("未知步骤");
    let detail = detail.trim();
    if detail.is_empty() {
        format!(
            "步骤 {step_no}/{REQDEV_STEP_COUNT} {name}：{}",
            action.verb()
        )
    } else {
        format!(
            "步骤 {step_no}/{REQDEV_STEP_COUNT} {name}：{}——{detail}",
            action.verb()
        )
    }
}

/// 解析出的单条步骤留痕。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedStepLine {
    pub step_no: u8,
    pub action: StepAction,
    pub detail: String,
}

/// 从评论行或时间线摘要行中解析步骤留痕。
///
/// 接受带前缀图标（`🚩`/`✅`/`↩`）或不带图标的行；要求形如
/// `步骤 N/8 <名>：<进入|完成|回流>[——<说明>]` 且 `N` 在 `1..=8`。
pub fn parse_step_line(line: &str) -> Option<ParsedStepLine> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("🚩")
        .or_else(|| trimmed.strip_prefix("✅"))
        .or_else(|| trimmed.strip_prefix("↩"))
        .unwrap_or(trimmed)
        .trim_start();
    let rest = rest.strip_prefix("步骤 ")?;
    let (num_part, after_num) = rest.split_once('/')?;
    let step_no: u8 = num_part.parse().ok()?;
    if !(1..=REQDEV_STEP_COUNT).contains(&step_no) {
        return None;
    }
    let expected_total = format!("{REQDEV_STEP_COUNT} ");
    let after_total = after_num.strip_prefix(&expected_total)?;
    let (_name, after_colon) = after_total.split_once('：')?;
    let (verb, detail) = match after_colon.split_once("——") {
        Some((v, d)) => (v.trim(), d.trim()),
        None => (after_colon.trim(), ""),
    };
    let action = StepAction::parse_verb(verb)?;
    Some(ParsedStepLine {
        step_no,
        action,
        detail: detail.to_string(),
    })
}

/// 聚合后的单个步骤执行记录行（供项目汇报包与收口总结渲染）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRecordRow {
    pub step_no: u8,
    pub name: &'static str,
    pub entered_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub back_count: usize,
    pub note: String,
}

/// 步骤留痕源评论行收集（时间线聚合单一入口）：伞单（历史项目留痕载体）
/// ∪ 步骤单（`req_step`，当前留痕载体）∪ 方案起草单（`req_draft`，步骤 2
/// 载体）三源的系统评论行合并，按时间升序稳定排序。查不到任何源 = 空表
/// （诚实返回，永不报错阻断）。
fn gather_step_comment_lines(store: &BoardStore, project_id: i64) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = Vec::new();
    let Ok(issues) = store.list_issues(&IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    }) else {
        return out;
    };
    let source_ids: Vec<i64> = issues
        .iter()
        .filter(|i| {
            let is_umbrella = i.parent_issue_id.is_none()
                && i.origin
                    .as_ref()
                    .is_some_and(|o| o.origin_type == "project");
            let is_step_or_draft = i.origin.as_ref().is_some_and(|o| {
                o.origin_type == crate::challenge::REQ_STEP_ORIGIN_TYPE
                    || o.origin_type == crate::challenge::REQ_DRAFT_ORIGIN_TYPE
            });
            is_umbrella || is_step_or_draft
        })
        .map(|i| i.id)
        .collect();
    for id in source_ids {
        if let Ok(comments) = store.list_comments(id) {
            for c in comments.iter().filter(|c| c.ctype == CommentType::System) {
                for line in c.content.lines() {
                    out.push((c.created_at, line.to_string()));
                }
            }
        }
    }
    out.sort_by_key(|(at, _)| *at);
    out
}

/// 从项目伞单系统评论聚合八步执行记录（恒返回 8 行，按 1..=8 排序）。
///
/// 纯 store 只读聚合，与 `wrapup` 同口径——源收集失败时
/// 返回 8 行空留痕（诚实展示，永不报错阻断汇报包/总结渲染）。
pub fn collect_step_records(store: &BoardStore, project_id: i64) -> Vec<StepRecordRow> {
    let mut rows: Vec<StepRecordRow> = REQDEV_STEPS
        .iter()
        .map(|s| StepRecordRow {
            step_no: s.no,
            name: s.name,
            entered_at: None,
            completed_at: None,
            back_count: 0,
            note: String::new(),
        })
        .collect();

    for (created_at, line) in gather_step_comment_lines(store, project_id) {
        let Some(parsed) = parse_step_line(&line) else {
            continue;
        };
        let row = &mut rows[(parsed.step_no - 1) as usize];
        match parsed.action {
            StepAction::Enter => {
                if row.entered_at.is_none() {
                    row.entered_at = Some(created_at);
                }
                if !parsed.detail.is_empty() && row.completed_at.is_none() {
                    row.note = parsed.detail;
                }
            }
            StepAction::Complete => {
                if row.entered_at.is_none() {
                    row.entered_at = Some(created_at);
                }
                row.completed_at = Some(created_at);
                if !parsed.detail.is_empty() {
                    row.note = parsed.detail;
                }
            }
            StepAction::Back => {
                row.back_count += 1;
                if !parsed.detail.is_empty() && row.completed_at.is_none() {
                    row.note = parsed.detail;
                }
            }
        }
    }
    rows
}

fn fmt_step_ts(ts: Option<i64>) -> String {
    let Some(secs) = ts else {
        return "—".to_string();
    };
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| secs.to_string())
}

/// 将八步执行记录渲染为 Markdown 表格（供 `wrapup` 汇报包第七节与
/// `build_summary_facts` 共用）。
pub fn render_step_records_markdown(
    rows: &[StepRecordRow],
    current_phase: &str,
    project_status: &str,
) -> String {
    let manual_cut = project_status == ProjectStatus::Completed.as_str()
        && current_phase != ProjectPhase::Completed.as_str();
    let stopped_step = ProjectPhase::parse(current_phase).and_then(|p| p.step_no());

    let mut out = String::new();
    let _ = writeln!(out, "| 步骤 | 环节 | 首次进入 | 完成 | 备注 |");
    let _ = writeln!(out, "|---|---|---|---|---|");
    for r in rows {
        let mut note = if !r.note.is_empty() {
            r.note.clone()
        } else if r.entered_at.is_none() && r.completed_at.is_none() {
            if manual_cut && stopped_step.is_some_and(|s| r.step_no > s) {
                "（人工收口跳过）".to_string()
            } else {
                "（无留痕）".to_string()
            }
        } else {
            String::new()
        };
        if r.back_count > 0 {
            if note.is_empty() {
                note = format!("回流 {} 次", r.back_count);
            } else {
                note.push_str(&format!("（回流 {} 次）", r.back_count));
            }
        }
        let _ = writeln!(
            out,
            "| 步骤 {}/{REQDEV_STEP_COUNT} | {} | {} | {} | {} |",
            r.step_no,
            nemesis_utils::sanitize::md_table_cell(r.name),
            fmt_step_ts(r.entered_at),
            fmt_step_ts(r.completed_at),
            nemesis_utils::sanitize::md_table_cell(&note),
        );
    }
    out
}

#[cfg(test)]
mod tests;
