//! 项目状态机（全自动流转）。
//!
//! 状态集：`active / pending_confirm / in_progress / completed / archived`。
//! 主链 `active → in_progress → completed`；`archived` 是各活跃态共用的归档
//! 旁路（`active/in_progress → archived`），`archived → active` 为重开。
//! `completed → in_progress` 为项目级验收 FAIL 自动回退预留。
//! `pending_confirm` 为需求开发流程（requirement-dev）的前置环节态——方案
//! 确认人工闸：确认 `→ active`（放行拆解）、放弃 `→ archived`；驳回重起草
//! 是状态内动作不走转移。进入本态的两个入口 = `create_project` 按
//! project_type 分派初始状态（不走本表——创建不是转移）+ 归档重开的对称
//! 恢复（`Archived → PendingConfirm`，方案确认环节归档的项目恢复回原位，
//! 写入守卫收在 [`crate::store::BoardStore::update_project`]：仅
//! requirement-dev 且 phase 处于步骤 1~2 相位放行）。
//! 非法转移由 [`validate_transition`] 拒绝——写入口统一收在
//! [`crate::store::BoardStore::update_project`]。

use crate::models::ProjectStatus;

/// 判断 `from → to` 是否为合法转移。
pub fn can_transition(from: ProjectStatus, to: ProjectStatus) -> bool {
    use ProjectStatus::*;
    if from == to {
        return false;
    }
    match (from, to) {
        // pending_confirm：方案确认（→ active，放行拆解）或放弃（归档）。
        (PendingConfirm, Active | Archived) => true,
        // active：开工（首派联动进 in_progress）或直接归档。
        (Active, InProgress | Archived) => true,
        // in_progress：收口完成或归档。
        (InProgress, Completed | Archived) => true,
        // completed：归档，或验收 FAIL 自动回退重开（接线）。
        (Completed, Archived | InProgress) => true,
        // archived：重开回 active；requirement-dev 方案确认环节归档的项目
        // 对称恢复回 pending_confirm（归档保留 phase，恢复按 phase 回原位
        // ——语义守卫在 update_project，这里只管转移合法性）。
        (Archived, Active | PendingConfirm) => true,
        _ => false,
    }
}

/// 校验转移，非法时返回人读原因（含完整合法目标集，方便前端提示）。
pub fn validate_transition(from: ProjectStatus, to: ProjectStatus) -> Result<(), String> {
    if from == to {
        return Err(format!("project 已处于 {from} 状态"));
    }
    if can_transition(from, to) {
        return Ok(());
    }
    Err(format!(
        "非法状态转移 {from} → {to}（{from} 可转移到 {}）",
        from.allowed_targets()
    ))
}

#[cfg(test)]
mod tests;
