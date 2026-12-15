//! 统一异常处置分类与决策表（单一真相源，纯逻辑零副作用）。
//!
//! 背景（2026-12-05 架构审查）：看板异常处置此前是「输出面统一、决策面
//! 散布」——31 种手写 stop_kind、13 种 fail_class、3 套互不知晓的分类系统
//! （decide_review_action / redispatch_policy / remediation GapClass）、
//! 决策在发现点就地做、无单一裁决点。本模块建立归一分类
//! [`GapKind`] + 唯一处置决策表 [`decide_disposition`]（纯函数 + 穷举
//! 单测），后续批次把散布的停车/重派臂逐批收编进来（绞杀式，见
//! `docs/REPORT/2026-12-05_看板统一异常处置工作流重构计划.md`）。
//!
//! 两个用户拍板（同日）硬约束：
//! 1. **checkers 奇数编制**（3 人）——偶数编制是制度性平票的来源；
//!    奇数仍可能 1-1-1 分裂，但那是【判据不可判定】信号而非僵局。
//! 2. **不允许人裁**（无「等人」终态）——组织内矛盾沿职能阶梯上溯
//!    （产品修判据 → 架构换路线 → 项目推倒重来 → 烧尽 = 冻结+异步
//!    通知）。用户只以三种「墙」在场：策略墙（deny/estop）、资源墙
//!    （预算/审批）、观察席（Dashboard 通知）——墙是冻结不是裁决。
//!    （2026-12-07 刀4 部分取代：阶梯③项目级推倒重来改收人工闸
//!    [`FreezeReason::ProjectReplanNeedsHuman`]——NB-6 实证自动推倒
//!    重来是「整树 cancelled + 假 completed」的终局推手，高破坏性
//!    主权决策与范围裁剪同语义，须人工授权标记放行；阶梯①②④与
//!    「烧尽=冻结+通知」骨架不变。）

use crate::review::{ReviewOutput, ReviewVerdict};

// ---------------------------------------------------------------------------
// GapKind：归一缺口分类（唯一真相源枚举）
// ---------------------------------------------------------------------------

/// 缺口归一分类（14 类）。每类对应一类真实成因 + 一条默认处置路径
/// （[`decide_disposition`]）。现有 fail_class 13 词与评审信号经
/// [`classify_fail_class`] / [`classify_review_gap`] 归一到本枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GapKind {
    /// 瞬态环境抖动：llm_timeout / llm_failure / llm_rate_limit /
    /// empty_result。同节点重试有意义。
    TransientEnv,
    /// 能力/授权不足：validation_budget / escalation / mandate_violation /
    /// exec_failed。同目标重放大概率复现——换节点优先。
    CapabilityMissing,
    /// 环境缺席：environmental / resource_conflict / 依赖缺席。换节点
    /// 重试有意义（不同节点环境不同）。
    EnvAbsent,
    /// 物理边界：缩放上限 / RDP 拒绝等。收窄验收（修订）一轮，仍撞墙
    /// = 冻结+通知（物理事实不因重试消失）。
    EnvPhysical,
    /// 用户策略墙：deny 规则 / estop / 安全管线拦停（security_denied）。
    /// 冻结 + 通知——绕用户立下的规矩不是无人值守有权做的事。
    SecurityWall,
    /// 拆解缺陷：子单粒度错 / 依赖链错。受限重规划（换实现路线）。
    PlanDefect,
    /// 实现矛盾（任务形态级）：禁改码 × 需修码类死锁。开实现行动单。
    ImplDefect,
    /// 证据缺口：UNSURE 带 gap / selfcheck 取证请求 / 空壳交付记录。
    /// 取证一轮 → 二段评审 → 仍缺再重派。
    EvidenceMissing,
    /// 需求冲突：worker 结构化挑战（判据与现实的冲突申报）。修订单
    /// 回路（挑战链，现状保留）。
    RequirementConflict,
    /// 判据不可判定：检查员无多数（1-1-1）/ 判据缺判定规则。决议二
    /// 升级阶梯入口——产品修判据 → 复评 → 烧尽走架构/项目级重规划。
    CriterionUndecidable,
    /// 资源墙：任一预算维烧尽（token 预算 / 派发预算 / 墙钟 / 子单数）。
    /// 冻结 + 通知（用户出的钱，烧完要人知道）。
    BudgetExhausted,
    /// 基础设施不可达：LLM 端点 / 锚点根 / DB。挂起 + 探针自愈
    /// （现状保留——基础设施回来了任务自己活）。
    InfraDown,
    /// 执行进程死亡：超时 / 离线 / 孤儿（sweep 域）。收场 + 换节点重派。
    ProcessDead,
    /// 副作用后果不明（unknown_side_effect）：worker 报了「做了什么
    /// 不清楚后果」。识别即冻结不自动重派（防伪造面 + 影响不明不盲动）。
    SideEffectUnknown,
}

