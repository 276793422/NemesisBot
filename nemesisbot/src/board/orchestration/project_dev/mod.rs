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

    /// ③ 委托共享项目收口旗标触发器（`orchestration::trigger_project_completion_with_flag`，
    /// 与 `requirement-dev` 共用同一份三态旗标读取 + 限频提示评论实现，行为零变化）。
    fn on_subtasks_complete(&self, deps: &BoardReviewDeps, project_id: i64) {
        super::trigger_project_completion_with_flag(deps, project_id);
    }

    /// ④ 无动作：评审重放 / 拆解恢复 / 父单对账三段引擎 sweep 已覆盖本流程
    /// 全部在途态（流程无私有在途态——规则 2 的「无动作」表态）。
    fn recover(&self, _deps: &BoardReviewDeps) {}

    /// ⑤ 无动作：项目开发流程的 spec / prototype / criteria 触点由引擎既有的
    /// S1 / S4 / prototype_resume 链路承接，无流程私有触点。
    fn on_touchpoint_resolved(
        &self,
        _deps: &BoardReviewDeps,
        _project_id: i64,
        _issue_id: i64,
        _touchpoint_id: i64,
        _kind: nemesis_board::models::TouchpointKind,
        _action: &str,
        _human_input: &str,
    ) {
    }

    /// ⑥ 无动作：项目开发流程无 `phase` 字段，拆解发车后维持空串。
    fn on_plan_dispatched(
        &self,
        _store: &Arc<nemesis_board::BoardStore>,
        _project_id: i64,
        _sub_count: usize,
    ) {
    }

    /// ⑦ 无动作：项目开发流程无 `phase` 字段，PASS 收口由引擎改状态即可。
    fn on_project_pass(&self, _store: &Arc<nemesis_board::BoardStore>, _project_id: i64) {}

    /// ⑧ 不接管（恒 `false`）：项目开发流程无双层验收环节——自动验收 PASS
    /// 直接走引擎默认收口（人工验收属 requirement-dev 步骤 8 的拍板环节）。
    fn on_project_auto_pass(
        &self,
        _deps: &BoardReviewDeps,
        _project_id: i64,
        _pass_note: &str,
    ) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;
