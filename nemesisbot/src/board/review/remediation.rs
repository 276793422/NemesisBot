//! 零停车升级行动链（2026-12-04 用户裁定）：评估型停车全消灭。
//!
//! 目标不变量（已归档 `docs/REPORT/2026-12-04_看板零停车升级行动链计划.md`；
//! BUG-20261221-031）：
//! 评审/流转决策路径不得终止于「等待用户」态——遇问题向上报告并自动触发
//! 源头补救动作，主链顺序运行下去；用户介入点 = 异步通知，永不阻塞主链。
//!
//! 五动作行动链（全批次收口）：
//! - [`RemediationAction::AmendAcceptance`]（批2）：合成 `ChallengeBlock` →
//!   复用 `amendment::accept_and_create_amendment_order` 全自动修订单回路，
//!   过幅度闸（[`evaluate_amendment_scope_guard`]）护栏——只允许在已有诚实
//!   能力边界达成证据下收窄不可达验收子项，核心未达成绝不修订放行。
//! - [`RemediationAction::SpawnImplementation`]（批3）：源单禁改码 × 实现缺陷
//!   → 自动建 `remediation_impl` 实现修订单（定向 `dev`，解除禁改码，携带
//!   逐条差距）并挂起源单；子单 `AutoAccept` 落定后经
//!   [`resume_source_after_remediation`] 自动唤醒源单恢复重派。
//! - [`RemediationAction::SpawnEnvironment`]（批4）：可补软件依赖/工具缺席类
//!   环境缺口 → 自动建 `remediation_env` 环境补齐子单并挂起源单，落定后同源
//!   唤醒源单。
//! - [`RemediationAction::AutoReplan`]（批4）：拆解缺陷 / 重规划提案在场 →
//!   走 `board_replan::spawn_safe_auto_replan` 受限自动重规划（仅动未开工
//!   子单与新增项，终态与在途子单绝不触碰）。
//! - [`RemediationAction::NotifyOnly`]（批4）：三通道异步通知（看板评论带
//!   `[awaiting-user]` + 站内 `REMEDIATION_ALERT` 告警卡 + `mail_notify` +
//!   出站告警推送），不冻结其余子单。
//!
//! 同方法无限循环防闸（批5）：[`RemediationLedger`] 持久化每个单据按失败
//! 签名已试过的补救动作——同签名下动作必须逐轮沿阶梯切换，禁止重复空转；
//! 单单派生补救子单硬上限 [`MAX_REMEDIATION_ORDERS_PER_ISSUE`]，试尽即落
//! `NotifyOnly`。安全硬墙（estop / security_denied / token_budget / Freeze /
//! fail-closed）不在本模块射程。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::board::review::BoardReviewDeps;

/// 实现修复补救子单的 origin_type（复用 `nemesis-board` 单一真相源）。
pub(crate) const REMEDIATION_IMPL_ORIGIN_TYPE: &str = nemesis_board::REMEDIATION_IMPL_ORIGIN_TYPE;

/// 环境补齐补救子单的 origin_type（复用 `nemesis-board` 单一真相源）。
pub(crate) const REMEDIATION_ENV_ORIGIN_TYPE: &str = nemesis_board::REMEDIATION_ENV_ORIGIN_TYPE;

/// 非阻塞异步通知评论标记（批4 NotifyOnly 契约标记）。
pub(crate) const AWAITING_USER_TAG: &str = "[awaiting-user]";

/// 单源单累计派生补救子单硬上限（防签名抖动无限建单，批5 保险丝）。
pub(crate) const MAX_REMEDIATION_ORDERS_PER_ISSUE: usize = 4;

/// 缺口四分类（PLAN §三）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GapClass {
    /// 拆解缺陷：重规划提案在场（拆解曾被质疑且未被人工消费）。
    Plan,
    /// 实现缺陷需修码：源单约束禁改码 × 评审差距归类实现类（NB-59 型
    /// 「禁改码 + 需修码」死锁）。
    Implementation,
    /// 执行环境能力缺口：worker 循环声明 / 挑战受理史（NB-30/53 型物理缺口
    /// 或软件依赖缺席）。
    Environment,
    /// 组织内矛盾兜底分类（决议二 2026-12-05 重定义）：归不出结构性缺口
    /// 类型 = 判据/路线层面无法定位，沿升级阶梯上溯（修判据 → 受限重规划
    /// → 项目级推倒重来 → 烧尽冻结），**不再**「等人裁决」。
    Authority,
}

impl GapClass {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            GapClass::Plan => "plan",
            GapClass::Implementation => "implementation",
            GapClass::Environment => "environment",
            GapClass::Authority => "authority",
        }
    }

    /// 中文标签（升级报告评论用）。
    pub(crate) fn label(&self) -> &'static str {
        match self {
            GapClass::Plan => "拆解缺陷",
            GapClass::Implementation => "实现缺陷",
            GapClass::Environment => "执行环境能力缺口",
            GapClass::Authority => "判据/路线不可定位（升级阶梯）",
        }
    }
}

/// 环境缺口可补性子分型（批2 vs 批4 分流）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnvRemedy {
    /// 拓扑不可补的物理/OS/显示硬件边界（如 100% 缩放上限、Win32/RDP 拒绝）→
    /// 优先 `AmendAcceptance`（过幅度闸）。
    PhysicalLimit,
    /// 拓扑可补的软件依赖/工具/配置缺席（如 command not found / 缺依赖）→
    /// 优先 `SpawnEnvironment` 建环境补齐单。
    Fixable,
}

/// 零停车补救六动作（PLAN §三 + 决议二升级阶梯末端）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemediationAction {
    AmendAcceptance,
    SpawnImplementation,
    SpawnEnvironment,
    AutoReplan,
    /// 项目级推倒重来（重新拆解；决议二升级阶梯 ③ 级，仅
    /// `execute_escalation_ladder` 使用——受限动作阶梯不供给）。
    ProjectReplan,
    /// 判据修订被幅度闸拒绝（结构性拒绝：差距幅度超修订上限是单据属性，
    /// 不随签名/轮次变化）——持久化入账，后续阶梯进入直接跳过修订级，
    /// 不再逐轮重烧幅度闸（BUG 2026-12-05 自毒循环次生缺陷一）。
    /// 仅作 ledger 记账词，永不作为候选动作出现。
    AmendRejected,
    NotifyOnly,
}

impl RemediationAction {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            RemediationAction::AmendAcceptance => "amend_acceptance",
            RemediationAction::SpawnImplementation => "spawn_implementation",
            RemediationAction::SpawnEnvironment => "spawn_environment",
            RemediationAction::AutoReplan => "auto_replan",
            RemediationAction::ProjectReplan => "project_replan",
            RemediationAction::AmendRejected => "amend_rejected",
            RemediationAction::NotifyOnly => "notify_only",
        }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            RemediationAction::AmendAcceptance => "修订验收（修订单回路）",
            RemediationAction::SpawnImplementation => "自动派生实现修订单",
            RemediationAction::SpawnEnvironment => "自动派生环境补齐单",
            RemediationAction::AutoReplan => "受限自动重规划",
            RemediationAction::ProjectReplan => "项目级推倒重来（重新拆解）",
            RemediationAction::AmendRejected => "判据修订被拒（幅度闸，入账不重试）",
            RemediationAction::NotifyOnly => "三通道异步通知（不阻塞主链）",
        }
    }

    /// 是否属于「派生新子单」类动作（受 [`MAX_REMEDIATION_ORDERS_PER_ISSUE`] 约束）。
    pub(crate) fn spawns_order(&self) -> bool {
        matches!(
            self,
            RemediationAction::AmendAcceptance
                | RemediationAction::SpawnImplementation
                | RemediationAction::SpawnEnvironment
        )
    }
}

/// 补救执行结果（调用方据此决定是否继续重派或结束本拍）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemediationOutcome {
    /// 源头补救已落地并接管源单（例如已建修订单/实现单/环境单并挂起源单
    /// Blocked）——调用方清 `fail_streaks` 后直接 `return Ok(true)`，不再重派。
    ActionTaken {
        action: RemediationAction,
        detail: String,
    },
    /// 已发升级报告（或已拉起受限重规划），调用方继续走常规重派流转。
    ContinueRedispatch,
    /// 动作阶梯已穷尽或触发非阻塞三通道异步通知——结束本拍且不冻结其余子单。
    NotifyNonBlocking,
    /// 决议二升级阶梯烧尽（`Freeze{EscalationExhausted}`）：本变体只是
    /// 「阶梯烧尽」的事实标记（2026-12-08 流程恢复后终局收口内核退役）
    /// ——终局决定权上移给调用方（director_takeover_or_close：先总监
    /// 审视，Infeasible/Exhausted → 停车转人工，单子停「验收中」等裁决）。
    EscalationFrozen { detail: String },
}

/// 源单禁改码约束关键词（NB-59 型死锁信号：「不得修改生产源码」「只读黑盒」等）。
const FORBID_CODE_CHANGE_KEYS: &[&str] = &[
    "不得修改",
    "禁止修改",
    "不要修改",
    "生产源码",
    "禁改",
    "只读验证",
    "只读黑盒",
];

/// 评审差距/卡点实现类关键词（代码/产品缺陷归因）。与
/// `source_forbids_code_change` 双闸同真才归 `Implementation`，防误归。
const IMPLEMENTATION_GAP_KEYS: &[&str] = &[
    "实现缺陷",
    "实现错误",
    "代码缺陷",
    "产品缺陷",
    "源码缺陷",
    "逻辑错误",
    "代码 bug",
    "实现 bug",
    "需修改代码",
    "需要修改代码",
    "转实现任务",
    "修改源码",
];

/// 物理/硬件/OS 不可补环境限制关键词（区分于可补软件依赖缺失）。
/// 标准有效性闸批 5 扩展：管理员权限墙 / 防火墙·网络隔离 / 缺 Linux
/// 环境 / 缺 GPU（计算器9 NB-16 实录形态：ADMIN=NO 装不了防火墙重跑）。
const PHYSICAL_LIMIT_KEYS: &[&str] = &[
    "显示设备",
    "DisplayConfig",
    "最大缩放",
    "maximum 为 100%",
    "150%",
    "200%",
    "Win32 错误",
    "RDP",
    "无头",
    "headless",
    "物理限制",
    "硬件不支持",
    "不支持切换",
    "无法切换",
    "无法生成",
    "只提供 100%",
    "物理显示",
    "物理环境",
    // ---- 批 5 扩展（宿主权限/网络/OS/GPU 墙）----
    "ADMIN=NO",
    "无管理员权限",
    "需要管理员权限",
    "管理员拒绝",
    "UAC",
    "防火墙",
    "网络隔离",
    "无法联网",
    "无 Linux 环境",
    "无 Linux",
    "无 GPU",
    "GPU 不可用",
];

/// 受阻上下文声明标记（标准有效性闸批 5）：物理限制关键词**仅限已声明
/// 受阻的上下文**消费——四形态 = 挑战块 / worker 循环声明 /
/// `dev_blocked` 评估值 / `BLOCKED` 测试结论。防误伤：普通交付/编译
/// 报错里的「防火墙」「150%」等词不构成环境实证（例如产品本身就是
/// 防火墙管理工具，PASS 证据里必然出现该词）。
const BLOCKED_CONTEXT_MARKERS: &[&str] =
    &["<CHALLENGE>", "REDISPATCH_LOOP", "dev_blocked", "BLOCKED"];