impl GapKind {
    /// 稳定 slug（审计/派发行列/停车档案结构化落盘用；批4 结构化列
    /// 消费）。命名与现有 fail_class 词族保持可读对应。
    pub fn as_str(&self) -> &'static str {
        match self {
            GapKind::TransientEnv => "transient_env",
            GapKind::CapabilityMissing => "capability_missing",
            GapKind::EnvAbsent => "env_absent",
            GapKind::EnvPhysical => "env_physical",
            GapKind::SecurityWall => "security_wall",
            GapKind::PlanDefect => "plan_defect",
            GapKind::ImplDefect => "impl_defect",
            GapKind::EvidenceMissing => "evidence_missing",
            GapKind::RequirementConflict => "requirement_conflict",
            GapKind::CriterionUndecidable => "criterion_undecidable",
            GapKind::BudgetExhausted => "budget_exhausted",
            GapKind::InfraDown => "infra_down",
            GapKind::ProcessDead => "process_dead",
            GapKind::SideEffectUnknown => "side_effect_unknown",
        }
    }
}

// ---------------------------------------------------------------------------
// 分类器：现有信号 → GapKind（批2/3/4 接线消费；先钉全矩阵）
// ---------------------------------------------------------------------------

/// worker 结构化 fail_class 词表（13 词）→ GapKind 归一。词表与
/// nemesisbot 侧 `latest_fail_class` 的 KNOWN 白名单一一对应（双端同步
/// 纪律——那边发出什么，这边才认什么）。未知值 = None（防伪造面：
/// 不认识的类值不分类不处置）。
pub fn classify_fail_class(fc: &str) -> Option<GapKind> {
    match fc {
        "llm_timeout" | "llm_failure" | "llm_rate_limit" | "empty_result" => {
            Some(GapKind::TransientEnv)
        }
        "validation_budget" | "escalation" | "mandate_violation" | "exec_failed" => {
            Some(GapKind::CapabilityMissing)
        }
        "environmental" | "resource_conflict" => Some(GapKind::EnvAbsent),
        "unknown_side_effect" => Some(GapKind::SideEffectUnknown),
        "security_denied" => Some(GapKind::SecurityWall),
        "token_budget" => Some(GapKind::BudgetExhausted),
        _ => None,
    }
}

/// 评审信号 → GapKind 归一（优先级即歧义消解）：
/// 0. 评审 LLM 显式声明 `gap_kind`（NB-43 差距分类根修③，白名单只认
///    `plan_defect`——输入缺失/拆解缺陷类，重派无法修复）→
///    [`GapKind::PlanDefect`]；未知值不分类（防伪造/误标放大射程）；
/// 1. `split_vote`（竞争性定案票在场且未全票——检查员分歧）→
///    [`GapKind::CriterionUndecidable`]（决议二阶梯入口）；
/// 2. Unsure（含取证请求与全无人给出可判定依据两形态）= 证据缺口 →
///    [`GapKind::EvidenceMissing`]；
/// 3. PASS/FAIL 带 unknown 清单 = 判据缺判定规则 →
///    [`GapKind::CriterionUndecidable`]；
/// 4. 其余（PASS / 带 gap 的具体 FAIL）= None——FAIL 的缺口分类由
///    fail_class 通道负责，评审文本不重复分类。
pub fn classify_review_gap(out: &ReviewOutput) -> Option<GapKind> {
    if out.gap_kind.as_deref() == Some(GapKind::PlanDefect.as_str()) {
        return Some(GapKind::PlanDefect);
    }
    if out.split_vote {
        return Some(GapKind::CriterionUndecidable);
    }
    if out.verdict == ReviewVerdict::Unsure {
        return Some(GapKind::EvidenceMissing);
    }
    if !out.unknowns.is_empty() {
        return Some(GapKind::CriterionUndecidable);
    }
    None
}

// ---------------------------------------------------------------------------
// 处置动作 + 唯一决策表（纯函数）
// ---------------------------------------------------------------------------

