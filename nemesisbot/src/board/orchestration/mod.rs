//! 项目编排框架（编排框架批1 2026-12-11）：一个项目类型 = 一个流程 = 一个
//! 实现 + 一个目录。流程目录只放本流程与别的流程不同的部分；相同部分（拆解/
//! 派发/执行/合并/子单评审/父单收口评审/修订单/预算/停车场/总监链/档案/审计）
//! 一律调既有引擎，不复制——独立的是编排，不是引擎。
//!
//! 【命名边界】本模块与两个既有名字不是一回事：
//! - `post_agent.rs` 的 `board_orchestration_authority` / `board_hook_is_authority`
//!   （钩子家族的集群权威闸：standalone / coordinator / master 才跑，worker 不
//!   跑）——权威闸留在接线层，流程不知道集群的存在，本框架不改名不接管它们；
//! - `crate::flow::flow_engine`（连接器域按单声明式剧本执行器）——那是「单据
//!   内执行步骤」，这里是「项目级编排」。
//!
//! 【挂点契约】全部同步签名——挂点内只做「读库态 + 发起动作」，耗时动作内部
//! spawn（与既有闭包 / spawn_* 引擎入口同形态），不在引擎路径上引入新 await
//! 点。无默认方法：每加一个挂点，所有流程编译期被迫表态。五条规则（新增层
//! 安然返回 + 正确收口）：
//! 1. 同步即返：挂点不 await LLM、不阻塞调用方；耗时动作 = 内部 spawn。
//! 2. 派生必登记：挂点发起的每个在途动作必须「有人接」（重启有人重放 / 急停
//!    有人停车接力 / 卡住有人周期对账 / 有重触发入口）；流程私有的在途态由
//!    挂点④ `recover` 承接重启续走。
//! 3. 幂等可重入：同一挂点可能被重复触发（重放、周期 sweep、多次落定）——
//!    按库态裁决，不靠内存标记。
//! 4. 失败不吞：Err/WARN + 库态留痕（系统评论），不静默；② `Err` 透传，
//!    分派点失败统一 error 日志。
//! 5. panic 不外溢：`dispatch_hook` 统一 `catch_unwind`（工具 dispatch 隔离
//!    同款先例）；panic=abort 形态（iotsmall）接不住 = 与现状一致。诚实边界：
//!    规则 5 保进程不保推进——panic 后该次动作不发生，推进靠规则 3 的重入
//!   （周期对账 / 人工 `review.retrigger`）。
//!
//! 【挂点接线表】（触发点 = 引擎里真实存在的那一行）：
//!
//! | # | 挂点 | 触发点 | 传输 |
//! |---|------|--------|------|
//! | ① | `on_created` | web `project.create` 响应体 `out` 组装完、`auto_start` 分支之前 | 接缝 S5（web→bot，`effect_seams`；**槽空 = no-op**，项目创建不能依赖 bot 装配） |
//! | ② | `before_plan` | `board::plan_effect::execute_plan_chain` 头部、端点封存闸之前 | bot 内直调（`plan_admission`） |
//! | ③ | `on_subtasks_complete` | 既有槽 `set_project_review_hook`（全实单落定 + 收口资格判定之后） | 既有槽，web 不动 |
//! | ④ | `recover` | 启动 sweep 尾部：父单对账之后、周期对账 spawn 之前 | bot 内直调 |
//! | ⑤ | `on_touchpoint_resolved` | web `touchpoints` 收口漏斗（如 `PlanConfirm` 确认/驳回/放弃） | 接缝 S6（web→bot，`effect_seams`） |
//! | ⑥ | `on_plan_dispatched` | `plan_effect` / `replan` 拆解发车 `confirm_plan` 成功后 | bot 内直调（`dispatch_hook`） |
//! | ⑦ | `on_project_pass` | `parent_project::apply_project_review_outcome` PASS 转 `completed` 成功后 | bot 内直调（`dispatch_hook`） |
//! | ⑧ | `on_project_auto_pass` | 同上 PASS 臂、转 `completed` **之前**（双层验收接管点） | bot 内直调（`dispatch_hook_taking_over`） |
//!
//! ② 在封存闸之前的原因：流程闸（项目环节没到）先于一切副作用——封存闸会
//! 写中断档案、规格闸会挂卡/蒸馏，环节没到就都不该发生。等人时返回
//! `{"status":"waiting_human","phase":"flow-gate","message":<原因>}`：拆解评论
//! 不发、运行态不登记（超时监视与拆解恢复都因此不会误接手）。散单（无项目
//! 归属）不调流程。③ 流程接管这个点的反应——实现必须自己把「进收口评审」
//! 调出去，漏调 = 该流程测试里「项目永不收口」（显性失败）。人工收口
//!（project.update → completed → PROJECT_SUMMARY_HOOK）不走流程（对所有流程
//! 相同，保持引擎接线原样）。
//!
//! 【加流程】（§5.1）= nemesis-board `PROJECT_TYPES` 扩值 → 新建
//! `orchestration/<flow>/`（mod.rs 四挂点实现 + 流程图文档头 + tests.rs）→
//! 注册表 [`FLOWS`] 加一行 → 漂移锁自动变绿。既有流程零改动。
//!
//! 【裁剪】（§3.9）默认流程（项目开发）常驻、不设开关——它是未知类型的回落
//! 目标，裁掉就没有流程可用。其余流程各一个 cargo feature 罩三处（流程目录 /
//! 注册表行 / `PROJECT_TYPES` 里的值——nemesisbot feature 双层转发进
//! nemesis-board，scanner 同款形态），开关登记进 scripts/customize/features.toml
//! （menuconfig 单一真相源）。已知边界：裁掉的构建形态下，库里该类型存量项目
//! 按默认流程处理（与未知类型宽容口径一致），只在换构建形态时出现。