/// 可补软件依赖/工具/配置缺失关键词（导向 `SpawnEnvironment`）。
const FIXABLE_ENV_KEYS: &[&str] = &[
    "command not found",
    "not found",
    "未安装",
    "缺少依赖",
    "缺失依赖",
    "缺失工具",
    "No module named",
    "找不到命令",
    "环境未配置",
    "missing tool",
    "missing dependency",
    "port in use",
    "端口被占用",
];

/// 核心验收未达成/崩坏一票否决词（幅度闸防线：有此词且无已通过条目时
/// 严禁修订放行）。
const CORE_FAILURE_KEYS: &[&str] = &[
    "编译失败",
    "测试全败",
    "核心功能未实现",
    "0 通过",
    "无法启动",
    "全部失败",
];

/// 能力边界已达成的诚实证据关键词（幅度闸放行必要信号之一）。
const PASSED_EVIDENCE_KEYS: &[&str] = &[
    "稳定通过",
    "已通过",
    "全部通过",
    "全通过",
    "全过",
    "验证通过",
    "全部 PASS",
    "全 PASS",
    "passed",
    "verified",
];

/// 归类信号（全部来自既有系统证据面，零新增采集设施）。
#[derive(Debug, Clone, Default)]
pub(crate) struct GapSignals {
    /// worker 循环声明文本（REDISPATCH_LOOP marker / 挑战关闭态声明）。
    pub loop_declared: Option<String>,
    /// 挑战受理史非空（修订单链在账 或 `challenge_accepted` 决策审计行在账）。
    pub challenge_history: bool,
    /// 源单约束禁改码（描述/验收标准含禁改关键词）。
    pub source_forbids_code_change: bool,
    /// 评审差距/卡点归类实现类。
    pub gap_mentions_implementation: bool,
    /// 重规划提案评论在场（拆解曾被质疑）。
    pub replan_proposal_present: bool,
}

/// 缺口归类（纯函数）。判定顺序（PLAN §三定稿）：
/// Plan > Implementation > Environment > Authority。
pub(crate) fn classify_gap(s: &GapSignals) -> GapClass {
    if s.replan_proposal_present {
        GapClass::Plan
    } else if s.source_forbids_code_change && s.gap_mentions_implementation {
        GapClass::Implementation
    } else if s.loop_declared.is_some() || s.challenge_history {
        GapClass::Environment
    } else {
        GapClass::Authority
    }
}

/// 源单禁改码约束判定（描述 + 验收标准文本扫描）。
pub(crate) fn source_forbids_code_change(issue_text: &str) -> bool {
    FORBID_CODE_CHANGE_KEYS
        .iter()
        .any(|k| issue_text.contains(k))
}

/// 评审差距实现类判定。
pub(crate) fn gap_mentions_implementation(gap_text: &str) -> bool {
    IMPLEMENTATION_GAP_KEYS.iter().any(|k| gap_text.contains(k))
}

/// 环境缺口可补性判定（纯函数）：物理限制优先，次之软件依赖可补，
/// 均不命中保守判 `PhysicalLimit`（后续再经幅度闸把关，不盲建环境单）。
pub(crate) fn classify_environment_remedy(evidence_text: &str) -> EnvRemedy {
    if PHYSICAL_LIMIT_KEYS
        .iter()
        .any(|k| evidence_text.contains(k))
    {
        EnvRemedy::PhysicalLimit
    } else if FIXABLE_ENV_KEYS.iter().any(|k| evidence_text.contains(k)) {
        EnvRemedy::Fixable
    } else {
        EnvRemedy::PhysicalLimit
    }
}

/// 宿主不可补环境实证识别（标准有效性闸批 5 单一入口）：文本处于已声明
/// 受阻上下文（[`BLOCKED_CONTEXT_MARKERS`]）且命中至少一条
/// [`PHYSICAL_LIMIT_KEYS`] → 返回首个命中词。否则 `None`——调用方按
/// 「无可识别环境实证」保守处理（情况 B 形态停车，不进自动修订：修订
/// 幅度闸本就拒绝无边界证据的修订，此处提前分流保持口径一致）。
pub(crate) fn match_unfixable_host_env(text: &str) -> Option<&'static str> {
    if !BLOCKED_CONTEXT_MARKERS.iter().any(|m| text.contains(m)) {
        return None;
    }
    PHYSICAL_LIMIT_KEYS
        .iter()
        .copied()
        .find(|k| text.contains(*k))
}

/// 用户原话确定性探针表（标准有效性闸批 5 拍板 3 双保险第一层）：
/// 物理限制词 → 用户原始需求文本中的确定性命中词（大小写不敏感
/// contains）。命中 =「用户原话明确要求了该环境条件」→ 情况 B 停车交人，
/// **绝不进自动修订**（用户需求主权）；未命中 ≠ 用户没提——转由修订单
/// LLM 复核（意图锚护栏）兜底（情况 A）。键必须与 [`PHYSICAL_LIMIT_KEYS`]
/// 条目精确同名（`match_unfixable_host_env` 返回值查表）。
const HOST_ENV_ORIGIN_PROBES: &[(&str, &[&str])] = &[
    ("防火墙", &["防火墙", "firewall"]),
    (
        "网络隔离",
        &["网络隔离", "隔离网络", "内网", "离网", "air-gap", "air gap"],
    ),
    ("无法联网", &["联网", "外网", "internet", "在线"]),
    ("无 Linux 环境", &["linux"]),
    ("无 Linux", &["linux"]),
    ("无 GPU", &["gpu", "显卡", "cuda"]),
    ("GPU 不可用", &["gpu", "显卡", "cuda"]),
    ("ADMIN=NO", &["管理员", "admin", "提权", "uac"]),
    ("无管理员权限", &["管理员", "admin", "提权", "uac"]),
    ("需要管理员权限", &["管理员", "admin", "提权", "uac"]),
    ("管理员拒绝", &["管理员", "admin", "提权", "uac"]),
    ("UAC", &["管理员", "admin", "提权", "uac"]),
];

/// 用户原话确定性命中判定（纯函数，批 5 拍板 3）：`matched_key` =
/// [`match_unfixable_host_env`] 返回的物理限制词；`user_origin_text` =
/// 父单/项目伞单原始需求文本合流（描述 + 验收标准）。大小写不敏感
///（win/linux/GPU 大小写混写是常态）。
pub(crate) fn user_origin_hits_host_env(matched_key: &str, user_origin_text: &str) -> bool {
    let lower = user_origin_text.to_lowercase();
    HOST_ENV_ORIGIN_PROBES
        .iter()
        .filter(|(key, _)| *key == matched_key)
        .flat_map(|(_, probes)| probes.iter())
        .any(|p| lower.contains(&p.to_lowercase()))
}

/// 幅度闸裁决结果（批2 核心防线）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScopeGuardVerdict {
    /// 放行修订：已达成能力边界证据与不可补物理边界证据均在场。
    Allow { passed_evidence: String },
    /// 拒绝：核心验收未达成（无通过条目/无诚实通过证据，或伴核心崩坏词）——
    /// 严禁用修订放行未完成的核心工作。
    RejectCoreNotMet { reason: String },
    /// 拒绝：缺少具体不可补的物理/环境限制证据（防把泛泛失败误改需求）。
    RejectNoBoundaryEvidence { reason: String },
}

/// 修订幅度闸（纯函数，PLAN §三 1 铁律）：
/// 1. 若评审有结构化 `criteria` 且至少 1 条 `Pass` → 视为已达成能力边界有证；
///    否则检查证据文本是否含诚实通过信号且无核心崩坏一票否决词；两者皆无 →
///    [`ScopeGuardVerdict::RejectCoreNotMet`]。
/// 2. 证据文本必须命中至少一条不可补物理/环境限制信号（[`PHYSICAL_LIMIT_KEYS`]），
///    否则 [`ScopeGuardVerdict::RejectNoBoundaryEvidence`]。
pub(crate) fn evaluate_amendment_scope_guard(
    output: &nemesis_board::ReviewOutput,
    delivery_text: &str,
    loop_note: Option<&str>,
) -> ScopeGuardVerdict {
    let mut blob = String::new();
    blob.push_str(delivery_text);
    if let Some(note) = loop_note {
        blob.push('\n');
        blob.push_str(note);
    }
    if !output.gap.trim().is_empty() {
        blob.push('\n');
        blob.push_str(&output.gap);
    }
    for r in &output.reasons {
        blob.push('\n');
        blob.push_str(r);
    }

    let has_core_failure = CORE_FAILURE_KEYS.iter().any(|k| blob.contains(k));
    let passed_criteria: Vec<String> = output
        .criteria
        .iter()
        .filter(|c| c.verdict == nemesis_board::ReviewVerdict::Pass)
        .map(|c| c.criterion.clone())
        .collect();

    let passed_evidence = if !passed_criteria.is_empty() {
        format!("已通过验收条：{}", passed_criteria.join("；"))
    } else if !has_core_failure {
        if let Some(hit) = PASSED_EVIDENCE_KEYS.iter().find(|k| blob.contains(**k)) {
            format!("交付与评审记录证实边界内已达成（命中证据：{hit}）")
        } else {
            return ScopeGuardVerdict::RejectCoreNotMet {
                reason: "缺少已达成能力边界的诚实通过证据（无 PASS 条目且无边界通过记录），禁止通过修订放行".to_string(),
            };
        }
    } else {
        return ScopeGuardVerdict::RejectCoreNotMet {
            reason: "检测到核心功能未达成/崩坏信号且无通过验收条，禁止通过修订放行".to_string(),
        };
    };

    let matched_physical: Vec<&str> = PHYSICAL_LIMIT_KEYS
        .iter()
        .copied()
        .filter(|k| blob.contains(*k))
        .collect();
    if matched_physical.is_empty() {
        return ScopeGuardVerdict::RejectNoBoundaryEvidence {
            reason: "未检测到具体不可补物理/环境边界证据，暂不触发验收修订".to_string(),
        };
    }

    ScopeGuardVerdict::Allow { passed_evidence }
}

/// 合成 `ChallengeBlock`（批2）：对齐 `challenge.rs` 规范（`issue:<NB-N>` +
/// 原始文本 SHA-256 + 能力边界证据 + 收窄修订 proposal），直接喂给既有
/// `amendment::accept_and_create_amendment_order` 全自动修订回路。
pub(crate) fn synthesize_amendment_challenge(
    issue: &nemesis_board::Issue,
    output: &nemesis_board::ReviewOutput,
    loop_note: Option<&str>,
    passed_evidence: &str,
) -> nemesis_board::ChallengeBlock {
    let mut issue_text = issue.description.clone();
    issue_text.push('\n');
    issue_text.push_str(issue.acceptance_criteria.as_deref().unwrap_or(""));
    let text_hash = nemesis_board::text_hash_of(issue_text.as_bytes());

    let gap_summary = nemesis_board::render_gap_with_criteria(output);
    let mut evidence = format!("能力边界达成证据：{passed_evidence}");
    if let Some(note) = loop_note {
        evidence.push_str(&format!("\n执行方卡点声明：{note}"));
    }
    if !gap_summary.trim().is_empty() {
        evidence.push_str(&format!(
            "\n评审未通过项：{}",
            super::amendment::clipped(&gap_summary, 360)
        ));
    }

    let blocker_brief = loop_note
        .map(|n| super::amendment::clipped(n, 160))
        .unwrap_or_else(|| super::amendment::clipped(&gap_summary, 160));
    let proposal = format!(
        "在保留已达成核心验收项不变的前提下，将 {} 中超出当前物理执行环境能力边界的验收子项（{blocker_brief}）修订为当前环境可达的验证口径（不得放宽核心功能要求）",
        issue.number
    );

    nemesis_board::ChallengeBlock {
        challenge_type: nemesis_board::ChallengeType::RequirementConflict,
        constraints: vec![nemesis_board::ChallengeConstraint {
            source: format!("issue:{}", issue.number),
            text_hash,
            evidence: super::amendment::clipped(&evidence, 700),
        }],
        proposal,
    }
}

