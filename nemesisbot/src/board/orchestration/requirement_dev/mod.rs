//! 需求开发流程（requirement-dev）——拍板八步开发流程对齐。
//!
//! 流程图（拍板八步表逐字对齐，见 `nemesis_board::project_steps::REQDEV_STEPS`
//! 单一真相源；phase 写入全部收口在 [`steps`]，本文件不再散落直调）：
//!
//! ```text
//! 创建项目（requirement-dev，描述+可选需求文档 docs/requirement.md）
//!   → 立项建齐 8 张固定步骤单（req_step，parent=伞单，永不重建；
//!     步骤单不干活——需要干活时由步骤单创建子 issue，结果返回步骤单）
//!   → 步骤 1/8 需求识别（瞬时：创建即识别，phase=identifying，on_created 落完成留痕）
//!   → 步骤 2/8 方案设计+方案确认：步骤 2 单创建方案起草子单 req_draft
//!     （phase=drafting）→ docs/plan.md → 结果返回步骤 2 单
//!     → 确认卡挂步骤 2 单（phase=pending_confirm，仍在步骤 2 的确认子态）
//!   → 人工确认（本轮起草子单 done，步骤 2 完成；步骤 3/8 验收设计瞬时：
//!     phase=acceptance_designing 进入即完成）
//!   ｜驳回（关本轮起草子单 → cancelled，另建新起草子单返工，不限次，
//!     仍在步骤 2）｜放弃（→ archived）
//!   → 步骤 4/8 规格冻结（phase=planning）→ 拆解发车（挂点⑥ on_plan_dispatched，
//!     拆解子单清单索引回步骤 4 单）
//!   → 步骤 5/8 迭代实现（phase=implementing；worker 子单，复用引擎；
//!     两级任务树：子任务不可再拆——本流程拆解闸机器拒绝；
//!     子单终态索引回步骤 5 单，修复单 req_fix 也挂步骤 5 单）
//!   → 全子单收口 → 步骤 6/8 验证构建（phase=packaging，出包节点，
//!     📦 结果评论回步骤 6 单）
//!     → 失败回流步骤 5（req_fix 修复单，共享 MAX_FIX_ROUNDS 封顶）
//!   → 步骤 7/8 集成验证（phase=integrating，验证单挂步骤 7 单，
//!     <TEST_VERDICT> 契约）
//!     → FAIL 回流步骤 5（同上封顶）
//!   → 步骤 8/8 验收交付+报告回写（phase=delivering；评审四分支 + auto_accept
//!     + dossier，复用引擎）→ 收口评审 PASS（双层验收，批 3：挂点⑧
//!     on_project_auto_pass 接管，人工验收卡挂步骤 8 单）
//!     → 人工验收通过（accept 臂：关步骤 8 单 + 项目 completed + 挂点⑦
//!       + 伞单完成 + summary/dossier/report）→ phase=completed
//!       ｜人工打回：rework_dev 重新开发（回步骤 5，req_fix 不限次）
//!       ｜人工打回：rework_process 重新处理（回步骤 6 重跑出包+集成验证）
//! 重启：recover 覆盖步骤 2-8 全段（起草/确认卡/步骤 3/拆解起步/出包/
//! 集成验证/交付续评/人工验收卡补挂）；人工中途收口（completed）= 流程停在
//! 当前步骤，诚实展示。
//! ```
//!
//! 【两级拆解约束】（计划 §三 定界：项目→子任务，子任务不可再拆）双闸：
//! - 提示词侧：全局拆解纪律 1「单层拆解：子任务不再嵌套拆解」
//!   （nemesis-prompts PLANNER_SYSTEM_PROMPT 全局真相源，所有流程共享，
//!   不在流程内复制文案）；
//! - 机器侧：本流程拆解闸（[`RequirementDevFlow::before_plan`]）对「子单
//!   再拆解」loud Err（嵌套计划拒绝）——planner 输出 schema 本身扁平
//!   （一层），结构性违规只剩对子单再发起拆解一条路，闸在这里封死。
//!
//! 【强闸语义】方案确认是类型语义即流程的强闸（拍板 #2：不确认不拆解，
//! 不 config 化）——项目停在 `pending_confirm` 期间，本流程对任何拆解
//! 请求返回 `PlanGate::AwaitHuman`（零副作用：拆解评论不发、运行态不登记，
//! 超时监视与拆解恢复都因此不会误接手）。放行通道 = 确认（状态 → active）：
//! 批1 形态走 `project.update status="active"`（人工可直接确认，拍板 §5.3
//! 「驳回耗尽后人工可直接确认」的同一条路）；批2 换确认卡 WSAPI 收口。
//!
//! 独立性边界：本目录只放本流程与别的流程不同的部分。相同部分（拆解/
//! 派发/执行/合并/子单评审/父单收口评审/修订单/预算/停车场/总监链/档案/
//! 审计）一律调既有引擎，不复制——独立的是编排，不是引擎。

