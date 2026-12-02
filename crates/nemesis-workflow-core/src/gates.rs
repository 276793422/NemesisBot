//! 看板派发族 estop 冻结闸（EST-01/02 横扫加固；混源计划 B2.2 下沉本
//! crate 并解除 cfg——原 web core_state.rs ② 族「暂持 cfg(cluster)」的
//! 历史随 crate 下沉终结）。
//!
//! estop 生效时全部自动/手动派发诚实冻结，而不是照常发车（此前 board 侧
//! 完全不感知 estop——急停只冻结 agent loop，看板 cron/补派/停车场 sweep
//! 会继续向 worker 派新任务）。同 BASELINE_PUSHER 理由：AppState 全库字面
//! 构造测试点太多，加字段是断点级改动，故走模块级 OnceLock 注入。gateway
//! 装配时注册；未注册（单测/极简装配）= 闸不生效（等价旧行为）。
//!
//! **零 agent 依赖红线**：本 crate 不依赖 nemesis-agent，estop 状态槽存
//! [`EstopProbe`] trait 对象——装配层（web 侧适配器包 `EstopState`）注入，
//! 核心对 agent estop 类型零感知。cfg 解除语义（零行为变更论证）：派发
//! 核心消费面（dispatch_gates/sweep/touchpoint sweep）在 board-only 裁剪
//! 形态下本就不编译或恒无装配，探针缺席 = 不冻结 = 与旧裁剪形态逐位等价。

use std::sync::{Arc, OnceLock};

/// estop 生效探针抽象（核心零 nemesis-agent 依赖的解耦面）。装配层包
/// 真实 estop 状态（`is_engaged()` 与 `EstopState::is_engaged` 逐位同形）。
pub trait EstopProbe: Send + Sync {
    /// 急停是否生效中。
    fn is_engaged(&self) -> bool;
}

/// 模块级 estop 探针槽（gateway 启动注入，与 AppState.estop 同一实例的
/// 适配视图）。
static BOARD_ESTOP: OnceLock<Arc<dyn EstopProbe>> = OnceLock::new();

/// 装配看板 estop 闸（gateway 启动期调用一次；重复装配保留首份）。
pub fn install_board_estop(estop: Arc<dyn EstopProbe>) -> bool {
    BOARD_ESTOP.set(estop).is_ok()
}

/// estop 是否生效中（未装配 = false，等价旧无闸行为）。
pub fn board_estop_engaged() -> bool {
    estop_dispatch_frozen(BOARD_ESTOP.get().map(|e| e.as_ref()))
}

/// estop 闸判定可测内核（BOARD_ESTOP 是进程级 OnceLock——engaged 态若在
/// 单测内联装配会与并行测试的派发路径互踩，故判定逻辑走纯函数，全局接线
/// 仅一行由 gateway 装配保证，同 BASELINE_PUSHER「单测不装配零波及」先例）。
pub fn estop_dispatch_frozen(estop: Option<&dyn EstopProbe>) -> bool {
    estop.is_some_and(|e| e.is_engaged())
}

/// estop 冻结拒绝文案（EST 族统一出口）。
pub fn estop_frozen_error() -> String {
    "⛔ 急停（estop）生效中，派发已冻结：`estop --release` 释放后恢复（定时/补派触发器会自动重派）"
        .to_string()
}

// ---------------------------------------------------------------------------
// 派发五闸（B2.2 ③-b 自 nemesis-web handlers/board/dispatch.rs 下沉，
// 纯移动零语义）
// ---------------------------------------------------------------------------

/// 派发五闸（B1.4 镜像合一的单一真相源）：estop / 冲突冻结 / 状态 /
/// 已有未完结派发 / 未确认计划。本地与集群两臂共用同一实现（此前
/// dispatch_issue_core 与 dispatch_issue_local 各持一份镜像，
/// 语义漂移风险随镜像数线性增长）。target="self" 与远端目标过完全
/// 相同的闸；返回过闸后的单据。
pub fn dispatch_gates(
    store: &nemesis_board::store::BoardStore,
    issue_id: i64,
) -> Result<nemesis_board::Issue, String> {
    use super::plan_chain::{PLAN_CACHE, PLAN_TTL, RUNNING_PLANS};
    use nemesis_board::models::IssueStatus;

    // EST-01/02（派发单一入口 = 唯一落点）：estop 生效中一律诚实拒绝——
    // 释放后既有触发器（autopilot cron / 补派 / 停车场 sweep / 评审 fuse）
    // 自然覆盖恢复，无新增停车机制。
    if board_estop_engaged() {
        return Err(estop_frozen_error());
    }
    let issue = store.get_issue(issue_id)?;

    // 冲突冻结闸（派发单一入口 = 唯一落点）：项目冲突冻结中一律
    // 诚实拒绝——解冻只有一条路（project.resume 补合并回放），不存在旁路。
    if let Some(pid) = issue.project_id
        && let Ok(project) = store.get_project(pid)
        && project.conflict_frozen
    {
        return Err(format!(
            "项目「{}」冲突冻结中，禁止派发（含重派/兜底/autopilot）：先 project.resume 人工落定冲突并补合并冻结期交付",
            project.name
        ));
    }

    // 状态闸：blocked/终态不可派发；backlog/todo/in_review 派发即转
    // in_progress（都合法）。
    match issue.status {
        IssueStatus::Backlog
        | IssueStatus::Todo
        | IssueStatus::InProgress
        | IssueStatus::InReview => {}
        other => return Err(format!("issue 处于 {other} 状态，不可派发")),
    }

    // 已有未完结派发 → 拒绝重复派发。
    if store.has_active_dispatch(issue.id)? {
        return Err("该 issue 已有进行中的派发（等 worker 回报或超时后再试）".to_string());
    }

    // BUG-②（事故）：挂有未确认计划的父单不可直接派发
    // 子单只在 confirm_plan 时刻物化，直接派发 = 父单本体当单任务
    // 派出（绕过拆解）。running（拆解进行中）同拦——等确认或等失败，
    // 不与拆解链赛跑。过期/失败计划不拦（TTL 惰性清理与 plan.list 同
    // 判据；confirm 成功即摘除，都不在缓存里）。
    let now = std::time::Instant::now();
    let running = RUNNING_PLANS
        .lock()
        .values()
        .any(|r| r.issue_id == issue.id);
    let ready_ids: Vec<String> = {
        let mut cache = PLAN_CACHE.lock();
        cache.retain(|_, p| now.duration_since(p.created_at) <= PLAN_TTL);
        cache
            .iter()
            .filter(|(_, p)| p.issue_id == issue.id)
            .map(|(id, _)| id.clone())
            .collect()
    };
    if running || !ready_ids.is_empty() {
        let state_word = if running {
            "拆解进行中"
        } else {
            "待确认"
        };
        let id_hint = ready_ids
            .first()
            .map(|id| format!("（plan {id}）"))
            .unwrap_or_default();
        return Err(format!(
            "该单挂有未确认的拆解计划（{state_word}{id_hint}）：到任务详情确认该计划，或等其过期（{}s）后重试",
            PLAN_TTL.as_secs()
        ));
    }

    Ok(issue)
}

#[cfg(test)]
mod tests;
