//! 续跑搁置正文的合成规则（2026-12-24 系统续跑吞结论修复）——纯函数、
//! 单一真相源。
//!
//! 背景：turn 内被系统续跑（turn-end hook Continue / 插话专轮收口 / steer
//! escape / max_tokens 截断续写）搁置的已验收正文，修复前滞留模型历史
//! （`add_assistant_message` 已记录，不销毁），对人的四投递面（Done / 时间线
//! 实时帧 / 落盘 assistant 行 / 前端 receive 帧）全缺——Done 单值槽只装最后
//! 一次响应正文，前文登记作废。本模块定义「持有段」与「本轮正文 / 系统通知」
//! 怎么合成；turn 状态侧（`r#loop::run_loop::TurnState`）是这些纯函数的薄
//! 委托，集群 worker 终态改判（`nemesisbot` cluster_agent）按同一分隔符做
//! 段感知。
//!
//! 两类终局、两种顺序：
//!
//! - **模型回复型**（Accept Done / heartbeat）：`held₁ SEP held₂ … SEP tail`，
//!   `tail = 截断前缀 + 本轮正文`——截断续写是同一段话的前后半截，**无缝**
//!   直接拼接；持有段之间按时间顺序加分隔。
//! - **系统通知型**（取消 / 急停 / 暂停 / 停轮报错 / GiveUp / 钩子否决 /
//!   集群中间消息…）：`通知 + 换行 + 澄清行 + SEP + 持有正文`——通知恒在
//!   **最前**：机器可读的类别行 / 标记留在首段（worker
//!   `classify_terminal_failure`、看板 `is_system_terminal_text` 等按首段
//!   判定，合成后判定不变），澄清行向人说明后文是什么。
//!
//! **无持有且无前缀时所有合成返回原文本逐字节一致**——无续跑轮次零行为
//! 变化的锚点（既有 golden / 回归全靠此不变量）。
//!
//! 不合成的唯一例外：Error 契约面出口（会话 / mandate / 用量预算、校验预算、
//! LLM 错误）——其文本被下游 `strip_prefix` 后解析类别词，尾部追加持有段会
//! 破坏解析（详见修复报告）。

/// 持有段之间的分隔（markdown 渲染为水平线；段内换行不受影响）。
pub const HELD_SEGMENT_SEP: &str = "\n\n---\n\n";

/// 取消终局带持有正文时的澄清行（接在通知文案之后、持有正文之前）。
pub const CANCEL_HELD_CLARIFIER: &str = "（以下为取消前已完成的结论）";

/// 急停终局带持有正文时的澄清行。
pub const ESTOP_HELD_CLARIFIER: &str = "（以下为急停前已完成的结论）";

/// 其余系统通知型终局（暂停 / 停轮报错 / GiveUp / 钩子否决 / 集群中间
/// 消息…）带持有正文时的通用澄清行。
pub const NOTICE_HELD_CLARIFIER: &str = "（以下为通知前已产出的正文）";

/// 合成文本的首段（无分隔符 = 整串）。系统通知型终局的通知 + 澄清行恒在
/// 首段——下游「文本以某通知 / 标记开头」的判定在合成前后取同一段即可
/// 保持不变。
pub fn first_segment(text: &str) -> &str {
    text.split(HELD_SEGMENT_SEP).next().unwrap_or(text)
}

/// 段感知的「以 `prefix` 开头」判定：返回**最后一个**以 `prefix` 开头的段
/// 起到串尾的后缀；无命中返回 `None`。
///
/// 段起点 = 串首 + 每个分隔符之后；判定前先 `trim_start`。取最后一个命中：
/// 续跑链上每一轮都可能是同一类自报（如 worker 失败自报），末尾那次是
/// 最终裁决。返回值从命中的段起到串尾——**含该段内部的水平线**（模型
/// 正文自己写的 `---` 两旁不足两个换行时不是段界，不得把尾段截断），调用方
/// 对它做 `strip_prefix` / `starts_with` 与无合成文本同口径。
///
/// 无分隔符时等价 `text.trim_start().starts_with(prefix)`，命中返回整串。
pub fn tail_from_last_segment_starting_with<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut hit: Option<&'a str> = None;
    let mut start = 0usize;
    loop {
        let cand = &text[start..];
        if cand.trim_start().starts_with(prefix) {
            hit = Some(cand);
        }
        match cand.find(HELD_SEGMENT_SEP) {
            Some(off) => start += off + HELD_SEGMENT_SEP.len(),
            None => break,
        }
    }
    hit
}

/// 模型回复型合成：`held₁ SEP … SEP (seamless_prefix + content)`。
///
/// `held` 里的空段自动跳过。`held` 为空且 `seamless_prefix` 为空时返回
/// `content` 的等值副本（逐字节一致）。
pub fn compose_reply(held: &[String], seamless_prefix: &str, content: &str) -> String {
    let mut out = join_held(held);
    let tail_len = seamless_prefix.len() + content.len();
    if tail_len > 0 {
        if !out.is_empty() {
            out.reserve(HELD_SEGMENT_SEP.len() + tail_len);
            out.push_str(HELD_SEGMENT_SEP);
        } else {
            out.reserve(tail_len);
        }
        out.push_str(seamless_prefix);
        out.push_str(content);
    }
    out
}

/// 系统通知型合成：`notice + 换行 + clarifier + SEP + held_body`。
///
/// `held_body` 为空时返回 `notice` 的等值副本（逐字节一致）——无持有的
/// 轮次通知文案一字不动。
pub fn compose_notice(notice: &str, clarifier: &str, held_body: &str) -> String {
    if held_body.is_empty() {
        return notice.to_string();
    }
    let mut out = String::with_capacity(
        notice.len() + 1 + clarifier.len() + HELD_SEGMENT_SEP.len() + held_body.len(),
    );
    out.push_str(notice);
    out.push('\n');
    out.push_str(clarifier);
    out.push_str(HELD_SEGMENT_SEP);
    out.push_str(held_body);
    out
}

/// 非空持有段按序拼接（单段 = 原样；零段 = 空串）。
fn join_held(held: &[String]) -> String {
    let mut out = String::new();
    for seg in held.iter().filter(|s| !s.is_empty()) {
        if !out.is_empty() {
            out.push_str(HELD_SEGMENT_SEP);
        }
        out.push_str(seg);
    }
    out
}

#[cfg(test)]
#[path = "held_text_tests.rs"]
mod held_text_tests;