use std::sync::Arc;

use tracing::{info, warn};

use crate::board::review::BoardReviewDeps;

use super::{PlanGate, ProjectOrchestration};

/// 步骤 8 双层验收（自动 PASS → 人工完整验收卡 + 四臂收口 + recover 补挂）。
pub(crate) mod acceptance;
pub(crate) mod draft;
pub(crate) mod integration_verify;
pub(crate) mod package;
/// 八步步骤单（每步一张 issue：立项建齐 / 流转同步 / 子单索引）。
pub(crate) mod step_issues;
/// 八步进度单一写入点（phase 写入 + 步骤单同步 + 档案 `kind="step"` 时间线事件）。
pub(crate) mod steps;

/// 需求开发流程实现（进程级单件；[`super::FLOWS`] 注册表引用）。
pub(crate) struct RequirementDevFlow;

pub(crate) static FLOW: RequirementDevFlow = RequirementDevFlow;

/// 拆解闸等待原因（waiting_human 载荷 message——「为什么等人」要能透出）。
const CONFIRM_PENDING_REASON: &str = "需求开发流程：方案确认环节未完成（项目停在 pending_confirm）——\
     请先在工作台审阅 docs/plan.md 并在方案确认卡点击确认（或放弃归档）";

impl ProjectOrchestration for RequirementDevFlow {
    fn project_type(&self) -> &'static str {
        nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV
    }

    /// ① 方案设计起草起步（批 2）：项目创建即处于 `pending_confirm`，此处
    /// 自动建伞单 + 步骤 2 单的方案起草子单（`req_draft` / `architecture`）
    /// 并推进 `phase = drafting`；幂等防重，异常记 WARN 不阻塞建项目。
    /// 步骤单先行：八步固定进度单立项建齐（8 张，含步骤 2）。
    fn on_created(&self, deps: &BoardReviewDeps, project_id: i64) {
        step_issues::ensure_step_issues(&deps.store, project_id);
        if let Err(e) = draft::start_draft_round(deps, project_id, 1, None) {
            warn!("[ReqDev] 项目 {project_id} on_created 发起方案起草失败：{e}");
        }
    }

    /// ② 拆解闸，三臂：
    /// 1. 子单再拆解 → `Err`（两级任务树机器闸：嵌套计划拒绝）；
    /// 2. 项目停在 `pending_confirm` → `AwaitHuman`（强闸：不确认不拆解）；
    /// 3. 其余状态放行（确认后的拆解/重拆走引擎既有链）。
    fn before_plan(
        &self,
        store: &Arc<nemesis_board::BoardStore>,
        issue: &nemesis_board::Issue,
    ) -> Result<PlanGate, String> {
        if issue.parent_issue_id.is_some() {
            return Err(format!(
                "两级任务树：子任务不可再拆解（issue {} 已有父单）——\
                 需求开发流程的子任务是执行终态单元，调整拆解请对父单重拆（issue.plan）",
                issue.id
            ));
        }
        let Some(project_id) = issue.project_id else {
            return Ok(PlanGate::Proceed);
        };
        let project = store.get_project(project_id)?;
        if project.status == nemesis_board::models::ProjectStatus::PendingConfirm.as_str() {
            return Ok(PlanGate::AwaitHuman {
                reason: CONFIRM_PENDING_REASON.to_string(),
            });
        }
        Ok(PlanGate::Proceed)
    }

    /// ③ 步骤 7/8 编排入口（**phase 分派**：本钩子是「任何单落定且项目资格
    /// 过闸」都会触发的重入面——出包/验证/修复单收口都会回来，phase 是唯一
    /// 可信的重入裁决）：
    /// - `Integrating`：集成验证 PASS 落定的回流重入 → 步骤 7 完成 + 进入
    ///   步骤 8（`phase = Delivering`，[`steps::complete_step7_enter_step8`]），
    ///   随后走共享收口（[`super::trigger_project_completion_with_flag`]）——
    ///   绝不重跑出包（重跑会再建验证单 = 死循环）；
    /// - 其余 phase（首次全业务子单收口 / `req_fix` 修复单收口回流——修复
    ///   路径已把 phase 退回 `Implementing`）：出包节点 → 集成验证节点；
    /// - `Packaging`（出包在途的窗口竞态）/ `Delivering`（收口在途）：
    ///   no-op 幂等挡板。
    fn on_subtasks_complete(&self, deps: &BoardReviewDeps, project_id: i64) {
        let phase = deps
            .store
            .get_project(project_id)
            .ok()
            .and_then(|p| nemesis_board::models::ProjectPhase::parse(&p.phase))
            .unwrap_or(nemesis_board::models::ProjectPhase::None);
        match phase {
            // 验证 PASS 回流：步骤 7 完成 → 步骤 8 交付收口（phase → Delivering
            // + 共享收口触发器；旗标判定/伞单豁免/审计评论全在共享实现内）。
            nemesis_board::models::ProjectPhase::Integrating => {
                steps::complete_step7_enter_step8(
                    &deps.store,
                    project_id,
                    "集成验证 PASS",
                    "收口评审与报告回写",
                );
                info!("[ReqDev] 项目 {project_id} 集成验证 PASS，进入交付收口");
                super::trigger_project_completion_with_flag(deps, project_id);
            }
            // 出包在途 / 收口在途 / 已收口：窗口竞态幂等挡板。
            nemesis_board::models::ProjectPhase::Packaging
            | nemesis_board::models::ProjectPhase::Delivering
            | nemesis_board::models::ProjectPhase::Completed => {}
            // 首次收口 / 修复回流：出包 → 集成验证（后台派生——出包命令
            // 分钟级，不在 WSAPI 消费链同步执行，见
            // [`run_package_then_verify_detached`]）。
            _ => run_package_then_verify_detached(deps, project_id),
        }
    }

    /// ④ 重启续走（批 2 + 批 3 全段：起草/确认/拆解起步 + 出包/集成验证/
    /// 交付 + 人工验收卡补挂）。
    fn recover(&self, deps: &BoardReviewDeps) {
        draft::recover_drafting_and_confirm(deps);
        package::recover_packaging(deps);
        integration_verify::recover_integration_verify(deps);
        acceptance::recover_delivery_accept(deps);
    }

    /// ⑤ 流程级触点收口（接缝 S6）：消费 `PlanConfirm`（方案确认）与
    /// `DeliveryAccept`（人工完整验收，批 3 双层验收）两类强人工闸卡。
    fn on_touchpoint_resolved(
        &self,
        deps: &BoardReviewDeps,
        project_id: i64,
        issue_id: i64,
        touchpoint_id: i64,
        kind: nemesis_board::models::TouchpointKind,
        action: &str,
        human_input: &str,
    ) {
        match kind {
            nemesis_board::models::TouchpointKind::PlanConfirm => {
                draft::handle_plan_confirm_resolved(
                    deps,
                    project_id,
                    issue_id,
                    touchpoint_id,
                    action,
                    human_input,
                );
            }
            nemesis_board::models::TouchpointKind::DeliveryAccept => {
                acceptance::handle_delivery_accept_resolved(
                    deps,
                    project_id,
                    issue_id,
                    touchpoint_id,
                    action,
                    human_input,
                );
            }
            _ => {}
        }
    }

    /// ⑥ 拆解发车落库后（`plan_effect` / `replan` 的 `confirm_plan` 成功臂）：
    /// 步骤 4（规格冻结）完成 → 进入步骤 5（迭代实现）。仅在 `phase ==
    /// Planning` 时生效（幂等：重拆/加单重入不覆盖已推进的 phase）。
    fn on_plan_dispatched(
        &self,
        store: &Arc<nemesis_board::BoardStore>,
        project_id: i64,
        sub_count: usize,
    ) {
        steps::complete_step4_enter_step5(
            store,
            project_id,
            &format!("拆解发车：{sub_count} 条子单已落库派发"),
        );
    }

    /// ⑦ 收口评审 PASS 转 completed 后：步骤 8 完成 → `phase = completed`
    /// （流程完结标记）。人工中途收口不走此挂点——phase 停在当前步骤，
    /// 前端与汇报包按「人工收口跳过」诚实展示。（批 3 起 PASS 直收路径由
    /// 挂点⑧先接管，本挂点在人工验收 accept 臂内兑现。）
    fn on_project_pass(&self, store: &Arc<nemesis_board::BoardStore>, project_id: i64) {
        steps::complete_step8_finish(store, project_id);
    }

    /// ⑧ 收口评审 PASS、转 completed **之前**的双层验收接管点（批 3）：
    /// 自动验收 PASS ≠ 项目完结——挂 `DeliveryAccept` 强人工验收卡到步骤 8
    /// 载体单，返回 true 接管（引擎跳过 completed 转移与全部收口后件，由
    /// 人工验收 accept 臂 [`acceptance::handle_delivery_accept_resolved`]
    /// 兑现收口）。载体单缺席等装配级失败返回 false 不接管（引擎默认直收
    /// 兜底 + WARN 留痕 + recover 周期对账补挂）。
    fn on_project_auto_pass(
        &self,
        deps: &BoardReviewDeps,
        project_id: i64,
        pass_note: &str,
    ) -> bool {
        acceptance::enter_delivery_accept(deps, project_id, pass_note)
    }
}