/// 行动单类型（复用既有修订单/行动链执行面，批2 接线）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderKind {
    /// 修订单：改判据/收窄验收（产品职权——判据必须客观可判定）。
    AmendAcceptance,
    /// 实现单：开实现行动（实现路线换法）。
    SpawnImplementation,
    /// 环境单：装配缺失环境（worker 契约已授权便携装配）。
    SpawnEnvironment,
    /// 返工单：差距具体、能力在场的常规返工。
    Rework,
}

/// 重规划范围。Restricted = 架构级受限重规划（同修订单换实现路线）；
/// ProjectLevel = 项目级推倒重来（重新拆解）。**决策表不再自动产出
/// ProjectLevel**（刀4，2026-12-07：该项目级推倒收人工闸
/// `FreezeReason::ProjectReplanNeedsHuman`，授权标记在场后 bot 侧闸臂
/// 直接调 `spawn_project_level_replan`）；变体保留供历史账本反序列化
/// 与显式调用方使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplanScope {
    Restricted,
    ProjectLevel,
}

/// 冻结原因（冻结 ≠ 放弃——每笔冻结必带异步通知，信息流非决策请求）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreezeReason {
    /// 用户策略墙（deny/estop/安全拦停）。
    SecurityWall,
    /// 用户资源墙（预算烧尽）。
    BudgetExhausted,
    /// 物理边界（收窄一轮仍撞）。
    PhysicalLimit,
    /// 副作用后果不明（不盲动）。
    SideEffectUnknown,
    /// 升级阶梯烧尽（判据/重规划轮次耗尽——项目 Blocked）。
    EscalationExhausted,
    /// 项目级推倒重来待人工授权（刀4，2026-12-07）：阶梯③收闸——推倒
    /// 重来摧毁全部已派发工作重新拆解，NB-6 十一轮锚点战争实证它是
    /// 「整树 cancelled + 项目假 completed」的终局推手，高破坏性主权
    /// 决策不自动做（与范围裁剪授权同语义）。冻结 + 决策请求，人工
    /// 授权标记在场后执行体就地放行。
    ProjectReplanNeedsHuman,
    /// 瞬态退避预算烧尽。
    RetryExhausted,
}

/// 统一处置动作（决策表输出；执行面每样一份实现，批2/3 收编）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// 同节点退避重试（瞬态；预算在 [`EscalationState`]）。
    Retry,
    /// 重派。`switch_node` = 是否要求换节点（能力/环境类换；进程死亡换）。
    Redispatch { switch_node: bool },
    /// 开行动单（修订/实现/环境/返工——复用既有执行面）。
    SpawnOrder { kind: OrderKind },
    /// 取证后二段评审（证据缺口）。
    ReReview,
    /// 重规划（受限 = 换实现路线 / 项目级 = 推倒重拆解）。
    Replan { scope: ReplanScope },
    /// 挂起 + 探针自愈（基础设施不可达；基础设施回来任务自己活）。
    Suspend,
    /// 异步通知，不阻塞（信息流）。
    Notify,
    /// 冻结 + 异步通知（策略墙/资源墙/物理墙/阶梯烧尽）。
    Freeze { reason: FreezeReason },
}

/// 决策表输入的预算/账本状态（调用方从账本快照构造；批2 起接线）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EscalationState {
    /// 瞬态退避已用次数 / 上限（现状 transient_retry_max 默认 6）。
    pub transient_retries_used: u32,
    pub max_transient_retries: u32,
    /// 判据/验收修订已用轮数 / 上限（产品级修订单回路）。
    pub amendment_rounds_used: u32,
    pub max_amendment_rounds: u32,
    /// 受限重规划已用次数 / 上限（`board.escalation.max_replan_rounds`，
    /// 默认 2）。
    pub replan_rounds_used: u32,
    pub max_replan_rounds: u32,
    /// 项目级重拆解已用次数 / 上限（阶梯末端保险丝）。
    pub project_replan_rounds_used: u32,
    pub max_project_replan_rounds: u32,
}

impl Default for EscalationState {
    fn default() -> Self {
        Self {
            transient_retries_used: 0,
            max_transient_retries: 6,
            amendment_rounds_used: 0,
            max_amendment_rounds: 2,
            replan_rounds_used: 0,
            max_replan_rounds: 2,
            project_replan_rounds_used: 0,
            max_project_replan_rounds: 1,
        }
    }
}

