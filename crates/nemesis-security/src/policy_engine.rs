//! #41 通用授权决策器（W5 2026-12-05）——漂移升格审批闸。
//!
//! 图谱 mandate：把「turn_guard 漂移信号 + guardian 二审 + 风险分级 +
//! #2 分级策略」在**单一决策点**收敛为统一授权决策。此前的现实：规则层
//! deny / guardian 二审 / 熔断都在，但一个**规则层与 guardian 双放行**的
//! HIGH/CRITICAL 操作，无论 agent 处于多么失控的漂移状态，都静默放行
//! ——决策分散在四个机制里，没有一个点看得到全部输入。本模块补的就是
//! 这个合成点：漂移达标的高危操作从静默放行升格为**人工审批**。
//!
//! 四输入收敛（dispatch 安全段内单点消费，见 agent 侧 `tool_dispatch`
//! guardian_gate 调用之后）：
//! 1. **漂移信号**——agent loop 每批次 `check_escalation` 把 turn 内
//!    最坏 (tool,error) 签名连击数喂进 [`SecurityPlugin::set_session_drift`]，
//!    turn 开始清零（漂移是 turn 内语义：TurnState 每 turn 重建）；
//! 2. **危险分级**——dispatch 已算好的 `danger`（HIGH/CRITICAL 才升格，
//!    MEDIUM/LOW 不打扰——外科手术式，零漂移会话字节不变）；
//! 3. **guardian 裁决**——guardian_gate 已在本闸之前消费（Blocked 已返回，
//!    走到本闸 = guardian Allow）；
//! 4. **#2 分级档位**——`with_security_level` 同源快照
//!    （[`SecurityPlugin::policy_security_level`]，无新配置键）。
//!
//! 阈值矩阵（镜像 agent `turn_guard` 阶梯锚——LADDER_LEVEL_BOUNDS 与
//! ALTERNATING_LOOP_THRESHOLD；跨 crate drift lock 由 agent 侧测试钉住
//! 两族常量相等）：
//!
//! | 档位      | Elevated | Severe |
//! |-----------|----------|--------|
//! | strict    | 3        | 12     |
//! | standard  | 6        | 18     |
//! | basic/缺省| 12       | 18     |
//! | off       | 永不      | 永不   |
//!
//! off 档 = 主闸恒关（安全档位 off 语义的明文延伸）：漂移升格属于安全
//! 管线行为，off 档不参与。空串/未知值按 basic（宁可晚升格不误伤）。
//!
//! 行为不变性：零漂移（绝大多数 dispatch）= 首查 streak==0 → None 即返
//! ——字节不变；漂移只升格不降格（不拦原本放行的低危操作）；审批拒绝/
//! 无审批通道 = fail-closed 拒绝（⛔ 文案形态与 guardian 闸同源）。
//!
//! 触发即告警（[`crate::alert::AlertKind::PolicyDriftEscalation`]）+ 裁决
//! 落审计链（人为放行/拒绝是安全链上最重的决定，同 guardian 两变体口径）。

// compliance-only 组合（security off）下模块只剩纯函数面——深依赖接线
// 函数级挂 security（计划 §批 0 定稿语义：auditor/pipeline 接线随 security）。
#[cfg(feature = "security")]
use crate::auditor::ApprovalContext;
#[cfg(feature = "security")]
use crate::pipeline::SecurityPlugin;
// alert 恒在（三态，见 lib.rs）：真实现 / shim 签名一致，纯函数段不引用。
#[allow(unused_imports)]
use crate::alert::{self, AlertKind, AlertLevel};

/// 升格阈值——strict Elevated（= agent turn_guard ALTERNATING_LOOP_THRESHOLD，
/// 进入干预阶梯的第一档）。
pub const ELEVATED_STRICT: u32 = 3;
/// 升格阈值——standard Elevated（= LADDER_LEVEL_BOUNDS[0]，L1 nudge）。
pub const ELEVATED_STANDARD: u32 = 6;
/// 升格阈值——basic Elevated（= LADDER_LEVEL_BOUNDS[1]，L2 换方法）。
pub const ELEVATED_BASIC: u32 = 12;
/// 升格阈值——strict Severe（= LADDER_LEVEL_BOUNDS[1]）。
pub const SEVERE_STRICT: u32 = 12;
/// 升格阈值——basic/standard Severe（= LADDER_LEVEL_BOUNDS[2]，L3 绕过）。
pub const SEVERE_BASIC: u32 = 18;

/// 漂移级别（当前两级都走人工审批；分级为将来差异化处置留钩子——
/// 如 Severe 直接拒绝，先不猜）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftLevel {
    /// 未达升格线（含 off 档恒 None）。
    None,
    /// 达 Elevated 阈值。
    Elevated,
    /// 达 Severe 阈值。
    Severe,
}

impl DriftLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            DriftLevel::None => "none",
            DriftLevel::Elevated => "elevated",
            DriftLevel::Severe => "severe",
        }
    }
}

