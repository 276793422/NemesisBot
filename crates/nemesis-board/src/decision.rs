//! 决策审计词表——`activity_log` 的 `auto_decide` 行（bot `record_auto_decide`
//! 单一漏斗落库）details JSON 顶层 `decision` 字段的值。
//!
//! 统一异常处置工作流批 4（评论去 IPC 化）起，挑战回路的三个机器闩改由
//! 决策审计行**派生**：
//!
//! | 闩 | 此前（扫系统评论文案） | 现在（读审计行） |
//! |---|---|---|
//! | 入口关闭期确认序号 | 评论含「⛔ 挑战确认（入口关闭期）」计数 | [`CHALLENGE_CONFIRM_LOGGED`] 行数 + 1 |
//! | 挑战出口可用性史 | 评论含「⛔ 挑战块格式不合法」/「最后通牒」/「📋 挑战受理」 | [`CHALLENGE_REJECTED`]（reason=malformed）/ [`CHALLENGE_LASTCALL`] / [`CHALLENGE_EXIT_EXERCISED`] |
//! | 修订单受理史 | 评论含「📋 挑战受理」 | [`CHALLENGE_ACCEPTED`] |
//!
//! 决策审计行本来就是每个处置动作的必经留痕，以它为派生源零新增状态。
//! 这些决策词因此从「审计展示文案」升格为**机器契约**：写入面（bot
//! `record_auto_decide` 调用点）与读取面（[`crate::BoardStore::auto_decide_details`]
//! / [`crate::BoardStore::has_auto_decide`] / [`crate::BoardStore::count_auto_decide`]
//! 消费点）必须引用本表常量，不得各写各的字面量（纪律测试钉住）。
//!
//! 入表标准：**有机器读取面**的决策词。纯审计展示用的决策词
//! （auto_accept / redispatch / escalate_human …）不入表——没有读取面就没有
//! 契约，入表等于凭空造契约。

/// 挑战入口关闭期确认记账（gate 生效 + intent 未变时，每次 worker 再交
/// 挑战块落一条）。机器消费：确认序号 = 本单该决策行数 + 1。
pub const CHALLENGE_CONFIRM_LOGGED: &str = "challenge_confirm_logged";

/// 物种二闸：复现已证可行的同一约束再挑战——通道关闭，落执行轨道。
pub const CHALLENGE_SPECIES_TWO_GATE: &str = "challenge_species_two_gate";

/// 项目链数闸：项目累计终结挑战链达上限——挑战直接落人工诊断包。
pub const CHALLENGE_PROJECT_CHAIN_GATE: &str = "challenge_project_chain_gate";

/// 需求级挑战受理 → 修订单已建并派发（修订回路主路径）。
pub const CHALLENGE_AMENDMENT_CREATED: &str = "challenge_amendment_created";

/// 挑战受理（修订单建单失败降级冻结 / 执行能力缺口留痕走执行轨道）。
/// 机器消费：修订单受理史（缺口归类的 Environment 信号之一）。
pub const CHALLENGE_ACCEPTED: &str = "challenge_accepted";

/// 挑战块被 intake 门拒绝（证据缺失 / 证据时效失效 / 格式不合法三因共用
/// 一词，`reason` 字段分型）。机器消费：`reason` ==
/// [`CHALLENGE_REJECT_REASON_MALFORMED`] 的行 = 格式弹回史。
pub const CHALLENGE_REJECTED: &str = "challenge_rejected";

/// [`CHALLENGE_REJECTED`] 的 `reason` 取值：挑战块格式不合法（格式门在
/// 证据门之前——格式弹回史 = 模板对该 worker 从未可用）。
pub const CHALLENGE_REJECT_REASON_MALFORMED: &str = "malformed";

/// 最后通牒轮已发（每单至多一次的硬闸）。机器消费：通牒史闩。
pub const CHALLENGE_LASTCALL: &str = "challenge_lastcall";

/// 挑战出口**已走通**的决策词全集：worker 的挑战块过了格式门与 intake
/// 门、得到过结构化处置（受理建单 / 受理留痕 / 链闸分流 / 入口关闭期
/// 确认）。成员变更 = [`challenge_exit_never_usable`] 语义变更，须同步
/// 其单测。
pub const CHALLENGE_EXIT_EXERCISED: &[&str] = &[
    CHALLENGE_ACCEPTED,
    CHALLENGE_AMENDMENT_CREATED,
    CHALLENGE_SPECIES_TWO_GATE,
    CHALLENGE_PROJECT_CHAIN_GATE,
    CHALLENGE_CONFIRM_LOGGED,
];

/// 挑战出口可用性判定（纯函数；IO 由调用方组装三个事实）。
///
/// 返回 `true` = **出口从未诚实可用**：worker 声明「无解」不算知情坚持，
/// 系统改派最后一轮带挑战指令（最后通牒轮，`board.challenge.enabled`）。
///
/// - `exercised`（通牒已发过 / 挑战出口已走通）→ `false`：出口已用尽或
///   已被证明可用，声明 = 知情坚持，照既有处置轨道。
/// - 否则 `true` 当且仅当：从未有 worker 侧挑战块提交（`!attempted`），
///   或有提交但存在格式弹回史（`format_trapped`——照模板提交必被拒，
///   NB-50/53/59 模板缺陷期实录形态）。
///
/// 有意精化（对升级前扫评论实现）：升级前「已走通」只认批 2 降级停车
/// 评论（「📋 挑战受理」），批 3 修订单受理主路径（「⏸ 挑战受理挂起」）、
/// 链闸分流、入口关闭期确认都不算——「格式弹回史 + 其后有效受理」的单
/// 再遇循环声明会被误判成出口不可用而重发通牒。现以决策行为准。
pub const fn challenge_exit_never_usable(
    attempted: bool,
    format_trapped: bool,
    exercised: bool,
) -> bool {
    if exercised {
        return false;
    }
    !attempted || format_trapped
}

#[cfg(test)]
mod tests;