use std::sync::Arc;

use super::review::BoardReviewDeps;

/// 拆解闸裁决（镜像规格闸 SpecGateAction 的等人臂形态）：「为什么等人」要能
/// 透出到响应和日志，不是布尔。`Debug` = 流程直测断言失败现场可打印。
#[derive(Debug)]
pub(crate) enum PlanGate {
    /// 照常进拆解链。
    Proceed,
    /// 提前返回 waiting_human，零副作用（不发拆解评论、不登记运行态——
    /// 超时监视与拆解恢复都因此不会误接手）。
    // 生产构造点：requirement_dev 拆解闸（方案确认环节，feature
    // requirement-dev 开启时）——requirement-dev 是首个带环节闸的流程。
    // feature 关闭的构建形态仍无构造点，dead_code 豁免保留；消费臂
    //（plan_admission → waiting_human 载荷）已接线，端到端覆盖见
    // plan_effect/tests.rs「项目编排拆解闸端到端」三测（cfg(test) 线程
    // 局部注入通道）。
    #[allow(dead_code)]
    AwaitHuman { reason: String },
}

/// 项目编排：一个项目类型 = 一个流程 = 一个实现 + 一个目录。
/// 全部同步签名——挂点内只做「读库态 + 发起动作」，耗时动作内部 spawn
///（与现有闭包 / spawn_* 引擎入口同形态），不在引擎路径上引入新 await 点。
/// 无默认方法：每加一个挂点，所有流程编译期被迫表态（「这里我做什么 /
/// 无动作」必须写明，现行为不许住进框架文件）。
pub(crate) trait ProjectOrchestration: Send + Sync {
    /// 本流程对应的项目类型值（nemesis_board::PROJECT_TYPES 成员）。
    // 生产消费点：漂移锁测试断言自报家门（tests.rs registry_bidirectional_lock）
    // + 未来诊断/多流程分派调试；lib 构建暂无运行期消费，定向豁免。
    #[allow(dead_code)]
    fn project_type(&self) -> &'static str;

    /// ① 项目创建后：落库 + 脚手架完成之后、自动开工之前。流程先把项目置入
    /// 自己的初始环节，自动开工发起的拆解链才会在挂点②看到正确的环节态。
    fn on_created(&self, deps: &BoardReviewDeps, project_id: i64);

