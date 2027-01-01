//! 项 C（2026-10-22）— 出站通知记账 + 失败重试 sweeper。
//!
//! 权威 = tasks.db `deliveries.notify_state` + `notify_outbox` 表；
//! 本模块只做三件事：
//! - **记账钩子**（[`notify_accounting`]，接线进
//!   `ChannelManager::set_notify_hook`）：每次真实投递尝试后推进
//!   notify_state——Ok → `channel_accepted`（+ 清重试债）；Err → 失败入箱
//!   （守卫：仅 `pending` 义务行入箱）。返回值 = **重投接管声明**：
//!   失败已入持久化箱时返回 true，`ChannelManager` 的内存续投箱（B60）
//!   不再收同一条消息——同一义务双箱并存，单次投递慢失败时两箱并发
//!   重投（用户收到两条相同的最终回复）。
//! - **重试 sweeper**（[`sweep_once`] + [`spawn_sweeper`]）：到期行重投
//!   （复用 `dispatch_outbound`——钩子自动记账，无双重计数：UPSERT 按
//!   delivery_key 幂等）；死信闸（age 7 天 / attempts 1000，同款）。
//! - **惰性接线**（[`install_notify_db`] / [`NOTIFY_DB`]）：db 槽由
//!   post_agent 在交付账本装配点注入；sweeper 每 tick 惰性读槽，槽空 =
//!   no-op（headless/测试形态零开销）。
//!
//! 纪律：钩子/sweeper 内部错误只 warn 留痕，绝不上抛炸投递主链路
//! （记账是辅助台账；与 cluster.rs record_delivery 同款「留痕不阻断」）。
//! 接管声明只在「入箱成功」时为 true——记账/入箱自身失败一律按未接管
//! 返回，消息留在内存续投箱（宁可多一条重投路径，不可无人兜底）。

use std::sync::Arc;

use nemesis_channels::manager::ChannelManager;
use nemesis_taskstore::TaskDb;
use nemesis_taskstore::deliveries::DeliveryRecord;
use nemesis_taskstore::deliveries::{notify_backoff_secs, notify_dead_lettered};
use nemesis_types::channel::OutboundMessage;

use crate::commands::gateway::shutdown::{terminal_cancel_token, terminal_loop_tick};

/// 全局通知 db 槽（post_agent 装配时注入一次；sweeper 每 tick 惰性读）。
static NOTIFY_DB: std::sync::OnceLock<Arc<TaskDb>> = std::sync::OnceLock::new();

/// 注入通知账本 db（幂等：首装生效，重复注入 debug 留痕——agent 重启
/// 重建走同一 `Arc<TaskDb>`，值相同属预期）。
pub(crate) fn install_notify_db(db: Arc<TaskDb>) {
    if NOTIFY_DB.set(db).is_err() {
        tracing::debug!("[Notify] notify db already installed (same Arc expected)");
    }
}

/// 记账钩子体：消息携带 `meta.task_id`（只有集群续行最终回复携带）且
/// db 已接线才记账；其余消息零开销直通。
///
/// 返回「本次失败的重投是否已由持久化重试箱接管」（B60 分工闸，
/// 2026-12-28）：`true` = 义务行 pending 且已入 `notify_outbox`，后续
/// 重投归本模块的 sweeper，`ChannelManager` 的内存续投箱不得再收同一条
/// 消息；`false` = 未接管（投递成功 / 无 task_id / db 未接线 / 义务非
/// pending / 入箱失败），内存箱按自己的策略续投。内核见
/// [`account_delivery`]（按 db 实例参数化，测试用临时库直驱）。
pub(crate) fn notify_accounting(
    msg: &OutboundMessage,
    result: &Result<(), nemesis_types::error::NemesisError>,
) -> bool {
    let Some(task_id) = msg.meta.task_id.as_deref() else {
        return false;
    };
    let Some(db) = NOTIFY_DB.get() else {
        tracing::debug!("[Notify] db not installed, skip accounting for task {task_id}");
        return false;
    };
    account_delivery(db, msg, result)
}

