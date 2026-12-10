//! 接力轮次 / 挑战诱导段的旧评论协议一次性迁移（统一异常处置工作流
//! 批 4 评论去 IPC 化，board.db v33）。
//!
//! 接力确认机制的账本此前就是三条系统评论的 marker 行（`relay: dispatch`
//! / `relay: confirmed` / `relay: reject`）——闭合判定 / reject 消耗判定 /
//! 自继续计数 / 上游回查四处机器消费全部扫评论文本，通知文案成了机器
//! 契约。入表（`relay_round`）后机器事实走表，本模块只负责把**升级前
//! 存量单据**的轮次生命周期从旧评论线程重建进表：一次性、幂等
//! （`board_meta` 旗标）、set-or-keep（表内已有轮次行的单据整单不动）。
//! 旧 marker 字面量的知识只允许存在于本模块与测试——bot 侧 `relay.rs`
//! 不再持有任何接力 marker 常量（纪律测试钉住）。
//!
//! 挑战诱导段同理：诱导闩（「本单诱导过没有」）与派发注入载荷此前都读
//! 诱导评论正文，入表（`challenge_nudge`）后由本模块迁入最新一条诱导
//! 评论的载荷。
//!
//! 两个迁移都是 **gateway 启动装配期**调用（bot `post_agent`，与
//! [`crate::challenge_chain::migrate_legacy_gates`] 同一位置）：必须先于
//! 任何评审 / 派发面读表——迁移前的窗口期读到空表 = 存量接力轮被当作
//! 「无轮次」（闭合漏落 / reject 不消耗 / 自继续计数归零）。

use crate::challenge::CHALLENGE_NUDGE_MARKER;
use crate::models::{ChallengeNudge, Comment, RelayForm, RelayRound, RelayRoundState};
use crate::store::BoardStore;

/// 迁移完成旗标（`board_meta` 键）：接力轮次旧评论锚点已重建。
pub const RELAY_ROUND_LEGACY_MIGRATED: &str = "relay_round_legacy_migrated";
/// 迁移完成旗标（`board_meta` 键）：挑战诱导段旧评论已重建。
pub const CHALLENGE_NUDGE_LEGACY_MIGRATED: &str = "challenge_nudge_legacy_migrated";

// 旧接力生命周期 marker（升级前系统评论内的一行；**仅迁移读取**）。
pub const LEGACY_RELAY_DISPATCH_MARKER: &str = "relay: dispatch";
pub const LEGACY_RELAY_CONFIRMED_MARKER: &str = "relay: confirmed";
pub const LEGACY_RELAY_REJECT_MARKER: &str = "relay: reject";
/// 旧 marker 行内的形态词（`handoff` / `self-relay`——与新线值同名，
/// 但语义来源不同：旧值嵌在评论句式里，新值是 `relay_round.form` 列）。
pub const LEGACY_RELAY_FORM_HANDOFF: &str = "handoff";
pub const LEGACY_RELAY_FORM_SELF: &str = "self-relay";

/// 旧派发评论 marker 行解析产物（形态 / 上游 / 目标 / 自继续轮序）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyDispatch {
    pub form: RelayForm,
    pub upstream: String,
    pub target: String,
    pub self_round: u32,
}

