//! notify 测试（外置：`#[cfg(test)] mod tests;` 约定）。
//!
//! 两块回归锁：
//! - **sweep 可投递性裁决**：sweep 重投前必须复查交付状态——义务已终或
//!   交付已拒绝的箱行清箱停车，拒绝语义不被投递回泼。
//! - **重投接管声明**（B60 分工闸，2026-12-28）：`account_delivery` 只在
//!   「义务行 pending 且入 notify_outbox 成功」时声明接管；端到端用
//!   `ChannelManager` 接真钩子形态的闭包 + 恒失败通道，钉死「同一义务
//!   至多在一个箱里」。`NOTIFY_DB` 是进程级 OnceLock，测试不碰它——内核
//!   按 db 实例参数化直驱，临时库每个用例自备一份。

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use nemesis_channels::base::Channel;
use nemesis_channels::manager::ChannelManager;
use nemesis_taskstore::TaskDb;
use nemesis_taskstore::deliveries::{DeliveryRecord, NotifyOutboxRow};
use nemesis_types::channel::OutboundMessage;
use nemesis_types::error::NemesisError;

use super::{SweepAction, account_delivery, sweep_deliverability};

fn rec(status: &str, notify_state: &str) -> Result<Option<DeliveryRecord>, String> {
    Ok(Some(DeliveryRecord {
        id: "d1".into(),
        run_id: Some("run-1".into()),
        kind: "result".into(),
        idempotency_key: "run-1:branch".into(),
        status: status.into(),
        payload: serde_json::json!({}),
        created_at: "2026-10-25T00:00:00+08:00".into(),
        delivered_at: None,
        confirmed_at: None,
        rejected_at: None,
        reject_reason: None,
        notify_state: notify_state.into(),
        notify_attempts: 1,
        notify_last_error: Some("send failed".into()),
        notify_next_retry_at: Some("2026-10-25T00:00:15+08:00".into()),
    }))
}

#[test]
fn r48_pending_recorded_dispatches() {
    assert!(matches!(
        sweep_deliverability(&rec("recorded", "pending")),
        SweepAction::Dispatch
    ));
}

#[test]
fn r48_rejected_delivery_drops_row_even_when_notify_pending() {
    // 核心缺陷形态：reject 终止交付，notify_state 仍留 pending（reject 不改
    // 义务段位）——裁决必须看 status，拒绝的交付内容不得重投。
    assert!(matches!(
        sweep_deliverability(&rec("rejected", "pending")),
        SweepAction::DropRow
    ));
}

#[test]
fn r48_terminal_notify_states_drop_row() {
    for state in ["channel_accepted", "confirmed", "none", "legacy", "dead"] {
        assert!(
            matches!(
                sweep_deliverability(&rec("recorded", state)),
                SweepAction::DropRow
            ),
            "notify_state={state} must not re-dispatch"
        );
    }
}

#[test]
fn r48_missing_delivery_drops_row_and_lookup_error_skips_tick() {
    assert!(matches!(
        sweep_deliverability(&Ok(None)),
        SweepAction::DropRow
    ));
    assert!(matches!(
        sweep_deliverability(&Err("db busy".to_string())),
        SweepAction::SkipTick
    ));
}

// === 重投接管声明（B60 × 项 C 分工闸）===

/// 真实临时账本库。返回序 = db 在前、目录在后：drop 时先关库连接，
/// 目录清理不撞 Windows 文件锁。
fn temp_db() -> (Arc<TaskDb>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = TaskDb::open(&dir.path().join("tasks.db")).expect("open tasks.db");
    (db, dir)
}

/// 持久化重试箱的全部行（不论是否到期）：now 给远期，一次拉全。
fn durable_outbox(db: &TaskDb) -> Vec<NotifyOutboxRow> {
    let far_future = (chrono::Local::now() + chrono::TimeDelta::days(3650)).to_rfc3339();
    db.notify_due(&far_future, 64).unwrap()
}

fn send_failed() -> Result<(), NemesisError> {
    Err(NemesisError::Channel("network down".to_string()))
}

/// 集群续行最终回复形态（`meta.task_id` 盖章）。
fn final_reply(task_id: &str) -> OutboundMessage {
    let mut msg = OutboundMessage::new("dead", "chat-1", "final reply");
    msg.meta.task_id = Some(task_id.to_string());
    msg
}

fn record_pending(db: &TaskDb, task_id: &str) {
    db.record_delivery(
        "cluster_result",
        Some(task_id),
        task_id,
        &serde_json::json!({ "task": task_id }),
        true,
    )
    .unwrap();
}