/// 唯一处置决策表：f(GapKind, EscalationState) → Disposition。
///
/// 纯函数、全矩阵穷举单测钉死。组织内矛盾（判据/实现/拆解）沿决议二
/// 职能阶梯上溯，永不落「等人」；只有三类墙产生 Freeze（策略/资源/物理）
/// 加两类保守冻结（副作用不明/预算烧尽/退避烧尽/阶梯烧尽）。
pub fn decide_disposition(gap: GapKind, esc: &EscalationState) -> Disposition {
    match gap {
        GapKind::TransientEnv => {
            if esc.transient_retries_used < esc.max_transient_retries {
                Disposition::Retry
            } else {
                Disposition::Freeze {
                    reason: FreezeReason::RetryExhausted,
                }
            }
        }
        // 能力类：换节点（不同模型可能胜任）；执行面在无可换节点时
        // 才降级（批3 接线处 honest 通知）。
        GapKind::CapabilityMissing => Disposition::Redispatch { switch_node: true },
        // 环境缺席：开环境单（便携装配），不开单才换节点。
        GapKind::EnvAbsent => Disposition::SpawnOrder {
            kind: OrderKind::SpawnEnvironment,
        },
        // 物理边界：修订收窄验收一轮；仍撞 = 物理事实，冻结+通知。
        GapKind::EnvPhysical => {
            if esc.amendment_rounds_used < esc.max_amendment_rounds {
                Disposition::SpawnOrder {
                    kind: OrderKind::AmendAcceptance,
                }
            } else {
                Disposition::Freeze {
                    reason: FreezeReason::PhysicalLimit,
                }
            }
        }
        // 策略墙：unlimited 不豁免（Freeze 语义，unlimited 放大的是重派
        // 次数不设限，不是「无视安全策略墙」——现状保留）。
        GapKind::SecurityWall => Disposition::Freeze {
            reason: FreezeReason::SecurityWall,
        },
        // 拆解缺陷：架构级受限重规划（换实现路线）。
        GapKind::PlanDefect => Disposition::Replan {
            scope: ReplanScope::Restricted,
        },
        // 实现矛盾：开实现单（换实现方法）。
        GapKind::ImplDefect => Disposition::SpawnOrder {
            kind: OrderKind::SpawnImplementation,
        },
        // 证据缺口：取证一轮 → 二段评审；二段仍缺由臂内降级重派（批2）。
        GapKind::EvidenceMissing => Disposition::ReReview,
        // 需求冲突：修订单回路（挑战链，现状保留）。
        GapKind::RequirementConflict => Disposition::SpawnOrder {
            kind: OrderKind::AmendAcceptance,
        },
        // 判据不可判定（决议二升级阶梯）：
        // ① 产品级判据修订（判据改客观可判定）→ 复评
        // ② 烧尽 → 架构级受限重规划（换实现路线）
        // ③ 仍败 → **项目级推倒重来收人工闸**（刀4，2026-12-07）：
        //    推倒重来摧毁全部已派发工作，NB-6 十一轮锚点战争实证它是
        //    「整树 cancelled + 项目假 completed」的终局推手——高破坏性
        //    主权决策不自动做（与范围裁剪授权同语义）。冻结 + 决策请求；
        //    人工授权标记在场后执行体就地放行（消耗 project 预算）。
        // ④ 授权后执行仍败 / project 预算烧尽 → 冻结 + 异步通知
        GapKind::CriterionUndecidable => {
            if esc.amendment_rounds_used < esc.max_amendment_rounds {
                Disposition::SpawnOrder {
                    kind: OrderKind::AmendAcceptance,
                }
            } else if esc.replan_rounds_used < esc.max_replan_rounds {
                Disposition::Replan {
                    scope: ReplanScope::Restricted,
                }
            } else if esc.project_replan_rounds_used < esc.max_project_replan_rounds {
                Disposition::Freeze {
                    reason: FreezeReason::ProjectReplanNeedsHuman,
                }
            } else {
                Disposition::Freeze {
                    reason: FreezeReason::EscalationExhausted,
                }
            }
        }
        // 资源墙：冻结 + 通知。
        GapKind::BudgetExhausted => Disposition::Freeze {
            reason: FreezeReason::BudgetExhausted,
        },
        // 基础设施不可达：挂起 + 探针自愈（现状保留）。
        GapKind::InfraDown => Disposition::Suspend,
        // 执行进程死亡：收场 + 换节点重派（原节点进程形态可能已坏）。
        GapKind::ProcessDead => Disposition::Redispatch { switch_node: true },
        // 副作用不明：不盲动，冻结 + 通知（现状语义保留）。
        GapKind::SideEffectUnknown => Disposition::Freeze {
            reason: FreezeReason::SideEffectUnknown,
        },
    }
}

#[cfg(test)]
mod tests;