/// [`notify_accounting`] 的内核：对给定账本库记一次投递结果，返回重投
/// 接管声明（语义见 [`notify_accounting`]）。
fn account_delivery(
    db: &TaskDb,
    msg: &OutboundMessage,
    result: &Result<(), nemesis_types::error::NemesisError>,
) -> bool {
    let Some(task_id) = msg.meta.task_id.as_deref() else {
        return false;
    };
    match result {
        Ok(()) => {
            // 通道接受：recorded → delivered + notify channel_accepted。
            // forward-only 闸让迟到接受（已 confirmed/rejected）自然 no-op。
            match db.mark_delivery_channel_accepted(task_id) {
                Ok(true) => {
                    tracing::debug!("[Notify] delivery accepted: {task_id}");
                }
                Ok(false) => {
                    tracing::debug!("[Notify] delivery accept no-op (forward-only): {task_id}");
                }
                Err(e) => {
                    tracing::warn!("[Notify] mark accepted failed for {task_id}: {e}");
                }
            }
            // 成功任意处清重试债（箱里无行 = 无操作）。
            if let Err(e) = db.notify_remove_by_delivery(task_id) {
                tracing::warn!("[Notify] clear retry debt failed for {task_id}: {e}");
            }
            false
        }
        Err(e) => {
            // 失败入箱——先读守卫：仅 pending 义务行产生重试债（已接受/
            // 已确认/无义务/旧账不重试）。
            let state = match db.delivery_by_key(task_id) {
                Ok(Some(rec)) => Some(rec.notify_state),
                Ok(None) => None,
                Err(err) => {
                    tracing::warn!("[Notify] delivery lookup failed for {task_id}: {err}");
                    None
                }
            };
            if state.as_deref() != Some("pending") {
                tracing::debug!(
                    "[Notify] delivery {task_id} notify_state={state:?} not pending, skip retry enqueue"
                );
                return false;
            }
            let message = serde_json::to_string(msg).unwrap_or_else(|_| String::new());
            if message.is_empty() {
                tracing::warn!(
                    "[Notify] outbound message serialize failed, drop retry for {task_id}"
                );
                return false;
            }
            match db.notify_enqueue_failure(task_id, &message, &e.to_string()) {
                Ok(()) => true,
                Err(err) => {
                    // 入箱失败 = 持久化箱没接下这条消息：按未接管返回，
                    // 内存续投箱继续兜（两个箱都没收才是真丢）。
                    tracing::warn!("[Notify] enqueue retry failed for {task_id}: {err}");
                    false
                }
            }
        }
    }
}

/// 出箱前可投递性裁决：confirm/reject 已在同事务清箱（BUG-20261205-042），
/// 但通道接受的「UPDATE 账面 + 调用方清箱」仍是两步非原子（notify.rs
/// Ok 臂 mark_delivery_channel_accepted 后 notify_remove_by_delivery，
/// 中途失败 = 账面已升、箱内残留）——重投前复查交付：义务已终
/// （notify_state != pending）或交付已拒绝 = 清箱停车；查询瞬时失败 =
/// 本 tick 跳过不清债（下 tick 重试，宁迟不丢）。
pub(crate) enum SweepAction {
    /// 交付在账且义务仍 pending、未拒绝 → 正常重投。
    Dispatch,
    /// 义务已终/交付已拒/交付行不在 → 清箱停车（不再重投）。
    DropRow,
    /// 查询瞬时失败 → 本 tick 跳过，箱行保留。
    SkipTick,
}

pub(crate) fn sweep_deliverability(rec: &Result<Option<DeliveryRecord>, String>) -> SweepAction {
    match rec {
        Err(_) => SweepAction::SkipTick,
        Ok(None) => SweepAction::DropRow,
        Ok(Some(d)) => {
            if d.status == "rejected" || d.notify_state != "pending" {
                SweepAction::DropRow
            } else {
                SweepAction::Dispatch
            }
        }
    }
}