/// 无 task_id 的消息：钩子不记账、不接管，持久化箱恒空。
#[test]
fn takeover_false_without_task_id() {
    let (db, _dir) = temp_db();
    let msg = OutboundMessage::new("dead", "chat-1", "plain reply");

    assert!(!account_delivery(&db, &msg, &send_failed()));
    assert!(durable_outbox(&db).is_empty());
}

/// 有 task_id 但账上没有义务行（义务登记晚于首发的形态）：不接管。
#[test]
fn takeover_false_without_obligation_row() {
    let (db, _dir) = temp_db();

    assert!(!account_delivery(
        &db,
        &final_reply("task-none"),
        &send_failed()
    ));
    assert!(durable_outbox(&db).is_empty());
    assert!(db.delivery_by_key("task-none").unwrap().is_none());
}

/// 义务 pending + 投递失败 → 接管：重试行落持久化箱（消息可反序列化
/// 回原样），交付侧记账 attempts=1 与最近错误。
#[test]
fn takeover_true_when_pending_obligation_fails() {
    let (db, _dir) = temp_db();
    record_pending(&db, "task-1");

    assert!(account_delivery(
        &db,
        &final_reply("task-1"),
        &send_failed()
    ));

    let delivery = db.delivery_by_key("task-1").unwrap().expect("delivery row");
    assert_eq!(delivery.notify_state, "pending");
    assert_eq!(delivery.notify_attempts, 1);
    assert!(
        delivery
            .notify_last_error
            .as_deref()
            .is_some_and(|e| e.contains("network down")),
        "last error must carry the send failure: {:?}",
        delivery.notify_last_error
    );
    let rows = durable_outbox(&db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].delivery_key, "task-1");
    assert_eq!(rows[0].attempts, 1);
    let stored: OutboundMessage = serde_json::from_str(&rows[0].message).unwrap();
    assert_eq!(stored.content, "final reply");
    assert_eq!(stored.meta.task_id.as_deref(), Some("task-1"));
}

/// 投递成功不接管（成功没有重投可接管），且清掉同一义务的重试债。
#[test]
fn takeover_false_on_success_and_clears_retry_debt() {
    let (db, _dir) = temp_db();
    record_pending(&db, "task-2");
    assert!(account_delivery(
        &db,
        &final_reply("task-2"),
        &send_failed()
    ));

    assert!(!account_delivery(&db, &final_reply("task-2"), &Ok(())));

    let delivery = db.delivery_by_key("task-2").unwrap().expect("delivery row");
    assert_eq!(delivery.status, "delivered");
    assert_eq!(delivery.notify_state, "channel_accepted");
    assert!(durable_outbox(&db).is_empty());
}

/// 义务非 pending 一律不接管：`notify_expected=false`（无出站义务）与
/// 通道已接受的交付再失败，都不产生重试债。
#[test]
fn takeover_false_when_obligation_not_pending() {
    let (db, _dir) = temp_db();
    db.record_delivery(
        "cluster_result",
        Some("task-none"),
        "task-none",
        &serde_json::json!({}),
        false,
    )
    .unwrap();
    assert!(!account_delivery(
        &db,
        &final_reply("task-none"),
        &send_failed()
    ));
    assert_eq!(
        db.delivery_by_key("task-none")
            .unwrap()
            .unwrap()
            .notify_attempts,
        0
    );

    record_pending(&db, "task-acc");
    assert!(!account_delivery(&db, &final_reply("task-acc"), &Ok(())));
    assert!(!account_delivery(
        &db,
        &final_reply("task-acc"),
        &send_failed()
    ));
    let delivery = db.delivery_by_key("task-acc").unwrap().unwrap();
    assert_eq!(delivery.notify_state, "channel_accepted");
    assert_eq!(delivery.notify_attempts, 0);
    assert!(durable_outbox(&db).is_empty());
}

/// 同一义务多次失败：每次都声明接管，持久化箱按 delivery_key UPSERT
/// （恒一行，attempts 累计）——重投节奏只由持久化箱一条线推进。
#[test]
fn takeover_repeats_each_failure_without_duplicate_rows() {
    let (db, _dir) = temp_db();
    record_pending(&db, "task-3");

    assert!(account_delivery(
        &db,
        &final_reply("task-3"),
        &send_failed()
    ));
    assert!(account_delivery(
        &db,
        &final_reply("task-3"),
        &send_failed()
    ));

    let rows = durable_outbox(&db);
    assert_eq!(rows.len(), 1, "同义务至多一行待重试");
    assert_eq!(rows[0].attempts, 2);
    assert_eq!(
        db.delivery_by_key("task-3")
            .unwrap()
            .unwrap()
            .notify_attempts,
        2
    );
}