    /// ② 拆解闸：这张单现在能不能进拆解链。触发点在封存闸之前（流程闸先于
    /// 一切副作用）。返回 Err 透传（诚实失败不静默放行）。
    fn before_plan(
        &self,
        store: &Arc<nemesis_board::BoardStore>,
        issue: &nemesis_board::Issue,
    ) -> Result<PlanGate, String>;

    /// ③ 项目全部实单落定、通过收口资格判定之后。流程接管这个点的反应——
    /// 实现必须自己把「进收口评审」调出去，漏调 = 项目永不收口。
    fn on_subtasks_complete(&self, deps: &BoardReviewDeps, project_id: i64);

    /// ④ 重启续走：启动 sweep 尾部（评审重放 → 拆解恢复 → 父单对账之后）。
    /// 流程私有的在途态在这里兑现「重启后有人接」（规则 2）。
    fn recover(&self, deps: &BoardReviewDeps);

    /// ⑤ 流程级触点收口（接缝 S6，web→bot）：触点落账（confirm / reject /
    /// cancel）后交流程状态机继续推进（如 `PlanConfirm` 确认→冻结 AC +
    /// pending_confirm→active + 发拆解链；驳回→按预算重起草或超限留痕；
    /// 取消→归档）。同步即返，耗时动作内部 spawn。
    #[allow(clippy::too_many_arguments)]
    fn on_touchpoint_resolved(
        &self,
        deps: &BoardReviewDeps,
        project_id: i64,
        issue_id: i64,
        touchpoint_id: i64,
        kind: nemesis_board::models::TouchpointKind,
        action: &str,
        human_input: &str,
    );

    /// ⑥ 拆解发车落库后：子单已落库并开始派发（如 `requirement-dev` 推进
    /// 步骤 4 规格冻结完成 → 步骤 5 迭代实现进入）。同步幂等，只读/写库态。
    fn on_plan_dispatched(
        &self,
        store: &Arc<nemesis_board::BoardStore>,
        project_id: i64,
        sub_count: usize,
    );

    /// ⑦ 项目收口评审 PASS 并已转 `completed` 后（如 `requirement-dev` 落
    /// 步骤 8 完成留痕并置 `phase = completed`）。人工中途收口不走此挂点。
    fn on_project_pass(&self, store: &Arc<nemesis_board::BoardStore>, project_id: i64);

    /// ⑧ 自动验收 PASS 接管点（requirement-dev 批 3 双层验收）：收口评审
    /// PASS、引擎准备直接转 `completed` **之前**询问流程是否接管。返回
    /// `true` = 流程接管：引擎跳过 completed 转移与全部收口后件（伞单自动
    /// 完成 / summary / dossier / report），项目停在当前状态等人——收口
    /// 后件由流程在人工最终验收通过后自行兑现（如 requirement-dev 挂
    /// `DeliveryAccept` 强人工验收卡）。返回 `false` = 不接管，引擎默认
    /// 直收。`pass_note` = 自动验收 PASS 原因渲染文本（挂卡透出给人工）。
    /// panic 由 [`dispatch_hook_taking_over`] 隔离：panic = 不接管 = 引擎
    /// 默认直收，收口不被流程故障卡死。
    fn on_project_auto_pass(
        &self,
        deps: &BoardReviewDeps,
        project_id: i64,
        pass_note: &str,
    ) -> bool;
}

/// 流程表：进程级常量（编译期内置，不做运行时注册）。加流程 = 加一行。
/// 编译裁剪形态（requirement-dev feature）两形态声明——值域与 nemesis-board
/// `PROJECT_TYPES` 由漂移锁测试双向钉住（tests.rs registry_bidirectional_lock，
/// 两形态各自自洽）。
#[cfg(feature = "requirement-dev")]
pub(crate) static FLOWS: &[(&str, &dyn ProjectOrchestration)] = &[
    (nemesis_board::PROJECT_TYPE_PROJECT_DEV, &project_dev::FLOW),
    (
        nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        &requirement_dev::FLOW,
    ),
];
#[cfg(not(feature = "requirement-dev"))]
pub(crate) static FLOWS: &[(&str, &dyn ProjectOrchestration)] =
    &[(nemesis_board::PROJECT_TYPE_PROJECT_DEV, &project_dev::FLOW)];