/// 漂移级别判定（纯函数，测试直扫）。`security_level` 取值域真相源是
/// `nemesis_config::SecurityLevel::parse`（本 crate 不依赖 nemesis-config，
/// 未知值按 basic 防御性回落——与档位解析层的「非法值 loud WARN 回落
/// basic」殊途同归：非法档位进本闸 = basic 语义）。
pub fn drift_level(max_streak: u32, security_level: &str) -> DriftLevel {
    let lvl = security_level.trim().to_ascii_lowercase();
    if lvl == "off" {
        return DriftLevel::None;
    }
    let (elevated, severe) = match lvl.as_str() {
        "strict" => (ELEVATED_STRICT, SEVERE_STRICT),
        "standard" => (ELEVATED_STANDARD, SEVERE_BASIC),
        // 缺省（""/basic/未知）：basic 语义。
        _ => (ELEVATED_BASIC, SEVERE_BASIC),
    };
    if max_streak >= severe {
        DriftLevel::Severe
    } else if max_streak >= elevated {
        DriftLevel::Elevated
    } else {
        DriftLevel::None
    }
}

/// 是否升格审批：漂移达标 **且** 危险分级 HIGH/CRITICAL（大小写不敏感，
/// 空串不升格——没有分级信号的操作不归本闸管）。MEDIUM 不升格：漂移会话
/// 里只对真正高危面出手，避免把一个已经走回头路的 agent 的全部操作都
/// 堵在审批卡上（那样人只会无脑点批准，闸就废了）。
pub fn should_require_approval(level: DriftLevel, danger: &str) -> bool {
    if level == DriftLevel::None {
        return false;
    }
    matches!(
        danger.trim().to_ascii_uppercase().as_str(),
        "HIGH" | "CRITICAL"
    )
}

/// 漂移升格审批闸（dispatch 安全段同步消费点）。`None` = 放行（含零
/// 漂移快路径）；`Some(文本)` = 已拦，文本作为工具结果回灌模型。
///
/// 触发链：streak 读取 → 级别判定 → 危险过滤 → 审批（auditor 审批直通
/// 车，裁决落审计）→ 触发即告警。审批拒绝/无通道 = fail-closed。
/// security feature 门控（批 0 编译裁剪）：深依赖 auditor/pipeline，
/// compliance-only 组合下诚实缺席（调用点 nemesis-agent 同挂 all）。
#[cfg(feature = "security")]
pub fn drift_escalation_gate(
    plugin: &SecurityPlugin,
    session_key: &str,
    tool_name: &str,
    danger: &str,
    approval_ctx: Option<&ApprovalContext>,
) -> Option<String> {
    // 行为不变性首查：零漂移 = None 即返（绝大多数 dispatch 走这里，
    // 后续逻辑不进——与 guardian_gate 首查同形态）。
    let streak = plugin.session_drift_of(session_key);
    if streak == 0 {
        return None;
    }
    let security_level = plugin.policy_security_level();
    let level = drift_level(streak, &security_level);
    if !should_require_approval(level, danger) {
        return None;
    }
    let reason = format!(
        "drift detected: same failing tool/error pattern repeated {streak} times this turn (drift level {}, security level \"{}\")",
        level.as_str(),
        if security_level.trim().is_empty() {
            "basic(default)"
        } else {
            security_level.trim()
        },
    );
    // 触发即告警（无论审批结果——#53 安全事件流规则可挂处置联动）。
    let summary = format!(
        "policy drift escalation: tool={tool_name} danger={} streak={streak} level={} session={session_key}",
        danger.trim().to_ascii_uppercase(),
        level.as_str(),
    );
    alert::emit(
        AlertKind::PolicyDriftEscalation,
        AlertLevel::Medium,
        session_key,
        tool_name,
        summary,
    );
    let audit = |decision: &str, why: &str| {
        plugin.append_direct_audit_event(
            "policy_drift_escalation",
            tool_name,
            "agent",
            "agent_loop",
            session_key,
            decision,
            why,
        );
    };
    match plugin.auditor().request_policy_escalation_approval(
        tool_name,
        danger,
        &reason,
        approval_ctx,
    ) {
        Ok(v) if v.approved => {
            tracing::info!(
                "[PolicyGate] drift escalation on {tool_name} approved by user (streak={streak})"
            );
            audit("approved", &format!("{reason}; user approved"));
            None
        }
        Ok(v) => {
            let note = v
                .note
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(|n| format!(": {n}"))
                .unwrap_or_default();
            // BUG-20270101-013：022 消费侧横扫补臂——拒绝裁决按来源分流
            // （单一真相源 [`ApprovalVerdict::denial_reason`]）：系统裁决
            // （超时/清理）的审计链按系统语义入链，模型回灌不再断言
            // 「the user declined」（伪造用户动作）。
            let audit_why = v.denial_reason(&reason);
            let (head, who) = if v.system {
                (
                    "AUTO-DENIED BY SYSTEM",
                    "the approval card was resolved by the system (timeout/cleanup), not by an explicit user decision",
                )
            } else {
                ("USER REJECTED", "the user declined to approve")
            };
            audit("rejected", &audit_why);
            Some(format!(
                "⛔ POLICY ESCALATION — {head} [layer:security|policy:drift_escalation] This session shows drift (same failing pattern repeated {streak} times) and {who} for this {}-risk operation. Do NOT retry. Inform the user.{note}",
                danger.trim().to_ascii_lowercase(),
            ))
        }
        Err(e) => {
            audit(
                "fail_closed",
                &format!("{reason}; approval unavailable: {e}"),
            );
            Some(format!(
                "⛔ POLICY ESCALATION [layer:security|policy:drift_escalation] This session shows drift (same failing pattern repeated {streak} times) and no approval channel is available ({e}). Fail-closed: operation denied. Do NOT retry. Inform the user."
            ))
        }
    }
}

#[cfg(test)]
mod tests;