/// 补救动作阶梯（纯函数，批5 动作逐轮切换的真值表）。
/// - 物理/硬件不可补环境限制（`PhysicalLimit`）：先过幅度闸尝试 `AmendAcceptance`
///   修订不可达验收子项，不行再 `AutoReplan`，绝不盲建环境补齐单去「装硬件」；
/// - 可补软件依赖/工具缺失（`Fixable`）：先建 `SpawnEnvironment` 环境补齐子单，
///   不行再切 `AmendAcceptance` / `AutoReplan`；
/// - 实现缺陷（`Implementation`）：建 `SpawnImplementation`（定向 dev，解除禁改码）；
/// - 拆解缺陷（`Plan`）：先 `AutoReplan` 受限重规划，再 `AmendAcceptance`。
pub(crate) fn action_ladder(gap: GapClass, env_remedy: EnvRemedy) -> &'static [RemediationAction] {
    match (gap, env_remedy) {
        (GapClass::Environment, EnvRemedy::PhysicalLimit) => &[
            RemediationAction::AmendAcceptance,
            RemediationAction::AutoReplan,
            RemediationAction::NotifyOnly,
        ],
        (GapClass::Environment, EnvRemedy::Fixable) => &[
            RemediationAction::SpawnEnvironment,
            RemediationAction::AmendAcceptance,
            RemediationAction::AutoReplan,
            RemediationAction::NotifyOnly,
        ],
        (GapClass::Implementation, _) => &[
            RemediationAction::SpawnImplementation,
            RemediationAction::AutoReplan,
            RemediationAction::NotifyOnly,
        ],
        (GapClass::Plan, _) => &[
            RemediationAction::AutoReplan,
            RemediationAction::AmendAcceptance,
            RemediationAction::NotifyOnly,
        ],
        (GapClass::Authority, _) => &[RemediationAction::NotifyOnly],
    }
}

/// 依据动作阶梯 + 同签名已试动作 + 累计派生单上限，返回剩余有序候选动作
/// （纯函数，批5 同方法无限循环防闸）。
pub(crate) fn pick_candidate_actions(
    gap: GapClass,
    env_remedy: EnvRemedy,
    tried_for_sig: &[&str],
    orders_spawned: usize,
) -> Vec<RemediationAction> {
    let mut out: Vec<RemediationAction> = action_ladder(gap, env_remedy)
        .iter()
        .copied()
        .filter(|a| !tried_for_sig.contains(&a.as_str()))
        // 幅度闸曾拒绝（amend_rejected 在账）→ 修订路径结构性烧毁，
        // 不再作为候选重试（拒绝是单据属性，换签名也不会通过）。
        .filter(|a| {
            !(*a == RemediationAction::AmendAcceptance
                && tried_for_sig.contains(&RemediationAction::AmendRejected.as_str()))
        })
        .filter(|a| !a.spawns_order() || orders_spawned < MAX_REMEDIATION_ORDERS_PER_ISSUE)
        .collect();
    if out.is_empty() {
        out.push(RemediationAction::NotifyOnly);
    }
    out
}

/// 补救子单判定（单一真相源：`remediation_impl` 或 `remediation_env`）。
pub(crate) fn is_remediation_subissue(issue: &nemesis_board::Issue) -> bool {
    issue.origin.as_ref().is_some_and(|o| {
        o.origin_type == REMEDIATION_IMPL_ORIGIN_TYPE
            || o.origin_type == REMEDIATION_ENV_ORIGIN_TYPE
    })
}

/// 实现修订单职能选择（源单已是 dev 族则继承具体专业，否则定向 `"dev"`）。
pub(crate) fn pick_impl_profession(source: &nemesis_board::Issue) -> String {
    match source.required_profession.as_deref() {
        Some(p) if p == "dev" || p.starts_with("dev:") => p.to_string(),
        _ => "dev".to_string(),
    }
}

/// 剥离 assisted 建议评论开头的 `@mention ` 前缀（与 `board_replan` 同口径）。
fn strip_leading_mention(content: &str) -> &str {
    if let Some((_, rest)) = content.strip_prefix('@').and_then(|s| s.split_once(' ')) {
        return rest;
    }
    content
}

/// 信号收集（IO 面：store 评论 + 挑战链账本 + 单据文本 + 评审差距 + 卡点）。
/// `loop_declared` 由调用方传入（marker 臂有 marker 文本；决策表路径 None）。
pub(crate) fn collect_gap_signals(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    output: &nemesis_board::ReviewOutput,
    comments: &[nemesis_board::Comment],
    loop_declared: Option<String>,
) -> GapSignals {
    let issue_text = format!(
        "{}\n{}",
        issue.description,
        issue.acceptance_criteria.as_deref().unwrap_or("")
    );
    let mut gap_blob = nemesis_board::render_gap_with_criteria(output);
    if let Some(note) = loop_declared.as_deref() {
        gap_blob.push('\n');
        gap_blob.push_str(note);
    }
    for r in &output.reasons {
        gap_blob.push('\n');
        gap_blob.push_str(r);
    }
    let has_chain_history = !nemesis_board::ChallengeChainLedger::load(&deps.workspace)
        .chains_for(issue.id)
        .is_empty();
    // 修订单受理史（批 4 决策审计派生：`challenge_accepted` 活动行为准，
    // 「📋 挑战受理」评论只留人读，不再被机器消费）。
    let has_challenge_accept_history = deps
        .store
        .has_auto_decide(issue.id, nemesis_board::CHALLENGE_ACCEPTED)
        .unwrap_or(false);
    GapSignals {
        loop_declared,
        challenge_history: has_chain_history || has_challenge_accept_history,
        source_forbids_code_change: source_forbids_code_change(&issue_text),
        gap_mentions_implementation: gap_mentions_implementation(&gap_blob),
        replan_proposal_present: comments.iter().any(|c| {
            c.ctype == nemesis_board::CommentType::System
                && strip_leading_mention(&c.content)
                    .starts_with(nemesis_board::replan::PROPOSAL_COMMENT_PREFIX)
        }),
    }
}

// ---------------------------------------------------------------------------
// 批5：动作逐轮切换持久化账本（remediation_history.json）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RemediationRecord {
    pub action: String,
    pub signature: String,
    pub round: u64,
    #[serde(default)]
    pub order_number: Option<String>,
    pub ts: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LedgerFile {
    #[serde(default)]
    issues: HashMap<String, Vec<RemediationRecord>>,
}

/// 零停车补救历史账本（`{workspace}/board/remediation_history.json`）。
/// 每次写入前重读合并单 issue 条目 + `write_file_atomic` 原子落盘，避免
/// 多单并行评审互踩（对齐 `fail_streak.rs` 纪律）。
pub(crate) struct RemediationLedger {
    path: PathBuf,
    data: LedgerFile,
}