/// BUG-20261221-023：裸 std 线程内进入调用点捕获的 tokio 运行时上下文——
/// 线程体派发链（local/cluster 后端 submit）依赖 `tokio::spawn` 与
/// `Handle::current().block_on`，无运行时上下文即 panic。None = 不 enter
/// （维持旧行为）；guard 随闭包结束撤销。
fn run_in_captured_runtime(rt: Option<&tokio::runtime::Handle>, body: impl FnOnce()) {
    let _rt_ctx = rt.map(|h| h.enter());
    body();
}

/// [`run_package_then_verify`] 的派发纪律封装（BUG-20261220-015）：
/// 本钩子经 WSAPI `issue.status`/`issue.move` → `on_issue_settled` →
/// `dispatch_hook` **同步可达**——出包命令分钟级（600s×2 重试 + 修复回流
/// 多轮）同步执行会吊死消费链（tokio worker 饿死 + WSAPI 响应拖到分钟级，
/// 前端拖拽 done 冻结；BUG-20261215-024 seal 限时同因）。
/// 生产：后台线程派生（`acceptance::rework_process` 同款纪律；spawn 失败
/// 回退同步执行——宁可慢不可丢，bridges.rs 终态钩子同款）。测试构建：
/// 内联同步（hooks 契约测试同步断言出包产物/phase，tests.rs 六处）。
/// 异步重入安全：`on_subtasks_complete` 的 Packaging/Delivering no-op
/// 挡板 + `recover_packaging` 在途承接 + `has_active_fix_issue` 闸全在
/// 被调函数链内，线程化不新增竞态面。
fn run_package_then_verify_detached(deps: &BoardReviewDeps, project_id: i64) {
    #[cfg(not(test))]
    {
        let deps2 = deps.clone();
        // BUG-20261221-023：调用点捕获运行时句柄，线程体先 enter（同 cron
        // service.rs BUG-20261127-023 先例），否则派发链 tokio 调用 panic。
        let rt = tokio::runtime::Handle::try_current().ok();
        match std::thread::Builder::new()
            .name(format!("reqdev-package-{project_id}"))
            .spawn(move || {
                run_in_captured_runtime(rt.as_ref(), || run_package_then_verify(&deps2, project_id))
            }) {
            Ok(_) => return,
            Err(e) => {
                warn!("[ReqDev] 项目 {project_id} 出包后台线程 spawn 失败（{e}），回退同步执行");
            }
        }
    }
    run_package_then_verify(deps, project_id);
}