/// 解析旧接力派发评论的 marker 行。两种历史句式：
/// `relay: dispatch → {目标}（handoff，上游 {上游}）` /
/// `relay: dispatch → self（self-relay #{轮序}，上游 {上游}）`。
/// 自继续的目标就是上游 worker 本人（原 worker 带前轮基础自继续），
/// `target` 取上游。无 marker 行 / 无「上游」段 = None。
pub fn parse_legacy_dispatch(content: &str) -> Option<LegacyDispatch> {
    let line = content
        .lines()
        .find(|l| l.contains(LEGACY_RELAY_DISPATCH_MARKER))?
        .trim();
    let upstream = line
        .split("上游 ")
        .nth(1)?
        .trim_end_matches('）')
        .trim()
        .to_string();
    if upstream.is_empty() {
        return None;
    }
    if line.contains(LEGACY_RELAY_FORM_SELF) {
        let self_round = line
            .split('#')
            .nth(1)
            .and_then(|rest| {
                rest.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u32>()
                    .ok()
            })
            .unwrap_or(1);
        return Some(LegacyDispatch {
            form: RelayForm::SelfRelay,
            target: upstream.clone(),
            upstream,
            self_round,
        });
    }
    let target = line
        .split("→ ")
        .nth(1)
        .and_then(|rest| rest.split('（').next())
        .map(str::trim)
        .filter(|t| !t.is_empty())?
        .to_string();
    Some(LegacyDispatch {
        form: RelayForm::Handoff,
        upstream,
        target,
        self_round: 0,
    })
}

/// 从旧评论线程（id 升序）重建该单的接力轮次生命周期（纯函数）。
///
/// 事件→状态转移，与升级前机器消费面的语义逐条对齐：
/// - 派发 marker 评论 = 开一轮 `open`（形态 / 上游 / 目标 / 轮序取自
///   marker 行；`anchor_comment_id` = 该评论 id，`created_at` = 评论时点）。
///   上一轮尚未闭合时照开新轮——旧语义只看**最新**锚点，旧轮悬空不影响
///   判定（如 handoff 轮的后继交付又被评审 UNSURE → 再次接力）。
/// - reject / confirmed marker 评论 = 把**最新未闭合轮**置终态
///   （`closed_at` = 该评论时点）。
/// - 孤儿闭合 marker（无任何派发 marker 在前）= 无轮可闭，忽略。
/// - 解析不出上游的派发评论 = 空上游照常开轮：旧闭合判定只认「最新锚
///   点是派发」，与上游无关；上游缺失只影响 reject 退回目标（旧实现
///   同样不消耗——bot 侧纯函数对空上游不触发退回）。
///
/// 返回行的 `id` 恒 0（迁入时由库分配）；`issue_id` 取入参。
pub fn rebuild_rounds_from_legacy_comments(issue_id: i64, comments: &[Comment]) -> Vec<RelayRound> {
    let mut rounds: Vec<RelayRound> = Vec::new();
    for c in comments.iter().filter(|c| c.issue_id == issue_id) {
        if c.content.contains(LEGACY_RELAY_DISPATCH_MARKER) {
            let parsed = parse_legacy_dispatch(&c.content);
            rounds.push(RelayRound {
                id: 0,
                issue_id,
                form: parsed.as_ref().map_or(RelayForm::Handoff, |d| d.form),
                upstream: parsed
                    .as_ref()
                    .map_or_else(String::new, |d| d.upstream.clone()),
                target: parsed
                    .as_ref()
                    .map_or_else(String::new, |d| d.target.clone()),
                self_round: parsed.as_ref().map_or(0, |d| d.self_round),
                state: RelayRoundState::Open,
                anchor_comment_id: c.id,
                created_at: c.created_at,
                closed_at: None,
            });
            continue;
        }
        let closing = if c.content.contains(LEGACY_RELAY_REJECT_MARKER) {
            Some(RelayRoundState::Rejected)
        } else if c.content.contains(LEGACY_RELAY_CONFIRMED_MARKER) {
            Some(RelayRoundState::Confirmed)
        } else {
            None
        };
        let Some(state) = closing else { continue };
        if let Some(open) = rounds
            .iter_mut()
            .rev()
            .find(|r| r.state == RelayRoundState::Open)
        {
            open.state = state;
            open.closed_at = Some(c.created_at);
        }
    }
    rounds
}

