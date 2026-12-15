//! 人工触点状态机 + 审计事件（看板人工触点体系，v25）。
//!
//! 触点有**自己的状态机**（[`can_transition`]），不污染 issue 通用状态机
//! （对齐审计回滚 `rollback_decision` 旁路先例——done 是 issue 的终态，
//! 触点语义放 `board_touchpoints` 表）。触点单本体 = 普通 issue：决定史
//! 评论、状态转移、任务树全部复用既有单据面，本模块只管触点语义字段。
//!
//! 设计文档：`docs/REPORT/2026-11-07_board-human-touchpoints.md` §5。
//! 三条公理：无人值守是默认态（机器永不死锁）；关门不锁门（超时=收口
//! 不是丢弃，迟到输入=变更管理走评论）；否决=注入方向（同范围连续
//! veto_max_rounds 次否决且无机械进展 → parked_sync 熔断停车）。

use serde::{Deserialize, Serialize};

use crate::models::{TouchpointKind, TouchpointStatus};

/// 超时默认动作（sweep 收口方向；挂卡方未给 payload 时的机器兜底）。
pub fn default_action_for(kind: TouchpointKind) -> &'static str {
    match kind {
        // 规格按草案继续拆解（关门不锁门：迟到意见走评论进变更管理）。
        TouchpointKind::Spec => "proceed_with_draft",
        // 原型按当前版继续（方向校验缺席 = 记录沉默，机器不停）。
        TouchpointKind::Prototype => "proceed_current_version",
        // 标准确认静态兜底 = 接受缺口继续（同关门不锁门；payload 在场时
        // 一律走 [`criteria_default_action_from_payload`] 载荷派生）。
        TouchpointKind::Criteria => "proceed_with_gaps",
        // 方案确认是强人工闸（deadline_ms = 0，永不超时默认收口）；此字面量
        // 仅为穷尽枚举与工作台元数据投影占位，timeout_sweep 永不消费。
        TouchpointKind::PlanConfirm => "await_human",
        // 人工完整验收同强人工闸（双层验收批 3：自动验收 PASS 后等人做最终
        // 验收——打回重新开发/重新处理不限次），同上永不消费。
        TouchpointKind::DeliveryAccept => "await_human",
    }
}

/// criteria 触点载荷派生的超时默认动作（标准有效性闸批 3）：
/// 扩展非空 = `cut_expansions`（AI 超范围扩展沉默即砍，只按用户原话范围
/// 干）；否则 = `proceed_with_gaps`（用户原话缺口沉默即接受继续——机器
/// 不代答改需求，也不死等）。损坏载荷 = 静态兜底同值。纯函数，测试直打。
pub fn criteria_default_action_from_payload(payload_json: &str) -> &'static str {
    let parsed: serde_json::Value = serde_json::from_str(if payload_json.trim().is_empty() {
        "{}"
    } else {
        payload_json
    })
    .unwrap_or(serde_json::Value::Null);
    let has_expansions = parsed
        .get("expansions")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());
    if has_expansions {
        "cut_expansions"
    } else {
        "proceed_with_gaps"
    }
}

/// 按载荷派生的默认动作统一入口（kind × payload → 动作词；单一真相源）：
/// criteria 走载荷派生，其余 kind 载荷无关走 [`default_action_for`]。
/// 超时收口 / workbench 投影共用本函数，杜绝两处口径漂移。
pub fn default_action_for_payload(kind: TouchpointKind, payload_json: &str) -> &'static str {
    match kind {
        TouchpointKind::Criteria => criteria_default_action_from_payload(payload_json),
        other => default_action_for(other),
    }
}

/// 触点状态机：合法转移表（纯函数；存储层写前裁决）。
///
/// - `pending`：唯一等人工的活态 → 六出路。
/// - `vetoed_local`：局部否决（返工）→ 机器闸复验通过回 pending /
///   同范围熔断停车 / 人工取消。
/// - `vetoed_spec`：改规格否决 → 重拆完成后 v2 重挂回 pending /
///   熔断停车 / 人工取消。
/// - `confirmed` / `timeout_defaulted` / `cancelled` / `parked_sync`：
///   终态无出路（恢复只经显式回滚路径，不在状态机内——迟到输入走
///   评论进变更管理，不重开触点）。
pub fn can_transition(from: TouchpointStatus, to: TouchpointStatus) -> bool {
    use TouchpointStatus as S;
    match from {
        S::Pending => matches!(
            to,
            S::Confirmed
                | S::TimeoutDefaulted
                | S::VetoedLocal
                | S::VetoedSpec
                | S::Cancelled
                | S::ParkedSync
        ),
        S::VetoedLocal | S::VetoedSpec => {
            matches!(to, S::Pending | S::ParkedSync | S::Cancelled)
        }
        S::Confirmed | S::TimeoutDefaulted | S::Cancelled | S::ParkedSync => false,
    }
}

/// 审计事件（`board_touchpoints.audit` 列的数组元素；append-only——
/// 人的沉默与迟到输入都是显式事件，超时 sweep / 提醒三拍也落这里）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TouchpointAuditEvent {
    /// 事件时刻（epoch ms）。
    pub ts_ms: i64,
    /// 触发者：`human:<id>` / `system:<组件>` / `timeout-sweep`。
    pub actor: String,
    /// 动作词（开放词表）：confirm / veto_local / veto_spec / cancel /
    /// mute / timeout_default / rehang / late_input / parked_sync / remind …
    pub action: String,
    /// 人读细节（修订摘要/否决原因/默认动作等；board 只存取不解释）。
    #[serde(default)]
    pub detail: String,
}

/// 构造审计事件（时刻由调用方给：web/gateway 各有自己的时钟口径）。
impl TouchpointAuditEvent {
    pub fn new(
        ts_ms: i64,
        actor: impl Into<String>,
        action: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            ts_ms,
            actor: actor.into(),
            action: action.into(),
            detail: detail.into(),
        }
    }
}

/// 追加审计事件到 audit JSON 数组（纯函数）。损坏的既有数组 = 诚实
/// 拒绝（对齐 `append_pending_merge` 先例——静默重置会把既有审计史
/// 整条毁掉）。
pub fn append_audit_event(audit_json: &str, event: TouchpointAuditEvent) -> Result<String, String> {
    let mut events: Vec<TouchpointAuditEvent> =
        serde_json::from_str(if audit_json.trim().is_empty() {
            "[]"
        } else {
            audit_json
        })
        .map_err(|e| format!("append_audit_event: audit 解析失败（原数组保留）: {e}"))?;
    events.push(event);
    serde_json::to_string(&events).map_err(|e| format!("append_audit_event: {e}"))
}

#[cfg(test)]
mod tests;