/// 分派台：项目类型 → 流程。未知/空值宽容落项目开发——与 store 读路径同
/// 口径（nemesis-board store v30 列读路径：NULL/未知值读出来就是 project-dev），
/// 这里只是纵深防御。
pub(crate) fn orchestration_for(project_type: &str) -> &'static dyn ProjectOrchestration {
    FLOWS
        .iter()
        .find(|(t, _)| *t == project_type)
        .map(|(_, f)| *f)
        .unwrap_or(&project_dev::FLOW)
}

/// 按项目取流程（项目行读不到 → 项目开发 = 现行为；与 store 读宽容同口径）。
pub(crate) fn flow_for_project(
    store: &Arc<nemesis_board::BoardStore>,
    project_id: i64,
) -> &'static dyn ProjectOrchestration {
    match store.get_project(project_id) {
        Ok(p) => orchestration_for(&p.project_type),
        Err(_) => orchestration_for(nemesis_board::PROJECT_TYPE_PROJECT_DEV),
    }
}

/// 按单据取流程（散单 = 无项目归属 → None，调用方零编排）。
pub(crate) fn flow_for_issue(
    store: &Arc<nemesis_board::BoardStore>,
    issue: &nemesis_board::Issue,
) -> Option<&'static dyn ProjectOrchestration> {
    Some(flow_for_project(store, issue.project_id?))
}

/// 拆解闸统一出口（execute_plan_chain 头部唯一调用点）：
/// `Ok(None)` = 照常拆解；`Ok(Some(payload))` = 提前返回的 waiting_human 载荷
///（拆解评论不发、运行态不登记）；`Err` 透传。散单（无项目归属）不调流程。
pub(crate) fn plan_admission(
    store: &Arc<nemesis_board::BoardStore>,
    issue: &nemesis_board::Issue,
) -> Result<Option<serde_json::Value>, String> {
    // 【仅测试】线程局部流程覆盖（计划 §七 注入通道）：先于归属解析生效
    //（散单 None 臂也一并覆盖），端到端测试不必动进程级 FLOWS 注册表；
    // 并行测试各在独立线程互不可见。生产构建无此分支、无此槽。
    #[cfg(test)]
    if let Some(flow) = TEST_FLOW_OVERRIDE.with(|c| *c.borrow()) {
        return gate_payload(flow.before_plan(store, issue)?);
    }
    let Some(flow) = flow_for_issue(store, issue) else {
        return Ok(None);
    };
    gate_payload(flow.before_plan(store, issue)?)
}

/// 闸裁决 → 统一出口载荷（waiting_human 形态契约：phase=flow-gate，
/// message 透出「为什么等人」）。
fn gate_payload(gate: PlanGate) -> Result<Option<serde_json::Value>, String> {
    match gate {
        PlanGate::Proceed => Ok(None),
        PlanGate::AwaitHuman { reason } => Ok(Some(serde_json::json!({
            "status": "waiting_human",
            "phase": "flow-gate",
            "message": reason,
        }))),
    }
}

// ===========================================================================
// 【仅测试】流程注入通道（cfg(test)）：线程局部覆盖 + RAII 自动清除。
// 消费方 = plan_effect/tests.rs「项目编排拆解闸端到端」三测（计划 §七）。
// ===========================================================================

#[cfg(test)]
thread_local! {
    /// 当前线程的流程覆盖（None = 走正常归属解析）。
    static TEST_FLOW_OVERRIDE: core::cell::RefCell<Option<&'static dyn ProjectOrchestration>> =
        const { core::cell::RefCell::new(None) };
}

/// 注入假流程的 RAII 守卫：set 后本线程 plan_admission 直达注入流程，
/// drop 自动清除（测试中途 panic 也不残留）。
#[cfg(test)]
pub(crate) struct TestFlowOverrideGuard;