impl RemediationLedger {
    pub(crate) fn load(workspace: &Path) -> Self {
        let path = workspace.join("board").join("remediation_history.json");
        let data = match std::fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|e| {
                warn!("[BoardReview] remediation_history.json 解析失败，按空账本处理：{e}");
                LedgerFile::default()
            }),
            Err(_) => LedgerFile::default(),
        };
        Self { path, data }
    }

    pub(crate) fn tried_actions_for(&self, issue_id: i64, signature: &str) -> Vec<&str> {
        let key = issue_id.to_string();
        self.data
            .issues
            .get(&key)
            .map(|recs| {
                recs.iter()
                    .filter(|r| r.signature == signature)
                    .map(|r| r.action.as_str())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn orders_spawned_count(&self, issue_id: i64) -> usize {
        let key = issue_id.to_string();
        self.data
            .issues
            .get(&key)
            .map(|recs| {
                recs.iter()
                    .filter(|r| {
                        matches!(
                            r.action.as_str(),
                            "amend_acceptance" | "spawn_implementation" | "spawn_environment"
                        )
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    /// 议题级跨签名动作计数（决议二升级阶梯预算构造用）：升级阶梯预算是
    /// **单据级**而非签名级——失败签名换形（每轮差距形态不同）不得重置阶梯，
    /// 否则换形攻击让修判据/重规划预算永烧不尽。[`Self::tried_actions_for`]
    /// 的防同方法循环语义（按签名过滤）保持不变，两套口径并存各司其职。
    pub(crate) fn count_actions_for(&self, issue_id: i64, action: &str) -> usize {
        let key = issue_id.to_string();
        self.data
            .issues
            .get(&key)
            .map(|recs| recs.iter().filter(|r| r.action == action).count())
            .unwrap_or(0)
    }

    pub(crate) fn record(
        &mut self,
        issue_id: i64,
        action: RemediationAction,
        signature: &str,
        round: u64,
        order_number: Option<String>,
    ) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let entry = RemediationRecord {
            action: action.as_str().to_string(),
            signature: signature.to_string(),
            round,
            order_number,
            ts: now,
        };
        // 重读磁盘合并本单条目，避免并行写互踩。
        if let Ok(raw) = std::fs::read_to_string(&self.path)
            && let Ok(disk) = serde_json::from_str::<LedgerFile>(&raw)
        {
            self.data = disk;
        }
        self.data
            .issues
            .entry(issue_id.to_string())
            .or_default()
            .push(entry);
        self.save();
    }

    fn save(&self) {
        let path_str = self.path.to_string_lossy();
        if let Ok(json) = serde_json::to_string_pretty(&self.data)
            && let Err(e) =
                nemesis_utils::file::write_file_atomic(path_str.as_ref(), json.as_bytes(), 0o600)
        {
            warn!("[BoardReview] remediation_history.json 原子落盘失败（不阻塞主链）：{e}");
        }
    }
}

// ---------------------------------------------------------------------------
// 批4：三通道异步通知（NotifyOnly / 升级告警共用）
// ---------------------------------------------------------------------------

/// 三通道异步通知（Dashboard 站内通知铃铛 + mail 邮件通知 + 出站告警推送）。
/// 全部通道均为 best-effort（失败只 WARN），绝不阻塞主链。
pub(crate) fn emit_remediation_alert(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    gap: GapClass,
    action: RemediationAction,
    detail: &str,
) {
    let summary = format!(
        "{} [{}] {}：{}",
        issue.number,
        gap.label(),
        action.label(),
        super::amendment::clipped(detail, 240)
    );
    // 通道 1：Dashboard 站内通知收件箱（REMEDIATION_ALERT）。
    if let Err(e) = deps.store.notify_dispatch_event(
        issue.id,
        nemesis_board::notification_kind::REMEDIATION_ALERT,
        &summary,
    ) {
        warn!(
            "[BoardReview] issue {} 站内告警通知写入失败（不阻塞）：{e}",
            issue.number
        );
    }
    // 通道 2：mail 邮件通知（notify.on 含 "board_upgrade" 时异步发送，未配静默 no-op）。
    let subject = format!(
        "[NemesisBot 看板升级] {} · {}（{}）",
        issue.number,
        gap.label(),
        action.label()
    );
    let body = format!(
        "看板任务 {}（{}）触发零停车升级行动链：\n\
         - 缺口归类：{}\n\
         - 执行动作：{}\n\
         - 摘要：{}\n\n\
         说明：主链不因本通知阻塞；如需人工介入请前往看板查看本单详情。",
        issue.number,
        issue.title,
        gap.label(),
        action.label(),
        detail
    );
    crate::mail::mail_notify::try_notify("board_upgrade", &subject, &body);
    // 通道 3：出站告警推送（复用 PARK_NOTIFY_HOOK，未配置诚实 no-op）。
    super::notify::emit_park_notice(
        &deps.home,
        &super::notify::ParkNotice {
            issue_number: issue.number.clone(),
            issue_id: issue.id,
            stop_kind: "remediate_notify_only",
            suggested_action: "async_review",
            hint: summary,
            resume_entry: format!(
                "看板查看 {}（本通知为异步提醒，主链继续流转不阻塞）",
                issue.number
            ),
        },
    );
}

// ---------------------------------------------------------------------------
// 统一补救上下文与五动作执行体
// ---------------------------------------------------------------------------

/// 零停车补救执行上下文（收拢入参，保持签名清晰）。
pub(crate) struct RemediationContext<'a> {
    pub deps: &'a BoardReviewDeps,
    pub cfg: &'a nemesis_config::BoardFlagConfig,
    pub issue: &'a nemesis_board::Issue,
    pub output: &'a nemesis_board::ReviewOutput,
    pub comments: &'a [nemesis_board::Comment],
    pub reviewer: &'a nemesis_board::Actor,
    pub human_mention: &'a str,
    pub round: u64,
    pub worker_report: &'a str,
    pub signature: &'a str,
    pub loop_note: Option<&'a str>,
}

/// 批2：`AmendAcceptance` 尝试——前置检查 → 幅度闸 → 合成 `ChallengeBlock` →
/// 复用 `amendment::accept_and_create_amendment_order` 全自动修订单回路。
/// 返回 `Ok(Some(order_number))` = 修订单已建并挂起源单；`Ok(None)` =
/// 前置不满足或幅度闸拒绝（交调用方切阶梯下一动作）。
/// `gap` = 缺口归类（评论/审计/通知口径）——动作阶梯按实际分类传入；
/// 升级阶梯传 `GapClass::Authority`（不再硬编码 Environment）。
fn try_amend_acceptance(
    ctx: &RemediationContext<'_>,
    gap: GapClass,
) -> Result<Option<String>, String> {
    if ctx.deps.estop.is_engaged()
        || !ctx.cfg.challenge.enabled
        || super::amendment::is_amendment_order(ctx.issue)
        || is_remediation_subissue(ctx.issue)
    {
        return Ok(None);
    }
    let ledger = nemesis_board::ChallengeChainLedger::load(&ctx.deps.workspace);
    if ledger.active_chain_for(ctx.issue.id).is_some() {
        return Ok(None);
    }
    if ctx.cfg.challenge.max_chains_per_project > 0 && ctx.issue.project_id.is_some() {
        let project_terminal = ledger
            .all_chains()
            .into_iter()
            .filter(|c| c.is_terminal())
            .filter(|c| {
                ctx.deps
                    .store
                    .get_issue(c.source_issue_id)
                    .ok()
                    .and_then(|i| i.project_id)
                    == ctx.issue.project_id
            })
            .count() as u32;
        if project_terminal >= ctx.cfg.challenge.max_chains_per_project {
            return Ok(None);
        }
    }

    let passed_evidence = match evaluate_amendment_scope_guard(
        ctx.output,
        ctx.worker_report,
        ctx.loop_note,
    ) {
        ScopeGuardVerdict::Allow { passed_evidence } => passed_evidence,
        ScopeGuardVerdict::RejectCoreNotMet { reason }
        | ScopeGuardVerdict::RejectNoBoundaryEvidence { reason } => {
            let _ = ctx.deps.store.add_comment(nemesis_board::NewComment {
                issue_id: ctx.issue.id,
                author: nemesis_board::Actor::system("board-review"),
                content: format!(
                    "ℹ 零停车幅度闸拦截 AmendAcceptance：{reason}——不修订验收，继续尝试下一补救动作。"
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            });
            info!(
                "[BoardReview] issue {} AmendAcceptance 幅度闸拒绝：{reason}",
                ctx.issue.number
            );
            return Ok(None);
        }
    };

    let block =
        synthesize_amendment_challenge(ctx.issue, ctx.output, ctx.loop_note, &passed_evidence);
    match super::amendment::accept_and_create_amendment_order(ctx.deps, ctx.issue, &block) {
        Ok(order_number) => {
            let comment = format!(
                "{}⏫ 零停车升级行动（缺口归类：{} · 动作：{}）\n\n\
                 幅度闸已核验（{passed_evidence}），评审链已自动合成修订挑战并创建修订单 **{order_number}** \
                 派发修订专家处理；修订评审通过后本单自动恢复重派，无需人工等待。",
                ctx.human_mention,
                gap.label(),
                RemediationAction::AmendAcceptance.label()
            );
            ctx.deps
                .store
                .add_comment(nemesis_board::NewComment {
                    issue_id: ctx.issue.id,
                    author: ctx.reviewer.clone(),
                    content: comment,
                    parent_id: None,
                    ctype: nemesis_board::CommentType::Comment,
                })
                .map_err(|e| format!("AmendAcceptance 升级评论写入失败：{e}"))?;
            super::record_auto_decide(
                ctx.deps,
                ctx.issue.id,
                "remediate",
                ctx.output.verdict.as_str(),
                serde_json::json!({
                    "round": ctx.round,
                    "gap_class": gap.as_str(),
                    "action": RemediationAction::AmendAcceptance.as_str(),
                    "order": order_number,
                    "passed_evidence": passed_evidence,
                    "loop_note": ctx.loop_note,
                    "reasons": super::render_reasons(&ctx.output.reasons),
                }),
            );
            emit_remediation_alert(
                ctx.deps,
                ctx.issue,
                gap,
                RemediationAction::AmendAcceptance,
                &format!("已自动创建修订单 {order_number} 修订不可达验收子项"),
            );
            Ok(Some(order_number))
        }
        Err(e) => {
            warn!(
                "[BoardReview] issue {} AmendAcceptance 建修订单失败，降级下一动作：{e}",
                ctx.issue.number
            );
            Ok(None)
        }
    }
}

// ---------------------------------------------------------------------------
// 决议二升级阶梯（2026-12-05 拍板「不允许有人裁」；批2 接线）
// ---------------------------------------------------------------------------

/// 升级阶梯执行体：判据不可判定（`GapClass::Authority` 兜底 / UNSURE 域
/// 停车臂）沿职能阶梯上溯——
///
/// ① 产品级修判据（`AmendAcceptance`，复用修订单回路 + 幅度闸）
/// ② 烧尽/被拒 → 架构级受限重规划（换实现路线，`spawn_safe_auto_replan`）
/// ③ 仍败 → **项目级推倒重来收人工闸**（刀4，2026-12-07）：冻结 + 决策
///    请求（[`freeze_project_replan_gate`]），admin 评论含
///    [`TEARDOWN_APPROVED_MARKER`] 授权后本闸就地放行
///    （`spawn_project_level_replan`，消耗 project 预算）——自动推倒
///    撤销（NB-6 十一轮锚点战争实证：整树 cancelled + 项目假 completed
///    的终局推手；高破坏性主权决策与范围裁剪同语义须人工授权）。
/// ④ project 预算烧尽（授权执行过/置满）→ 冻结 + 三通道异步通知
///    （`Freeze{EscalationExhausted}` → 技术总监审视）。
///
/// `restricted=true` = 仅修判据一级（UNSURE 域停车臂专用）：连续无法定案
/// 是**验证判据**问题、局域于本单，重规划改拆解不修判据；且该调用域下方
/// 无重派波（`ContinueRedispatch` 无人消费），置满 replan/project 预算直达
/// 冻结，防单据滞留。
///
/// 预算从 [`RemediationLedger`] **议题级跨签名**计数构造（换失败签名不重置
/// 阶梯——签名换形不得让预算永烧不尽）；修订上限复用
/// `board.challenge.max_amendment_rounds`（修订单回路同源），重规划/项目级
/// 上限走 `board.escalation.max_replan_rounds` / `max_project_replan_rounds`
/// config 节（缺省与决策表默认相等）。rung 被拒
/// （幅度闸 Reject / 前置未就绪）→ 该级预算置满推进下一级
/// （advance-on-reject）：同一拍内同理由重试同一级是空转，每级至多一拍；
/// 成功的级照常记 1 次（后续阶梯进入按 used 计数烧预算）。重规划类 rung
/// 是 fire-and-forget 起草（预算记账在**发起**时落——任务失败不退预算，
/// at-most-once 语义，诚实边界）。
pub(crate) fn execute_escalation_ladder(
    ctx: &RemediationContext<'_>,
    restricted: bool,
) -> Result<RemediationOutcome, String> {
    use nemesis_board::disposition::{Disposition, GapKind, ReplanScope, decide_disposition};

    let mut ledger = RemediationLedger::load(&ctx.deps.workspace);
    let defaults = nemesis_board::disposition::EscalationState::default();
    // 幅度闸拒绝 = 修订路径结构性烧毁（差距幅度超修订上限是单据属性，
    // 不随签名/轮次变化）：任何一条 amend_rejected 记录 → 修订级直接
    // 置满跳过（BUG 2026-12-05 次生缺陷一根修——此前拒绝不落账，每次
    // 进阶梯都从 0 重烧一遍幅度闸）。成功修订仍按 amend_acceptance
    // 计数烧轮次。
    let amendment_burned =
        ledger.count_actions_for(ctx.issue.id, RemediationAction::AmendRejected.as_str()) > 0;
    let mut esc = nemesis_board::disposition::EscalationState {
        amendment_rounds_used: if amendment_burned {
            ctx.cfg.challenge.max_amendment_rounds
        } else {
            ledger.count_actions_for(ctx.issue.id, RemediationAction::AmendAcceptance.as_str())
                as u32
        },
        max_amendment_rounds: ctx.cfg.challenge.max_amendment_rounds,
        replan_rounds_used: ledger
            .count_actions_for(ctx.issue.id, RemediationAction::AutoReplan.as_str())
            as u32,
        project_replan_rounds_used: ledger
            .count_actions_for(ctx.issue.id, RemediationAction::ProjectReplan.as_str())
            as u32,
        max_replan_rounds: ctx.cfg.escalation.max_replan_rounds,
        max_project_replan_rounds: ctx.cfg.escalation.max_project_replan_rounds,
        ..defaults
    };
    if restricted {
        esc.replan_rounds_used = esc.max_replan_rounds;
        esc.project_replan_rounds_used = esc.max_project_replan_rounds;
    }
    loop {
        match decide_disposition(GapKind::CriterionUndecidable, &esc) {
            Disposition::SpawnOrder {
                kind: nemesis_board::disposition::OrderKind::AmendAcceptance,
            } => {
                if let Some(order_num) = try_amend_acceptance(ctx, GapClass::Authority)? {
                    ledger.record(
                        ctx.issue.id,
                        RemediationAction::AmendAcceptance,
                        ctx.signature,
                        ctx.round,
                        Some(order_num.clone()),
                    );
                    return Ok(RemediationOutcome::ActionTaken {
                        action: RemediationAction::AmendAcceptance,
                        detail: order_num,
                    });
                }
                // 被拒/前置不满足：预算置满推进下一级（同拍内同理由重试同
                // 一级是空转）。拒绝同时持久化（amend_rejected）——下次
                // 阶梯进入构造 EscalationState 时直接跳过修订级，不再逐轮
                // 重烧幅度闸（BUG 2026-12-05：拦截评论 66/70/77 三连的根因）。
                ledger.record(
                    ctx.issue.id,
                    RemediationAction::AmendRejected,
                    ctx.signature,
                    ctx.round,
                    None,
                );
                esc.amendment_rounds_used = esc.max_amendment_rounds;
            }
            Disposition::Replan {
                scope: ReplanScope::Restricted,
            } => {
                if crate::board::replan::spawn_safe_auto_replan(
                    ctx.deps.clone(),
                    ctx.issue.id,
                    "escalation_ladder",
                ) {
                    ledger.record(
                        ctx.issue.id,
                        RemediationAction::AutoReplan,
                        ctx.signature,
                        ctx.round,
                        None,
                    );
                    let comment = format!(
                        "{}⏫ 升级阶梯②级（判据修订已烧尽 · 架构级受限重规划）\n\n\
                         判据/路线矛盾沿职能阶梯上溯：已触发受限自动重规划（仅调整未开工子单\
                         与新增项，终态与在途子单不动）；本单继续流转不停车等待。",
                        ctx.human_mention
                    );
                    ctx.deps
                        .store
                        .add_comment(nemesis_board::NewComment {
                            issue_id: ctx.issue.id,
                            author: ctx.reviewer.clone(),
                            content: comment,
                            parent_id: None,
                            ctype: nemesis_board::CommentType::Comment,
                        })
                        .map_err(|e| format!("升级阶梯②级评论写入失败：{e}"))?;
                    super::record_auto_decide(
                        ctx.deps,
                        ctx.issue.id,
                        "remediate",
                        ctx.output.verdict.as_str(),
                        serde_json::json!({
                            "round": ctx.round,
                            "gap_class": GapClass::Authority.as_str(),
                            "action": RemediationAction::AutoReplan.as_str(),
                            "ladder": "escalation",
                            "reasons": super::render_reasons(&ctx.output.reasons),
                        }),
                    );
                    emit_remediation_alert(
                        ctx.deps,
                        ctx.issue,
                        GapClass::Authority,
                        RemediationAction::AutoReplan,
                        "升级阶梯②级：已触发受限自动重规划，主链继续流转",
                    );
                    return Ok(RemediationOutcome::ContinueRedispatch);
                }
                esc.replan_rounds_used = esc.max_replan_rounds;
            }
            // ③ 项目级推倒重来人工闸（刀4，2026-12-07）：决策表产出
            // Freeze{ProjectReplanNeedsHuman}——闸臂先探测本单 admin 评论
            // 的授权标记，有人授权才放行自动推倒（预算记账照常）。
            Disposition::Freeze {
                reason: nemesis_board::disposition::FreezeReason::ProjectReplanNeedsHuman,
            } => {
                let Some(authorized_by) =
                    find_teardown_authorization(ctx.deps.store.as_ref(), ctx.issue.id)
                else {
                    return freeze_project_replan_gate(ctx, &ledger, &esc);
                };
                if crate::board::replan::spawn_project_level_replan(
                    ctx.deps.clone(),
                    ctx.issue.id,
                    "escalation_ladder_project",
                ) {
                    ledger.record(
                        ctx.issue.id,
                        RemediationAction::ProjectReplan,
                        ctx.signature,
                        ctx.round,
                        None,
                    );
                    let comment = format!(
                        "{}⏫ 升级阶梯③级（项目级推倒重来 · 人工授权放行）\n\n\
                         授权来源：{authorized_by}。\n\n\
                         实现路线仍不通：按人工授权触发项目级重新拆解（全量重规划，含在途子单重排）；\
                         本单随新拆解流转，不停车等待。",
                        ctx.human_mention
                    );
                    ctx.deps
                        .store
                        .add_comment(nemesis_board::NewComment {
                            issue_id: ctx.issue.id,
                            author: ctx.reviewer.clone(),
                            content: comment,
                            parent_id: None,
                            ctype: nemesis_board::CommentType::Comment,
                        })
                        .map_err(|e| format!("升级阶梯③级评论写入失败：{e}"))?;
                    super::record_auto_decide(
                        ctx.deps,
                        ctx.issue.id,
                        "remediate",
                        ctx.output.verdict.as_str(),
                        serde_json::json!({
                            "round": ctx.round,
                            "gap_class": GapClass::Authority.as_str(),
                            "action": RemediationAction::ProjectReplan.as_str(),
                            "ladder": "escalation",
                            "authorized_by": authorized_by,
                            "reasons": super::render_reasons(&ctx.output.reasons),
                        }),
                    );
                    emit_remediation_alert(
                        ctx.deps,
                        ctx.issue,
                        GapClass::Authority,
                        RemediationAction::ProjectReplan,
                        "升级阶梯③级：项目级推倒重来（人工授权）已触发",
                    );
                    return Ok(RemediationOutcome::ContinueRedispatch);
                }
                // 授权放行但起草失败：预算置满推进烧尽兜底（④ 冻结+通知）。
                esc.project_replan_rounds_used = esc.max_project_replan_rounds;
            }
            // ④ 决策表对 CriterionUndecidable 只产出 SpawnOrder{Amend} /
            // Replan{Restricted} / Freeze{ProjectReplanNeedsHuman 已在闸臂
            // 消费} / Freeze{EscalationExhausted}；到这 = 全部预算烧尽。
            // catch-all 防御性兜住理论上不可达的其余 Disposition（不 panic
            // 不等人——万一决策表演进出现新变体，冻结收口而非悬空）。
            _ => {
                return freeze_escalation_exhausted(ctx, &ledger, &esc);
            }
        }
    }
}

/// 项目级推倒重来人工授权标记（刀4，2026-12-07）：admin 在本单发表含该
/// 标记的评论 = 人工授权项目级推倒重来（全量重新拆解，摧毁全部已派发
/// 工作）。系统永不自写该标记（I5 人工检查点——授权只能来自 admin actor；
/// agent/system 评论不算授权——标记词出现在 worker 汇报或系统注记里不
/// 构成人工意志；与范围裁剪授权标记 `SCOPE_CUT_APPROVED_MARKER`
/// （parent_project）同语义）。
pub(crate) const TEARDOWN_APPROVED_MARKER: &str = "[TEARDOWN_APPROVED]";

/// 推倒重来人工授权探测（纯 store 查询）：本单存在 **admin** 评论含
/// [`TEARDOWN_APPROVED_MARKER`] → Some（授权来源摘要，注记引用）；
/// 全无 → None。
fn find_teardown_authorization(store: &nemesis_board::BoardStore, issue_id: i64) -> Option<String> {
    let comments = store.list_comments(issue_id).ok()?;
    comments
        .into_iter()
        .find(|cm| cm.author.kind == "admin" && cm.content.contains(TEARDOWN_APPROVED_MARKER))
        .map(|cm| format!("本单评论 #{}（{}）", cm.id, cm.author.id))
}

/// 阶梯③人工闸冻结臂（刀4，2026-12-07）：无授权 = 冻结 + 决策请求——
/// 单据**保持 in_review 态不动**（`review.retrigger` 单据臂唯一入口状态，
/// 转 Blocked 会把「授权后复评」路径锁死；sticky 审计
/// `review_already_concluded` 防启动重放翻盘，挂起即稳定态，刀2 范围
/// 裁剪闸「人工入口绕 sticky」同构）+ 决策请求评论（已试清单 + 两条
/// 人工主权路径）+ sticky 审计（`project_replan_needs_human`）+ 三通道
/// 通知。返回 [`RemediationOutcome::ActionTaken`]：调用方清熔断账后收拍
/// 不重派（RemediationLedger 不在清理面——阶梯预算跨冻结持久，授权后
/// retrigger 重入时修订/重规划用量照旧，直达本闸）。
fn freeze_project_replan_gate(
    ctx: &RemediationContext<'_>,
    ledger: &RemediationLedger,
    esc: &nemesis_board::disposition::EscalationState,
) -> Result<RemediationOutcome, String> {
    let store = ctx.deps.store.as_ref();
    let tried_desc = format!(
        "判据修订 {}/{} 轮 · 受限重规划 {}/{} 次",
        ledger.count_actions_for(ctx.issue.id, RemediationAction::AmendAcceptance.as_str()),
        esc.max_amendment_rounds,
        ledger.count_actions_for(ctx.issue.id, RemediationAction::AutoReplan.as_str()),
        esc.max_replan_rounds,
    );
    warn!(
        "[BoardReview] issue {} 升级阶梯③级：项目级推倒重来待人工授权（{tried_desc}已试）→ 挂起",
        ctx.issue.number
    );
    let comment = format!(
        "{}🧊 升级阶梯③级挂起（项目级推倒重来需人工授权）\n\n\
         判据/路线矛盾已烧尽自动处置预算（{tried_desc}）。下一级是项目级推倒重来\
         （全量重新拆解，摧毁全部已派发工作）——高破坏性主权决策系统不自动执行，等待人工裁决：\n\
         1. **授权推倒**：管理员在本单发表包含 `{}` 的评论，然后 review.retrigger（number={}）复评即放行；\n\
         2. **不推倒**：人工修判据/重派后 review.retrigger（number={}）复评（授权标记不在场时阶梯不越过本闸）。\n\n\
         本单保持 in_review 挂起（sticky 防重放翻盘），其余分支照常流转。",
        ctx.human_mention, TEARDOWN_APPROVED_MARKER, ctx.issue.number, ctx.issue.number,
    );
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: ctx.issue.id,
            author: ctx.reviewer.clone(),
            content: comment,
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .map_err(|e| format!("阶梯③人工闸决策请求评论写入失败：{e}"))?;
    super::record_auto_decide(
        ctx.deps,
        ctx.issue.id,
        "remediate",
        ctx.output.verdict.as_str(),
        serde_json::json!({
            "round": ctx.round,
            "gap_class": GapClass::Authority.as_str(),
            "action": "project_replan_needs_human",
            "ladder": "escalation",
            "tried": tried_desc,
            "reasons": super::render_reasons(&ctx.output.reasons),
            "hint": format!(
                "授权推倒：admin 评论含 {} 后 review.retrigger；不推倒：人工修判据/重派后 review.retrigger",
                TEARDOWN_APPROVED_MARKER
            ),
        }),
    );
    emit_remediation_alert(
        ctx.deps,
        ctx.issue,
        GapClass::Authority,
        RemediationAction::NotifyOnly,
        "升级阶梯③级：项目级推倒重来待人工授权，本单挂起",
    );
    Ok(RemediationOutcome::ActionTaken {
        action: RemediationAction::NotifyOnly,
        detail: "project_replan_needs_human".to_string(),
    })
}

/// 阶梯烧尽事实标记（2026-12-08 流程恢复后措辞）：决议二升级阶梯烧尽
/// → 本函数只落 tried_desc 与 warn，**不再终局**（终局收口内核已退役）
/// ——终局决定权在调用方（director_takeover_or_close：先总监审视，
/// Infeasible/Exhausted → 停车转人工，单子停「验收中」等裁决）。
fn freeze_escalation_exhausted(
    ctx: &RemediationContext<'_>,
    ledger: &RemediationLedger,
    esc: &nemesis_board::disposition::EscalationState,
) -> Result<RemediationOutcome, String> {
    let tried_desc = format!(
        "判据修订 {}/{} 轮 · 受限重规划 {}/{} 次 · 项目级重拆解 {}/{} 次",
        ledger.count_actions_for(ctx.issue.id, RemediationAction::AmendAcceptance.as_str()),
        esc.max_amendment_rounds,
        ledger.count_actions_for(ctx.issue.id, RemediationAction::AutoReplan.as_str()),
        esc.max_replan_rounds,
        ledger.count_actions_for(ctx.issue.id, RemediationAction::ProjectReplan.as_str()),
        esc.max_project_replan_rounds,
    );
    // 技术总监机制计划批 5（终局后移）：阶梯烧尽**不再在此终局**——
    // EscalationFrozen 只是「阶梯烧尽」的事实标记，终局决定权上移给
    // 调用方（director_takeover_or_close：先总监审视，穷尽才终局）。
    // 原实现的 terminal_close_issue 调用已摘除（终局收口内核与三通道
    // 通知由 director_terminal_close 承担）。
    warn!(
        "[BoardReview] issue {} 升级阶梯烧尽（{tried_desc}）→ 转技术总监审视（终局后移）",
        ctx.issue.number
    );
    Ok(RemediationOutcome::EscalationFrozen { detail: tried_desc })
}

/// 补救子单分型（批3 实现修订单 vs 批4 环境补齐单共用一套健壮建单骨架）。
/// `pub(crate)`：标准有效性闸批 4 测试结论回流臂（mod.rs RouteToDevFix）
/// 直呼 [`try_spawn_remediation_order`] 消费——补救模块评审环主链入口
/// （execute_remediation / execute_escalation_ladder）仍停用零调用，本
/// 开放只面向测试结论回流这一窄入口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemediationOrderKind {
    Implementation,
    Environment,
}

/// 批3/批4 共享建单骨架：幂等检查 → 建补救子单 → 执行档继承 → 先派发后挂起
/// 源单（时序铁律同 `amendment.rs`）→ 升级报告评论 + 审计 + 异步通知。
pub(crate) fn try_spawn_remediation_order(
    ctx: &RemediationContext<'_>,
    kind: RemediationOrderKind,
) -> Result<Option<String>, String> {
    if ctx.deps.estop.is_engaged()
        || is_remediation_subissue(ctx.issue)
        || super::amendment::is_amendment_order(ctx.issue)
    {
        return Ok(None);
    }
    let store = ctx.deps.store.as_ref();
    let system = nemesis_board::Actor::system("board-review");

    // 幂等防重：已有活跃补救子单在途 → 不重复建单，确保源单挂起等待。
    let children = store.list_children(ctx.issue.id)?;
    if let Some(active) = children
        .iter()
        .find(|c| !c.status.is_terminal() && is_remediation_subissue(c))
    {
        if ctx.issue.status != nemesis_board::IssueStatus::Blocked {
            let _ =
                store.transition_issue(ctx.issue.id, nemesis_board::IssueStatus::Blocked, &system);
        }
        info!(
            "[BoardReview] issue {} 已有在途补救子单 {}，幂等复用",
            ctx.issue.number, active.number
        );
        return Ok(Some(active.number.clone()));
    }

    let gap_text = {
        let g = nemesis_board::render_gap_with_criteria(ctx.output);
        let mut text = if g.trim().is_empty() {
            super::render_reasons(&ctx.output.reasons)
        } else {
            g
        };
        // 证据随单下发（标准有效性闸批 4）：回流臂把未通过 AC 编号与
        // 报告证据摘要追加进 reasons——评审 gap 之外必须逐条进任务描述，
        // 修复方才知道改什么（gap 非空也不得挤掉 evidence 行）。
        let reasons = super::render_reasons(&ctx.output.reasons);
        if !reasons.trim().is_empty() && !text.contains(&reasons) {
            if !text.trim().is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&reasons);
        }
        text
    };
    let (origin_type, action, gap_class, title_prefix, profession, description, acceptance) =
        match kind {
            RemediationOrderKind::Implementation => {
                let prof = pick_impl_profession(ctx.issue);
                let note_line = ctx
                    .loop_note
                    .map(|n| format!("\n\n源单执行方卡点声明：{n}"))
                    .unwrap_or_default();
                let desc = format!(
                    "源单 {}（{}）受只读/禁改码约束无法自行修码，评审确认存在实现/产品缺陷。\n\
                     本单为**实现修复子单**，已解除禁改码约束——请直接修改生产源码逐条修复下列缺陷并运行编译/测试验证，\
                     不要扩大范围；本单验收落定后系统将自动恢复 {} 重新验证：\n\n{gap_text}{note_line}",
                    ctx.issue.number, ctx.issue.title, ctx.issue.number
                );
                let ac = format!(
                    "- 逐条修复源单 {} 暴露的实现/产品缺陷（差距清单见任务描述）\n\
                     - 提供实际执行的构建/测试命令及完整关键输出（含退出码）与改动文件清单\n\
                     - 不引入回归问题；本单通过后源单 {} 自动恢复复验",
                    ctx.issue.number, ctx.issue.number
                );
                (
                    REMEDIATION_IMPL_ORIGIN_TYPE,
                    RemediationAction::SpawnImplementation,
                    GapClass::Implementation,
                    "实现修复：",
                    prof,
                    desc,
                    ac,
                )
            }
            RemediationOrderKind::Environment => {
                let prof = pick_impl_profession(ctx.issue);
                let note_line = ctx
                    .loop_note
                    .map(|n| format!("\n\n执行方卡点声明：{n}"))
                    .unwrap_or_default();
                let desc = format!(
                    "源单 {}（{}）因执行环境缺少可补齐的软件依赖/工具/配置而受阻。\n\
                     本单为**环境补齐子单**——请安装/配置缺失的依赖、工具或环境条件并验证可用，\
                     完成后系统将自动恢复 {} 重派执行：\n\n{gap_text}{note_line}",
                    ctx.issue.number, ctx.issue.title, ctx.issue.number
                );
                let ac = format!(
                    "- 补齐源单 {} 所需的环境依赖/工具/配置，并用最小探测命令实证可用\n\
                     - 交付评论附实测命令与退出码 0 证据",
                    ctx.issue.number
                );
                (
                    REMEDIATION_ENV_ORIGIN_TYPE,
                    RemediationAction::SpawnEnvironment,
                    GapClass::Environment,
                    "环境补齐：",
                    prof,
                    desc,
                    ac,
                )
            }
        };

    let mut origin_meta = BTreeMap::new();
    origin_meta.insert("source_id".to_string(), ctx.issue.id.to_string());
    origin_meta.insert("round".to_string(), ctx.round.to_string());
    origin_meta.insert("action".to_string(), action.as_str().to_string());

    let title = format!(
        "{title_prefix}{}（{}）",
        ctx.issue.number,
        nemesis_utils::truncate(ctx.issue.title.trim(), 36)
    );
    let order = store.create_issue(nemesis_board::NewIssue {
        title,
        description,
        acceptance_criteria: Some(acceptance),
        priority: ctx.issue.priority,
        creator: system.clone(),
        parent_issue_id: Some(ctx.issue.id),
        project_id: ctx.issue.project_id,
        required_role: ctx.issue.required_role.clone(),
        required_tags: ctx.issue.required_tags.clone(),
        required_profession: Some(profession),
        required_backend: ctx.issue.required_backend.clone(),
        required_capabilities: ctx.issue.required_capabilities.clone(),
        origin: Some(nemesis_board::TaskOrigin {
            origin_type: origin_type.to_string(),
            origin_id: ctx.issue.number.clone(),
            origin_meta,
        }),
        ..Default::default()
    })?;

    // 执行档继承（源单 → 补救子单，同 amendment.rs 语义）。
    if let Some(tier) = ctx.issue.execution {
        store.set_issue_execution(order.id, Some(tier), &system)?;
    }

    // 先派发后挂起源单（时序铁律：此刻源单仍 InReview，避开父单垫升）。
    let candidates = nemesis_web::handlers::board::matcher_candidates(store, &ctx.deps.cluster);
    let backend_of = |t: &str| {
        nemesis_web::handlers::board::resolve_remote_backend(
            t,
            Some(&ctx.deps.cluster),
            &ctx.deps.store,
        )
    };
    let (dispatched, dispatch_note) =
        match nemesis_workflow_core::dispatch::dispatch_subissue_auto_core(
            nemesis_web::handlers::board::live_board_config().as_ref(),
            &ctx.deps.store,
            &candidates,
            &backend_of,
            &nemesis_web::handlers::experts::live_experts_roster(),
            order.id,
            &system,
            true,
        ) {
            Ok(Some(_)) => (true, "并已自动派发".to_string()),
            Ok(None) => (
                false,
                "（暂缓派发：等可用节点出现后 sweep 自动接力）".to_string(),
            ),
            Err(e) => {
                let _ = store.add_comment(nemesis_board::NewComment {
                    issue_id: order.id,
                    author: system.clone(),
                    content: format!(
                        "⏸ 补救子单自动派发失败：{e}；等环境恢复后 sweep 重试或人工 issue.dispatch"
                    ),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                });
                (false, format!("（自动派发暂失败：{e}，sweep 接力）"))
            }
        };

    // 挂起源单等待补救子单落定。
    store.transition_issue(ctx.issue.id, nemesis_board::IssueStatus::Blocked, &system)?;

    let comment = format!(
        "{}⏫ 零停车升级行动（缺口归类：{} · 动作：{}）\n\n\
         系统已自动创建补救子单 **{}**{dispatch_note}，本单暂挂等待（Blocked）；\
         补救子单验收通过后将自动唤醒本单恢复派发，无需人工介入。\n\n\
         需闭合差距：\n{gap_text}",
        ctx.human_mention,
        gap_class.label(),
        action.label(),
        order.number
    );
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: ctx.issue.id,
            author: ctx.reviewer.clone(),
            content: comment,
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .map_err(|e| format!("补救建单升级评论写入失败：{e}"))?;

    super::record_auto_decide(
        ctx.deps,
        ctx.issue.id,
        "remediate",
        ctx.output.verdict.as_str(),
        serde_json::json!({
            "round": ctx.round,
            "gap_class": gap_class.as_str(),
            "action": action.as_str(),
            "order": order.number,
            "order_id": order.id,
            "dispatched": dispatched,
            "loop_note": ctx.loop_note,
            "reasons": super::render_reasons(&ctx.output.reasons),
        }),
    );
    emit_remediation_alert(
        ctx.deps,
        ctx.issue,
        gap_class,
        action,
        &format!("已自动创建补救子单 {}{dispatch_note}", order.number),
    );
    info!(
        "[BoardReview] issue {} 零停车 → {} 建子单 {}（dispatched={dispatched}）并挂起源单",
        ctx.issue.number,
        action.as_str(),
        order.number
    );
    Ok(Some(order.number))
}

/// 批3/批4 落定闭环：补救子单（`remediation_impl` / `remediation_env`）通过
/// `AutoAccept` 落 `Done` 后自动唤醒被挂起的源单（`Blocked → Todo → dispatch`），
/// 复用 `amendment::restore_source_and_redispatch` 同源恢复语义。
///
/// （恢复统一入口批 3）本路径**刻意不走** [`request_resume`]：源单
/// Blocked 闸串行是正确时序（estop 中源单留 Blocked，dispatch 五闸 estop
/// 臂 + 停车场 sweep EST-02 + Todo 留池接力保证 release 后恢复不丢）。
/// 接线表见 resume.rs 模块头。
pub(crate) fn resume_source_after_remediation(
    deps: &BoardReviewDeps,
    order: &nemesis_board::Issue,
    node_id: &str,
) -> Result<(), String> {
    let store = deps.store.as_ref();
    let system = nemesis_board::Actor::system("board-review");
    let source = match order.origin.as_ref().map(|o| o.origin_id.as_str()) {
        Some(num) if !num.is_empty() => store.get_issue_by_number(num).ok(),
        _ => None,
    }
    .or_else(|| {
        order
            .parent_issue_id
            .and_then(|pid| store.get_issue(pid).ok())
    });
    let Some(source) = source else {
        warn!(
            "[BoardReview] 补救子单 {} 找不到源单，跳过自动恢复",
            order.number
        );
        return Ok(());
    };
    if source.status != nemesis_board::IssueStatus::Blocked {
        info!(
            "[BoardReview] 补救子单 {} 源单 {} 当前状态 {}（非 Blocked），跳过恢复",
            order.number,
            source.number,
            source.status.as_str()
        );
        return Ok(());
    }

    store.transition_issue(source.id, nemesis_board::IssueStatus::Todo, &system)?;
    let last_target = store
        .list_dispatches(source.id)?
        .last()
        .map(|d| d.worker_id.clone());
    let dispatch_res = if let Some(target) = last_target {
        let backend = nemesis_web::handlers::board::resolve_remote_backend(
            &target,
            Some(&deps.cluster),
            &deps.store,
        );
        nemesis_workflow_core::dispatch::dispatch_issue_core(
            &deps.store,
            backend,
            source.id,
            &target,
            &system,
            None,
        )
        .map(|_| Some(target))
    } else {
        let candidates = nemesis_web::handlers::board::matcher_candidates(store, &deps.cluster);
        let backend_of = |t: &str| {
            nemesis_web::handlers::board::resolve_remote_backend(
                t,
                Some(&deps.cluster),
                &deps.store,
            )
        };
        nemesis_workflow_core::dispatch::dispatch_subissue_auto_core(
            nemesis_web::handlers::board::live_board_config().as_ref(),
            &deps.store,
            &candidates,
            &backend_of,
            &nemesis_web::handlers::experts::live_experts_roster(),
            source.id,
            &system,
            true,
        )
        .map(|opt| opt.map(|_| "auto".to_string()))
    };

    let kind_label = match order.origin.as_ref().map(|o| o.origin_type.as_str()) {
        Some(REMEDIATION_IMPL_ORIGIN_TYPE) => "实现修复子单",
        Some(REMEDIATION_ENV_ORIGIN_TYPE) => "环境补齐子单",
        _ => "补救子单",
    };
    let tail = match &dispatch_res {
        Ok(Some(t)) => format!("已自动恢复派发（目标：{t}）。"),
        Ok(None) => "已解除挂起（Todo），等待可用节点由 sweep 自动接力派发。".to_string(),
        Err(e) => format!("已解除挂起（Todo），但自动重派失败（{e}），将由 sweep 自动接力。"),
    };
    let _ = super::post_review_comment(
        store,
        source.id,
        node_id,
        &format!(
            "✅ {kind_label} **{}** 已验收落定，本单自动解除挂起并继续流转：{tail}",
            order.number
        ),
    );
    super::record_auto_decide(
        deps,
        source.id,
        "remediate_resumed",
        "resumed",
        serde_json::json!({
            "order": order.number,
            "order_id": order.id,
            "kind": order.origin.as_ref().map(|o| o.origin_type.as_str()),
            "dispatched": matches!(dispatch_res, Ok(Some(_))),
        }),
    );
    info!(
        "[BoardReview] 补救子单 {} 落定 → 源单 {} 自动恢复（{tail}）",
        order.number, source.number
    );
    Ok(())
}

/// 升级报告（评论 + 决策审计），供无法触发建单动作但需要继续流转的兜底臂使用。
pub(crate) fn report_upgrade(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    reviewer: &nemesis_board::Actor,
    human_mention: &str,
    output: &nemesis_board::ReviewOutput,
    gap: GapClass,
    round: u64,
    max_redispatch: u32,
    loop_note: Option<&str>,
) -> Result<(), String> {
    let store = &deps.store;
    let mut comment = format!(
        "{human_mention}⏫ 零停车升级报告（缺口归类：{}）\n\n系统不再因本缺口停车等待：\
         已按零停车升级行动链继续自动流转（重派执行）。\n\n归类依据：\n",
        gap.label()
    );
    match gap {
        GapClass::Plan => {
            comment.push_str("- 重规划提案在场（拆解缺陷信号），上游修订计划后本单自动续跑\n")
        }
        GapClass::Implementation => comment.push_str(
            "- 源单约束禁改码 × 评审差距归类实现类（实现缺口需上游修码）：当前继续重派收窄差距\n",
        ),
        GapClass::Environment => comment.push_str(
            "- 执行环境能力缺口证据在场（循环声明/挑战受理史）：当前前置未满足建单条件，继续重派流转\n",
        ),
        GapClass::Authority => comment.push_str("- 归不出结构性缺口类型，转异步通知处置\n"),
    }
    if let Some(note) = loop_note {
        comment.push_str(&format!("\nworker 声明卡点：{note}\n"));
    }
    comment.push_str(&format!(
        "\n重派预算状态：round={round}，max_redispatch={max_redispatch}；\
         如需立即介入请直接处理本单（无需等待，主链不因本报告阻塞）。\n"
    ));
    if output.verdict == nemesis_board::ReviewVerdict::Fail {
        comment.push_str(&format!(
            "\n最新差距仍在：\n{}\n",
            nemesis_board::render_gap_with_criteria(output)
        ));
    }
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: reviewer.clone(),
            content: comment,
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .map_err(|e| format!("升级报告评论写入失败：{e}"))?;
    super::record_auto_decide(
        deps,
        issue.id,
        "remediate",
        output.verdict.as_str(),
        serde_json::json!({
            "round": round,
            "gap_class": gap.as_str(),
            "loop_note": loop_note,
            "reasons": super::render_reasons(&output.reasons),
        }),
    );
    info!(
        "[BoardReview] issue {} 零停车升级报告（gap={}，round={round}）——流转继续",
        issue.id,
        gap.as_str()
    );
    Ok(())
}

/// 统一补救调度入口（批1-5 全合一）：
/// 信号收集 → 缺口分类 → 环境可补性分型 → 账本查同签名已试动作（防同方法
/// 无限循环）→ 按阶梯顺序尝试源头补救动作 → 建单类成功即挂起源单返回
/// [`RemediationOutcome::ActionTaken`]；试尽落 [`RemediationOutcome::NotifyNonBlocking`]
/// （三通道异步通知不冻结其余子单）；未有建单动作生效且未穷尽则升级报告
/// + [`RemediationOutcome::ContinueRedispatch`]。
pub(crate) fn execute_remediation(
    ctx: &RemediationContext<'_>,
) -> Result<RemediationOutcome, String> {
    let mut ledger = RemediationLedger::load(&ctx.deps.workspace);
    let signals = collect_gap_signals(
        ctx.deps,
        ctx.issue,
        ctx.output,
        ctx.comments,
        ctx.loop_note.map(str::to_string),
    );
    let gap = classify_gap(&signals);
    // 阶梯粘性（BUG 2026-12-05 自毒循环根修）：本单曾有升级阶梯记录
    // （②级受限重规划 / ③级项目级重拆解由阶梯发起落账）→ 后续同单
    // FAIL 无论被重新分类成什么（阶梯②自家落盘的重规划建议评论会让
    // classify_gap 归 Plan；挑战史会归 Environment），都必须回到阶梯
    // 继续烧预算——阶梯一开火就沿 ②③ 闸 ④ 烧到冻结为止（③ 为刀4
    // 人工闸：烧到即挂起待授权，授权后 retrigger 重入直达本闸），不得
    // 被 classify 踢出落 NotifyOnly 等人（「冻结是墙不是等人」，决议二）。
    // 候选循环的 auto_replan 记录同样计入粘性：通用候选已试过重规划仍
    // FAIL，说明问题比候选级别更深，理应上溯。
    let has_ladder_history = ledger
        .count_actions_for(ctx.issue.id, RemediationAction::AutoReplan.as_str())
        > 0
        || ledger.count_actions_for(ctx.issue.id, RemediationAction::ProjectReplan.as_str()) > 0;
    if gap == GapClass::Authority || has_ladder_history {
        // 决议二（2026-12-05「不允许有人裁」+ 刀4 ③ 收人工闸）：兜底分类
        // 不再「等人」——沿升级阶梯上溯（修判据 → 受限重规划 → 项目级
        // 推倒重来人工闸 → 烧尽冻结），取代旧 FallthroughPark→EscalateHuman
        // 等人停车臂。
        return execute_escalation_ladder(ctx, false);
    }

    let mut env_blob = ctx.worker_report.to_string();
    if let Some(note) = ctx.loop_note {
        env_blob.push('\n');
        env_blob.push_str(note);
    }
    env_blob.push('\n');
    env_blob.push_str(&nemesis_board::render_gap_with_criteria(ctx.output));
    let env_remedy = classify_environment_remedy(&env_blob);

    // ledger 已在函数入口装载（粘性判定与候选过滤共用同一份）。
    let tried_owned: Vec<String> = ledger
        .tried_actions_for(ctx.issue.id, ctx.signature)
        .into_iter()
        .map(str::to_string)
        .collect();
    let tried_refs: Vec<&str> = tried_owned.iter().map(String::as_str).collect();
    let orders_spawned = ledger.orders_spawned_count(ctx.issue.id);
    let candidates = pick_candidate_actions(gap, env_remedy, &tried_refs, orders_spawned);

    for action in &candidates {
        match action {
            RemediationAction::AmendAcceptance => {
                if let Some(order_num) = try_amend_acceptance(ctx, gap)? {
                    ledger.record(
                        ctx.issue.id,
                        RemediationAction::AmendAcceptance,
                        ctx.signature,
                        ctx.round,
                        Some(order_num.clone()),
                    );
                    return Ok(RemediationOutcome::ActionTaken {
                        action: RemediationAction::AmendAcceptance,
                        detail: order_num,
                    });
                }
                // 被拒入账（BUG 2026-12-05 次生缺陷一横扫：候选循环同病
                // ——不记则同签名后续处置反复重烧幅度闸）。拒绝是结构性
                // 的（差距幅度超修订上限），入账后候选过滤与升级阶梯
                // 燃尽判定都认这条记录。
                ledger.record(
                    ctx.issue.id,
                    RemediationAction::AmendRejected,
                    ctx.signature,
                    ctx.round,
                    None,
                );
            }
            RemediationAction::SpawnImplementation => {
                if let Some(order_num) =
                    try_spawn_remediation_order(ctx, RemediationOrderKind::Implementation)?
                {
                    ledger.record(
                        ctx.issue.id,
                        RemediationAction::SpawnImplementation,
                        ctx.signature,
                        ctx.round,
                        Some(order_num.clone()),
                    );
                    return Ok(RemediationOutcome::ActionTaken {
                        action: RemediationAction::SpawnImplementation,
                        detail: order_num,
                    });
                }
            }
            RemediationAction::SpawnEnvironment => {
                if let Some(order_num) =
                    try_spawn_remediation_order(ctx, RemediationOrderKind::Environment)?
                {
                    ledger.record(
                        ctx.issue.id,
                        RemediationAction::SpawnEnvironment,
                        ctx.signature,
                        ctx.round,
                        Some(order_num.clone()),
                    );
                    return Ok(RemediationOutcome::ActionTaken {
                        action: RemediationAction::SpawnEnvironment,
                        detail: order_num,
                    });
                }
            }
            RemediationAction::AutoReplan => {
                if crate::board::replan::spawn_safe_auto_replan(
                    ctx.deps.clone(),
                    ctx.issue.id,
                    "zero_stop_remediate",
                ) {
                    ledger.record(
                        ctx.issue.id,
                        RemediationAction::AutoReplan,
                        ctx.signature,
                        ctx.round,
                        None,
                    );
                    let comment = format!(
                        "{}⏫ 零停车升级行动（缺口归类：{} · 动作：{}）\n\n\
                         已触发受限自动重规划（仅调整未开工子单与新增项，终态与在途子单不动）；\
                         本单继续流转不停车等待。",
                        ctx.human_mention,
                        gap.label(),
                        RemediationAction::AutoReplan.label()
                    );
                    ctx.deps
                        .store
                        .add_comment(nemesis_board::NewComment {
                            issue_id: ctx.issue.id,
                            author: ctx.reviewer.clone(),
                            content: comment,
                            parent_id: None,
                            ctype: nemesis_board::CommentType::Comment,
                        })
                        .map_err(|e| format!("AutoReplan 升级评论写入失败：{e}"))?;
                    super::record_auto_decide(
                        ctx.deps,
                        ctx.issue.id,
                        "remediate",
                        ctx.output.verdict.as_str(),
                        serde_json::json!({
                            "round": ctx.round,
                            "gap_class": gap.as_str(),
                            "action": RemediationAction::AutoReplan.as_str(),
                            "loop_note": ctx.loop_note,
                            "reasons": super::render_reasons(&ctx.output.reasons),
                        }),
                    );
                    emit_remediation_alert(
                        ctx.deps,
                        ctx.issue,
                        gap,
                        RemediationAction::AutoReplan,
                        "已触发受限自动重规划，主链继续流转",
                    );
                    return Ok(RemediationOutcome::ContinueRedispatch);
                }
            }
            // ProjectReplan 不在本候选阶梯（只由升级阶梯③人工闸授权臂
            // 发起，刀4 起决策表不再自动供给 ProjectLevel rung）；到达 =
            // 分类器突变，防御性空过落下方穷尽路径。AmendRejected 仅是
            // 记账词（拒绝已在 AmendAcceptance 臂入账），同样防御性空过。
            RemediationAction::ProjectReplan => {}
            RemediationAction::AmendRejected => {}
            RemediationAction::NotifyOnly => {}
        }
    }

    // 所有自动补救动作均已试尽（同签名曾跑过自动动作）或达派生子单硬上限 →
    // 落 NotifyOnly 三通道异步通知（防同方法/无限建单空转，主链其余子单不冻结）。
    let exhausted = !tried_owned.is_empty() || orders_spawned >= MAX_REMEDIATION_ORDERS_PER_ISSUE;
    if exhausted {
        let tried_desc = if tried_owned.is_empty() {
            format!("累计补救子单已达上限 {MAX_REMEDIATION_ORDERS_PER_ISSUE}")
        } else {
            format!("本签名已依次尝试动作：[{}]", tried_owned.join(" → "))
        };
        let comment = format!(
            "{}📣 {AWAITING_USER_TAG} 零停车升级异步通知（缺口归类：{}）\n\n\
             {tried_desc}，自动补救阶梯已穷尽（防止无限循环空转）。\n\
             本通知仅作异步提醒，**不冻结其余子单与项目主链**；如需介入可直接修订单据或复评。\n\n\
             最新差距：\n{}",
            ctx.human_mention,
            gap.label(),
            nemesis_board::render_gap_with_criteria(ctx.output)
        );
        ctx.deps
            .store
            .add_comment(nemesis_board::NewComment {
                issue_id: ctx.issue.id,
                author: ctx.reviewer.clone(),
                content: comment,
                parent_id: None,
                ctype: nemesis_board::CommentType::Comment,
            })
            .map_err(|e| format!("NotifyOnly 异步通知评论写入失败：{e}"))?;
        super::record_auto_decide(
            ctx.deps,
            ctx.issue.id,
            "notify_only",
            ctx.output.verdict.as_str(),
            serde_json::json!({
                "round": ctx.round,
                "gap_class": gap.as_str(),
                "action": RemediationAction::NotifyOnly.as_str(),
                "tried": tried_owned,
                "orders_spawned": orders_spawned,
                "reasons": super::render_reasons(&ctx.output.reasons),
            }),
        );
        emit_remediation_alert(
            ctx.deps,
            ctx.issue,
            gap,
            RemediationAction::NotifyOnly,
            &format!("{tried_desc}；已挂 {AWAITING_USER_TAG} 异步通知，不冻结主链"),
        );
        return Ok(RemediationOutcome::NotifyNonBlocking);
    }

    // 本轮无建单/重规划前置命中（如 challenge.enabled=false + replan.enabled=false），
    // 走升级报告 + 继续重派（不停车）。
    report_upgrade(
        ctx.deps,
        ctx.issue,
        ctx.reviewer,
        ctx.human_mention,
        ctx.output,
        gap,
        ctx.round,
        ctx.cfg.max_redispatch,
        ctx.loop_note,
    )?;
    emit_remediation_alert(
        ctx.deps,
        ctx.issue,
        gap,
        RemediationAction::NotifyOnly,
        "已发零停车升级报告并继续自动流转",
    );
    Ok(RemediationOutcome::ContinueRedispatch)
}

/// 项目收口承接单（终局收口 goal + 机制链指令重整）：项目收口评审
/// FAIL/UNSURE 且有可行动面 → 自动在项目下创建顶层收口补救单并派发——
/// 检查者发现问题必须把「项目情况 + 问题」一起反馈给开发者评估，开发者
/// 评估无法完成时按挑战契约向上层（架构师/需求方）申报挑战。**反馈链
/// 默认可用**（不再 unlimited_mode 门控——预算控制由每项目硬上限 2 轮 +
/// 在途幂等闸承担，与父单返工承接同构对称）；补救单落定后经
/// `on_issue_settled` 自动重检项目收口资格触发复评。承接链整体烧尽
///（2 轮用尽/在途/无可行动面）→ 无可行动面即无承接（模块保留备查；
/// 流程恢复后验收走不通一律停车等人，不再自动终局收口）。
pub(crate) fn try_project_remediation(
    deps: &BoardReviewDeps,
    _cfg: &nemesis_config::BoardFlagConfig,
    project: &nemesis_board::Project,
    output: &nemesis_board::ReviewOutput,
) -> Result<Option<String>, String> {
    const PROJECT_REMEDIATION_PREFIX: &str = "项目收口补救：";
    const MAX_PROJECT_REMEDIATION_ROUNDS: usize = 2;

    if deps.estop.is_engaged() {
        return Ok(None);
    }
    // 可行动面判定（与父单承接同构）：FAIL 按渲染后差距判；UNSURE 按
    // 差距或理由判——证据不足也是检查者发现的问题，补证据 = 补差距
    //（用户裁决：除崩溃性问题外不让用户反复验收）。
    let gap = nemesis_board::render_gap_with_criteria(output);
    let remediable = match output.verdict {
        nemesis_board::ReviewVerdict::Fail => !gap.trim().is_empty(),
        nemesis_board::ReviewVerdict::Unsure => {
            !gap.trim().is_empty() || !output.reasons.is_empty()
        }
        _ => false,
    };
    if !remediable {
        return Ok(None);
    }
    // 任务文本：差距条目清单优先；UNSURE 旧形态差距空时回落理由渲染
    //（理由里就是「哪些证据缺失/哪些产物未归档」的可行动清单）。
    let task_text = if gap.trim().is_empty() {
        super::render_reasons(&output.reasons)
    } else {
        gap
    };
    let store = deps.store.as_ref();
    let existing = store.list_issues(&nemesis_board::IssueFilter {
        project_id: Some(project.id),
        ..Default::default()
    })?;
    let rem_count = existing
        .iter()
        .filter(|i| i.title.starts_with(PROJECT_REMEDIATION_PREFIX))
        .count();
    if rem_count >= MAX_PROJECT_REMEDIATION_ROUNDS {
        return Ok(None);
    }
    // 已有在途项目收口补救单 → 幂等不重复建。
    if existing
        .iter()
        .any(|i| i.title.starts_with(PROJECT_REMEDIATION_PREFIX) && !i.status.is_terminal())
    {
        return Ok(None);
    }

    // 项目情况块（随差距一起反馈，开发者据此评估可完成性）：顶层单
    // 状态概览（不含补救单自身）。
    let mut done_n = 0usize;
    let mut cancelled_n = 0usize;
    let mut open_n = 0usize;
    for i in existing
        .iter()
        .filter(|i| i.parent_issue_id.is_none() && !i.title.starts_with(PROJECT_REMEDIATION_PREFIX))
    {
        if i.status == nemesis_board::models::IssueStatus::Done {
            done_n += 1;
        } else if i.status == nemesis_board::models::IssueStatus::Cancelled {
            cancelled_n += 1;
        } else {
            open_n += 1;
        }
    }
    let verdict_word = if output.verdict == nemesis_board::ReviewVerdict::Fail {
        "未通过（FAIL）"
    } else {
        "证据不足（UNSURE）"
    };
    let round = rem_count + 1;
    let system = nemesis_board::Actor::system("board-review");
    let order = store.create_issue(nemesis_board::NewIssue {
        title: format!(
            "{PROJECT_REMEDIATION_PREFIX}{}（第 {round}/{MAX_PROJECT_REMEDIATION_ROUNDS} 轮）",
            nemesis_utils::truncate(project.name.trim(), 36)
        ),
        description: format!(
            "项目「{}」收口评审{verdict_word}，本单为第 {round}/{MAX_PROJECT_REMEDIATION_ROUNDS} 轮项目级自动承接单。\n\n\
             **项目情况**：顶层单 done {done_n} / cancelled {cancelled_n} / 在途 {open_n}；\
             本单落定后系统将自动重跑项目收口验收。\n\n\
             **问题**：逐条闭合下列项目收口差距/证据缺口并附验证证据：\n\n{task_text}\n\n\
             **评估与挑战**：先评估可完成性——能完成则逐条闭合；评估后确认无法完成\
            （需求矛盾/架构不可行/物理不可能）不要硬造交付，在交付评论申报 \
             <CHALLENGE> 挑战（带可复现证据），由上层（架构师/需求方）修订后再战。",
            project.name,
        ),
        acceptance_criteria: Some(
            "- 逐条闭合任务描述中的项目收口差距清单\n- 交付评论附实测命令、退出码与变更文件清单"
                .to_string(),
        ),
        priority: 1,
        creator: system.clone(),
        parent_issue_id: None,
        project_id: Some(project.id),
        required_profession: Some("dev".to_string()),
        ..Default::default()
    })?;

    let candidates = nemesis_web::handlers::board::matcher_candidates(store, &deps.cluster);
    let backend_of = |t: &str| {
        nemesis_web::handlers::board::resolve_remote_backend(t, Some(&deps.cluster), &deps.store)
    };
    let _ = nemesis_workflow_core::dispatch::dispatch_subissue_auto_core(
        nemesis_web::handlers::board::live_board_config().as_ref(),
        &deps.store,
        &candidates,
        &backend_of,
        &nemesis_web::handlers::experts::live_experts_roster(),
        order.id,
        &system,
        true,
    );
    info!(
        "[BoardReview] 项目 {} 收口评审 {verdict_word} → 自动建承接单 {}（第 {round}/{MAX_PROJECT_REMEDIATION_ROUNDS} 轮，反馈开发者评估+挑战契约随身）",
        project.id, order.number
    );
    Ok(Some(order.number))
}