/// 旧评论线程里的诱导段载荷（纯函数）：`Some((载荷, 时点))`。
///
/// - 常规臂：最新一条正文 trim 后以 [`CHALLENGE_NUDGE_MARKER`] **开头**
///   的评论——与升级前派发注入面同一筛选（`rfind(starts_with)`），载荷
///   = 正文 trim（随包注入字节不变）。
/// - 回落臂：没有任何开头匹配、但有评论**包含**标记（引用了诱导文案的
///   worker / 评审评论）。升级前诱导闩按 `contains` 判「已诱导过」，这条
///   历史事实必须保住——否则升级后该单会被再诱导一次。此类评论不是诱
///   导段，不能当载荷注入：回落为**空载荷行**（闩成立、注入面按无载荷
///   处理）。仅当原诱导评论被删除等残缺历史才会走到这里。
/// - 无任何含标记的评论 = None。
pub fn legacy_nudge_of(comments: &[Comment]) -> Option<(String, i64)> {
    let starts = comments
        .iter()
        .rfind(|c| c.content.trim_start().starts_with(CHALLENGE_NUDGE_MARKER));
    if let Some(c) = starts {
        return Some((c.content.trim().to_string(), c.created_at));
    }
    comments
        .iter()
        .rfind(|c| c.content.contains(CHALLENGE_NUDGE_MARKER))
        .map(|c| (String::new(), c.created_at))
}

/// 旧接力 marker 评论一次性重建进 `relay_round` 表（gateway 启动装配期
/// 调用，幂等：旗标已置 = 零工作零扫库）。
///
/// 迁入 = 全部重建轮次 + 旗标同一事务（中途失败整批回滚、旗标不落、
/// 下次启动重试）；表内已有轮次行的单据整单跳过（set-or-keep）；单据
/// 已不存在的轮次跳过。只有闭合 marker、没有任何派发 marker 的单据
/// （残缺历史）重建为空 = 计入跳过。返回（实际迁入轮数, 跳过单数）。
pub fn migrate_legacy_relay_anchors(store: &BoardStore) -> Result<(usize, usize), String> {
    if store.get_meta(RELAY_ROUND_LEGACY_MIGRATED)?.is_some() {
        return Ok((0, 0));
    }
    let issue_ids = store.issue_ids_with_comment_containing(&[
        LEGACY_RELAY_DISPATCH_MARKER,
        LEGACY_RELAY_REJECT_MARKER,
        LEGACY_RELAY_CONFIRMED_MARKER,
    ])?;
    let mut rounds = Vec::new();
    let mut skipped = 0usize;
    for issue_id in issue_ids {
        let comments = store.list_comments(issue_id)?;
        let rebuilt = rebuild_rounds_from_legacy_comments(issue_id, &comments);
        if rebuilt.is_empty() {
            skipped += 1;
            continue;
        }
        rounds.extend(rebuilt);
    }
    let imported = store.import_relay_rounds(&rounds, RELAY_ROUND_LEGACY_MIGRATED)?;
    Ok((imported, skipped))
}

/// 旧诱导评论一次性重建进 `challenge_nudge` 表（gateway 启动装配期调用，
/// 幂等；事务 / set-or-keep 语义同 [`migrate_legacy_relay_anchors`]）。
/// 返回（实际迁入行数, 跳过单数）。
pub fn migrate_legacy_nudges(store: &BoardStore) -> Result<(usize, usize), String> {
    if store.get_meta(CHALLENGE_NUDGE_LEGACY_MIGRATED)?.is_some() {
        return Ok((0, 0));
    }
    let issue_ids = store.issue_ids_with_comment_containing(&[CHALLENGE_NUDGE_MARKER])?;
    let mut nudges = Vec::new();
    let mut skipped = 0usize;
    for issue_id in issue_ids {
        let comments = store.list_comments(issue_id)?;
        match legacy_nudge_of(&comments) {
            Some((content, created_at)) => nudges.push(ChallengeNudge {
                issue_id,
                content,
                created_at,
            }),
            None => skipped += 1,
        }
    }
    let imported = store.import_challenge_nudges(&nudges, CHALLENGE_NUDGE_LEGACY_MIGRATED)?;
    Ok((imported, skipped))
}

#[cfg(test)]
mod tests;