#[cfg(test)]
impl TestFlowOverrideGuard {
    pub(crate) fn set(flow: &'static dyn ProjectOrchestration) -> Self {
        TEST_FLOW_OVERRIDE.with(|c| *c.borrow_mut() = Some(flow));
        Self
    }
}

#[cfg(test)]
impl Drop for TestFlowOverrideGuard {
    fn drop(&mut self) {
        TEST_FLOW_OVERRIDE.with(|c| *c.borrow_mut() = None);
    }
}

/// 挂点分派统一出口：panic 隔离 + 失败 error 日志（Err 仅在挂点 panic 时；
/// 工具 dispatch catch_unwind 同款先例）。诚实边界：保进程不保推进——panic
/// 后该次动作不发生，重入靠周期对账 / 人工 review.retrigger（规则 3）。
pub(crate) fn dispatch_hook(
    hook: &'static str,
    subject: i64,
    f: impl FnOnce(),
) -> Result<(), String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(()) => Ok(()),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "opaque panic".to_string()
            };
            tracing::error!(
                "[Board] 编排挂点 {hook} panic（subject={subject}）——本次动作未发生，重入靠周期对账/人工 review.retrigger：{msg}"
            );
            Err(format!("编排挂点 {hook} panic: {msg}"))
        }
    }
}

/// 带布尔返回值的挂点分派（挂点⑧ 双层验收接管点专用）：`f` 返回 `true` =
/// 流程接管自动验收 PASS。panic → `false`（不接管 = 引擎默认直收）——与
/// [`dispatch_hook`]「panic 后该次动作不发生」同口径，收口不被流程 panic
/// 卡死（双层验收的失败面回到引擎既有直收语义， WARN 留痕可查）。
pub(crate) fn dispatch_hook_taking_over(
    hook: &'static str,
    subject: i64,
    f: impl FnOnce() -> bool,
) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "opaque panic".to_string()
            };
            tracing::error!(
                "[Board] 编排挂点 {hook} panic（subject={subject}）——按不接管处理（引擎默认直收）：{msg}"
            );
            false
        }
    }
}

/// 共享项目收口旗标触发器（从 `project_dev/mod.rs` 上提，供 `project-dev`
/// 与 `requirement-dev` 两个流程共同复用，单一真相源）：
/// - `auto_review && review.auto_close_project` 开 → `spawn_project_review`；
/// - 关（缺省 opt-in）→ 在伞单/首顶层父单落限频系统评论（marker 幂等，同项目一次）
///   指路开启键或 `review.retrigger`；
/// - 读 config 失败 → fail-closed 转人工（warn 不炸）。
pub(crate) fn trigger_project_completion_with_flag(deps: &BoardReviewDeps, project_id: i64) {
    let flags = nemesis_config::load_config(&deps.home.join("config.json"))
        .map(|c| c.board.unwrap_or_default());
    match flags {
        Ok(f) if f.auto_review && f.review.auto_close_project => {
            crate::board::review::spawn_project_review(deps.clone(), project_id);
        }
        Ok(_) => {
            let store = &deps.store;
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
                .unwrap_or(true);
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

/// 流程目录（§5.1：加流程 = 新建子目录 + 注册表加一行；目录语义 = 连接器按
/// 单流程域的 flow/ 不是一回事，见模块文档头命名边界）。
pub(crate) mod project_dev;

/// 需求开发流程（requirement-dev，2026-12-13 看板 requirement-dev 计划批1
/// 流程接入）：八步开发流程对齐——方案确认人工闸前置 + 两级任务树拆解闸。
/// 编译闸 = nemesisbot feature `requirement-dev`（双层转发 nemesis-board
/// 同名 feature——PROJECT_TYPES 值域同步收放；scanner 同款形态；编排模块
/// 本身另居 all(board, cluster) 位域，关任一即整目录缺席）。
#[cfg(feature = "requirement-dev")]
pub(crate) mod requirement_dev;

#[cfg(test)]
mod tests;