/// 恒失败通道（网络/API 故障期）+ 真实投递尝试计数。
struct AlwaysFailingChannel {
    name: String,
    calls: AtomicU32,
}

impl AlwaysFailingChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            calls: AtomicU32::new(0),
        }
    }

    fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Channel for AlwaysFailingChannel {
    fn name(&self) -> &str {
        &self.name
    }
    async fn start(&self) -> Result<(), NemesisError> {
        Ok(())
    }
    async fn stop(&self) -> Result<(), NemesisError> {
        Ok(())
    }
    async fn send(&self, _msg: OutboundMessage) -> Result<(), NemesisError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        send_failed()
    }
}

/// 通道管理器 + 真钩子（生产接线 = `notify_accounting` 读全局 db 槽；这里
/// 把槽换成手上的临时库，内核 `account_delivery` 同一个）。
async fn manager_with_real_hook(
    db: &Arc<TaskDb>,
) -> (Arc<ChannelManager>, Arc<AlwaysFailingChannel>) {
    let ch = Arc::new(AlwaysFailingChannel::new("dead"));
    let mgr = Arc::new(ChannelManager::new());
    mgr.register(ch.clone()).await.unwrap();
    let db = Arc::clone(db);
    mgr.set_notify_hook(Arc::new(move |msg, result| {
        account_delivery(&db, msg, result)
    }));
    mgr.start_dispatch_loop().unwrap();
    (mgr, ch)
}

/// 双箱并存缺陷的回归锁（B60 × 项 C）：义务 pending 的最终回复首发失败，
/// 持久化箱接下 → 内存续投箱不收。修复前两个箱都有这条消息，续投环
/// T+10 起按自己的退避再投，与持久化箱的 sweeper 并发在途。
#[tokio::test(start_paused = true)]
async fn pending_obligation_failure_stays_out_of_in_memory_box() {
    let (db, _dir) = temp_db();
    record_pending(&db, "task-9");
    let (mgr, ch) = manager_with_real_hook(&db).await;
    let tx = mgr.outbound_sender();

    tx.send(final_reply("task-9")).await.unwrap();
    // 虚拟时钟越过默认梯子的前两档（T+10 / T+40）：若误入内存箱，续投环
    // 这两个时刻都会再投。
    tokio::time::sleep(Duration::from_secs(45)).await;

    assert_eq!(ch.calls(), 1, "只有首发一次真实投递尝试");
    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(mgr.metrics().outbox_enqueued.load(Ordering::Relaxed), 0);
    let rows = durable_outbox(&db);
    assert_eq!(rows.len(), 1, "持久化箱接下重投");
    assert_eq!(rows[0].delivery_key, "task-9");
    assert_eq!(rows[0].attempts, 1);
    drop(tx);
}

/// 对照组：无 task_id 的普通回复，钩子不接管 → 内存续投箱照常兜底。
#[tokio::test(start_paused = true)]
async fn plain_reply_failure_uses_in_memory_box() {
    let (db, _dir) = temp_db();
    let (mgr, ch) = manager_with_real_hook(&db).await;
    let tx = mgr.outbound_sender();

    tx.send(OutboundMessage::new("dead", "chat-1", "plain reply"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert_eq!(ch.calls(), 1);
    assert_eq!(mgr.outbox_len(), 1);
    assert_eq!(mgr.metrics().outbox_enqueued.load(Ordering::Relaxed), 1);
    assert!(durable_outbox(&db).is_empty());
    drop(tx);
}

/// 移交形态（义务登记晚于首发）：首发失败时账上无义务行，钩子拒接 →
/// 消息进内存箱；义务行落库后重投再失败，钩子接管 → 消息从内存箱移交
/// 持久化箱（不弃投）。
#[tokio::test(start_paused = true)]
async fn late_obligation_moves_from_memory_box_to_durable_box() {
    let (db, _dir) = temp_db();
    let (mgr, ch) = manager_with_real_hook(&db).await;
    let tx = mgr.outbound_sender();

    tx.send(final_reply("task-late")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(mgr.outbox_len(), 1, "钩子拒接 → 内存箱先兜着");
    assert_eq!(ch.calls(), 1);

    // 义务行落库（pending），越过默认首档 10s → 重投失败 → 钩子接管。
    record_pending(&db, "task-late");
    tokio::time::sleep(Duration::from_secs(11)).await;

    assert_eq!(ch.calls(), 2, "首发 + 一次重投");
    assert_eq!(mgr.outbox_len(), 0, "已移交持久化箱");
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_exhausted
            .load(Ordering::Relaxed),
        0,
        "移交不是弃投"
    );
    let rows = durable_outbox(&db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].delivery_key, "task-late");
    assert_eq!(rows[0].attempts, 1);
    drop(tx);
}