/// 一轮到期重投。行数上限 16/tick（15s tick → 稳态 ≥1 条/秒的投递能力，
/// 死信/退避封顶后远超实际需求）。复用 `dispatch_outbound`——投递结果经
/// 钩子自动记账（成功清箱、失败 UPSERT 累计），sweeper 自身不重复计数。
pub(crate) async fn sweep_once(db: &Arc<TaskDb>, mgr: &Arc<ChannelManager>) {
    let now = chrono::Local::now().to_rfc3339();
    let due = match db.notify_due(&now, 16) {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("[Notify] due query failed: {e}");
            return;
        }
    };
    for row in due {
        // 可投递性前置闸：先于死信闸——义务已终/已拒绝
        // 的交付直接清箱，不进死信记账（那是 pending 义务的终态，不是
        // 拒绝交付的归宿）。
        let action = sweep_deliverability(&db.delivery_by_key(&row.delivery_key));
        match action {
            SweepAction::SkipTick => {
                tracing::debug!(
                    delivery = %row.delivery_key,
                    "[Notify] deliverability lookup failed, keep row for next tick"
                );
                continue;
            }
            SweepAction::DropRow => {
                tracing::debug!(
                    delivery = %row.delivery_key,
                    "[Notify] delivery no longer pending-notify (terminal/rejected), drop retry row"
                );
                if let Err(e) = db.notify_remove(&row.id) {
                    tracing::warn!("[Notify] stale retry row remove failed: {e}");
                }
                continue;
            }
            SweepAction::Dispatch => {}
        }
        // 死信闸（先于投递）：age 7 天 / attempts 1000 → dead 停车。
        let age_secs = chrono::DateTime::parse_from_rfc3339(&row.created_at)
            .map(|t| chrono::Local::now().signed_duration_since(t).num_seconds())
            .unwrap_or(0);
        if notify_dead_lettered(age_secs, row.attempts) {
            tracing::warn!(
                delivery = %row.delivery_key,
                attempts = row.attempts,
                age_secs = age_secs,
                "[Notify] 重试转死信停车（age 7 天 / attempts 1000 死信闸；交付保持 pending 可见）"
            );
            if let Err(e) = db.mark_delivery_notify_dead(&row.delivery_key) {
                tracing::warn!("[Notify] mark dead failed for {}: {e}", row.delivery_key);
            }
            if let Err(e) = db.notify_remove(&row.id) {
                tracing::warn!("[Notify] dead row remove failed: {e}");
            }
            continue;
        }
        // 反序列化重投；损坏行诚实丢弃（payload 只出自本进程序列化，
        // 损坏 = 盘上异常，保留只会永久占位）。
        let msg: OutboundMessage = match serde_json::from_str(&row.message) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(
                    delivery = %row.delivery_key,
                    "[Notify] outbox message corrupt, drop: {e}"
                );
                let _ = db.notify_remove(&row.id);
                continue;
            }
        };
        match mgr.dispatch_outbound(msg).await {
            // 成功：钩子已记账 + 清箱；防御性再清一次（幂等，钩子缺席
            // 场景兜底）。
            Ok(()) => {
                let _ = db.notify_remove(&row.id);
            }
            Err(e) => {
                // 失败：钩子已 UPSERT 累计（attempts+1、退避翻倍）；这里
                // 只留痕。attempts 达死信闸后下轮 sweep 前置闸收口。
                tracing::debug!(
                    delivery = %row.delivery_key,
                    attempts = row.attempts,
                    backoff_secs = notify_backoff_secs(row.attempts + 1),
                    "[Notify] retry dispatch failed, backoff: {e}"
                );
            }
        }
    }
}

/// spawn 重试 sweeper（15s tick；MissedTickBehavior::Delay——tick 慢不
/// 追赶堆积）。db 槽空 = tick no-op；终态令牌臂收口（BUG-20261115-023）
/// ——「进程退出随 runtime 一起终止」的旧假设被证伪：裸 Drop 语义的
/// runtime（`#[tokio::test]` / test-harness）shutdown 对 park 在 timer
/// 上的任务做最后 poll，re-park 即撞 shutdown panic（家族纪律见
/// shutdown.rs 模块文档）。
pub(crate) fn spawn_sweeper(mgr: Arc<ChannelManager>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if !terminal_loop_tick(terminal_cancel_token(), tick.tick()).await {
                break;
            }
            if let Some(db) = NOTIFY_DB.get() {
                sweep_once(db, &mgr).await;
            }
        }
    });
    tracing::info!("[Notify] delivery notify sweeper started (15s tick)");
}

#[cfg(test)]
mod tests;