/// 出包节点 → 集成验证节点（步骤 6/8 验证构建 → 步骤 7/8 集成验证）。
fn run_package_then_verify(deps: &BoardReviewDeps, project_id: i64) {
    match package::run_package_stage(deps, project_id, None) {
        Ok(package::PackageOutcome::Succeeded(m)) => {
            let step6_note = format!("核验产物 {} 项", m.artifacts.len());
            info!("[ReqDev] 项目 {project_id} 出包成功（{step6_note}），进入集成验证");
            if let Err(e) =
                integration_verify::enter_integration_verify(deps, project_id, Some(&step6_note))
            {
                warn!("[ReqDev] 项目 {project_id} 进入集成验证失败：{e}");
            }
        }
        Ok(package::PackageOutcome::Skipped(m)) => {
            let step6_note = format!(
                "诚实跳过：{}",
                m.skip_reason
                    .as_deref()
                    .unwrap_or("无打包脚本与已知构建清单")
            );
            info!("[ReqDev] 项目 {project_id} 出包{step6_note}，进入集成验证");
            if let Err(e) =
                integration_verify::enter_integration_verify(deps, project_id, Some(&step6_note))
            {
                warn!("[ReqDev] 项目 {project_id} 进入集成验证失败：{e}");
            }
        }
        Ok(package::PackageOutcome::RoutedToFix { fix_issue, reason }) => {
            info!(
                "[ReqDev] 项目 {project_id} 出包失败已回流修复单 {}（{reason}；退回步骤 5 迭代实现，等待修复后复跑）",
                fix_issue.number
            );
        }
        Ok(package::PackageOutcome::ExhaustedHuman { reason }) => {
            warn!("[ReqDev] 项目 {project_id} 出包修复轮数耗尽，停车转人工：{reason}");
        }
        Err(e) => warn!("[ReqDev] 项目 {project_id} 出包节点执行失败：{e}"),
    }
}

#[cfg(test)]
mod tests;
