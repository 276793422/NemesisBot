//! 项目开发流程（project-dev）——引擎默认行为本身。
//!
//! 流程图（读一个流程 = 开一个目录；引擎函数 = 现有入口零改动）：
//!
//! ```text
//! 创建项目 ─(可选 auto_start：web project.create → spawn_project_auto_start)→ 伞单
//!   → 拆解 execute_plan_chain（规格闸）→ 子单派发/执行 → 子单评审
//!   → 父单收口评审（PARENT_REVIEW_HOOK）→ 项目实单全落定
//!   → ③ on_subtasks_complete：旗标开 → 项目收口评审；关 → 提示评论
//!   → 验收 PASS：项目 completed + 总结/档案/报告（apply_project_review_outcome，引擎）
//!   → 人工收口：总结（PROJECT_SUMMARY_HOOK，引擎）
//! 重启：评审重放 / 拆解恢复 / 父单对账（引擎 sweep）→ ④ recover（本流程无动作）
//! ```
//!
//! 独立性边界：本目录只放本流程与别的流程不同的部分。相同部分（拆解/派发/
//! 执行/合并/子单评审/父单收口评审/修订单/预算/停车场/总监链/档案/审计）一律
//! 调既有引擎，不复制。**独立的是编排，不是引擎。** 本流程很薄是正常的——
//! 它就是引擎默认行为本身，四个挂点里只有「全部实单落定」一个有真身子。

use std::sync::Arc;

use crate::board::review::BoardReviewDeps;

use super::{PlanGate, ProjectOrchestration};

/// 项目开发流程实现（进程级单件；[`super::FLOWS`] 注册表引用）。
pub(crate) struct ProjectDevFlow;

pub(crate) static FLOW: ProjectDevFlow = ProjectDevFlow;

impl ProjectOrchestration for ProjectDevFlow {
    fn project_type(&self) -> &'static str {
        nemesis_board::PROJECT_TYPE_PROJECT_DEV
    }

    /// ① 无动作：自动开工仍在 web（原样）——本流程创建即就绪，无初始环节
    /// 要置（接缝 S5 槽空 no-op 语义下的「现行为=不做事」表态）。
    fn on_created(&self, _deps: &BoardReviewDeps, _project_id: i64) {}

    /// ② 恒放行：项目开发流程对拆解无环节前置（封存闸/规格闸在流程闸之后
    /// 照常执行）。
    fn before_plan(
        &self,
        _store: &Arc<nemesis_board::BoardStore>,
        _issue: &nemesis_board::Issue,
    ) -> Result<PlanGate, String> {
        Ok(PlanGate::Proceed)
    }

    /// ③ 现行为迁入（post_agent.rs 项目收口钩子闭包体逐字搬迁，2026-12-11
    /// 编排框架批1；只把捕获变量 proj_home/proj_deps 换成参数 deps.home/deps
    /// ——二者本就同源）：旗标 `board.review.auto_close_project` 每次现读。
    /// 开 → 发起项目收口评审；关（缺省 opt-in）→ 限频提示评论（marker 幂等，
    /// 同项目一次）指路补救入口；读失败 → fail-closed 转人工（warn 不炸）。
    fn on_subtasks_complete(&self, deps: &BoardReviewDeps, project_id: i64) {
        let flags = nemesis_config::load_config(&deps.home.join("config.json"))
            .map(|c| c.board.unwrap_or_default());
        match flags {
            Ok(f) if f.auto_review && f.review.auto_close_project => {
                crate::board::review::spawn_project_review(deps.clone(), project_id);
            }
            // 修复3（四场景真机发现#6）：资格满足但旗标关（缺省
            // opt-in）= 静默 no-op 的显著化——落限频系统评论
            //（marker 幂等，同项目一次）指路补救入口；旗标现读
            // 语义不变（用户开启后下次触发即发车）。
            Ok(_) => {
                let store = &deps.store;
                // 评论载体：伞单（origin_type=project 容器单）
                // 优先，无伞单落首个顶层父单（资格满足保证非空）。
                let tops = store.list_issues(&nemesis_board::models::IssueFilter {
                    project_id: Some(project_id),
                    ..Default::default()
                });
                let Ok(tops) = tops else {
                    return;
                };
                let tops: Vec<_> = tops
                    .into_iter()
                    .filter(|i| i.parent_issue_id.is_none())
                    .collect();
                let Some(target) = tops
                    .iter()
                    .find(|i| {
                        i.origin
                            .as_ref()
                            .is_some_and(|o| o.origin_type == "project")
                    })
                    .or_else(|| tops.first())
                else {
                    return;
                };
                const FLAG_HINT_MARKER: &str = "auto_close_project 未开启";
                let already = store
                    .list_comments(target.id)
                    .map(|cs| cs.iter().any(|c| c.content.contains(FLAG_HINT_MARKER)))
                    .unwrap_or(true); // 读失败 = 视为已提示（限频优先）
                if already {
                    return;
                }
                if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                    issue_id: target.id,
                    author: nemesis_board::Actor::system("board"),
                    content: format!(
                        "ℹ [{FLAG_HINT_MARKER}] 全部实单已完成，项目自动收口未发车——\
                         开启 config.json `board.review.auto_close_project` 后下次触发即发车，\
                         或 `review.retrigger {{\"project_id\":{project_id}}}` 手动触发。"
                    ),
                    parent_id: None,
                    ctype: nemesis_board::models::CommentType::System,
                }) {
                    tracing::warn!(
                        "[Gateway] 项目 {project_id} 收口旗标提示评论落库失败（不影响流程）：{ce}"
                    );
                }
            }
            Err(e) => {
                tracing::warn!(
                    "[Gateway] 项目 {project_id} 收口旗标读取失败（fail-closed 转人工）：{e}"
                );
            }
        }
    }

    /// ④ 无动作：评审重放 / 拆解恢复 / 父单对账三段引擎 sweep 已覆盖本流程
    /// 全部在途态（流程无私有在途态——规则 2 的「无动作」表态）。
    fn recover(&self, _deps: &BoardReviewDeps) {}
}

#[cfg(test)]
mod tests;
