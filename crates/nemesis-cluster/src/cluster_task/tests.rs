use super::*;

fn make_task(task_id: &str, status: TaskStatus) -> ClusterTask {
    ClusterTask {
        task_id: task_id.to_string(),
        source: TaskSource {
            node_id: "node-a".to_string(),
            rpc_address: "127.0.0.1:9000".to_string(),
            session_key: "sess-1".to_string(),
        },
        status,
        content: "hello".to_string(),
        conversation: None,
        waiting_for_task_id: None,
        waiting_tool_call_id: None,
        callback_result: None,
        required_profession: None,
        async_usage_stash: None,
        mandate: None,
        dispatch_generation: None,
        board_unattended: None,
        created_at: chrono::Local::now().to_rfc3339(),
    }
}

// ---- 无人值守自动放行旗标（BUG 2026-12-03）wire 兼容 ----

#[test]
fn test_board_unattended_serde_roundtrip_and_old_payload_compat() {
    // Some(true) → JSON 顶层键在场（B 端 payload / tasks.json 同一结构）。
    let mut task = make_task("t-att", TaskStatus::Pending);
    task.board_unattended = Some(true);
    let json = serde_json::to_string(&task).unwrap();
    assert!(
        json.contains(r#""board_unattended":true"#),
        "顶层 wire 键必须序列化: {json}"
    );
    let back: ClusterTask = serde_json::from_str(&json).unwrap();
    assert_eq!(back.board_unattended, Some(true));

    // 旧 payload 缺键 → None（旧 A 端兼容，不挂守卫 = 旧行为）。
    let old: ClusterTask = serde_json::from_str(
        &serde_json::to_string(&make_task("t-old", TaskStatus::Pending)).unwrap(),
    )
    .unwrap();
    assert_eq!(old.board_unattended, None);
    let stripped = serde_json::to_value(make_task("t-strip", TaskStatus::Pending)).unwrap();
    let stripped = match stripped {
        serde_json::Value::Object(mut m) => {
            m.remove("board_unattended");
            m
        }
        other => panic!("task 必须序列化为 object: {other:?}"),
    };
    let no_key: ClusterTask = serde_json::from_value(serde_json::Value::Object(stripped)).unwrap();
    assert_eq!(no_key.board_unattended, None);
}

#[test]
fn test_create_and_get_task() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    let task = make_task("t1", TaskStatus::Pending);
    list.create_task(task);

    let got = list.get_task("t1").unwrap();
    assert_eq!(got.task_id, "t1");
    assert_eq!(got.status, TaskStatus::Pending);
    assert!(list.get_task("nonexistent").is_none());
}

#[test]
fn test_save_async_state_and_find() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    list.create_task(make_task("t1", TaskStatus::Running));

    list.save_async_state(
        "t1",
        "child-123".to_string(),
        "tc_abc".to_string(),
        serde_json::json!([{"role": "user", "content": "hi"}]),
    )
    .expect("save_async_state should succeed");

    let found = list.find_by_child_task_id("child-123").unwrap();
    assert_eq!(found, "t1");

    let task = list.get_task("t1").unwrap();
    assert_eq!(task.status, TaskStatus::WaitingRemote);
    assert_eq!(task.waiting_for_task_id.unwrap(), "child-123");
    assert_eq!(task.waiting_tool_call_id.unwrap(), "tc_abc");
    assert!(task.conversation.is_some());
    assert!(list.find_by_child_task_id("nonexistent").is_none());
}

#[test]
fn test_inject_callback() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    list.create_task(make_task("t1", TaskStatus::Running));
    list.save_async_state(
        "t1",
        "child-123".to_string(),
        "tc_abc".to_string(),
        serde_json::json!([{"role": "user", "content": "hi"}]),
    )
    .expect("save_async_state should succeed");

    list.inject_callback("t1", "response from remote")
        .expect("inject_callback should succeed");

    let task = list.get_task("t1").unwrap();
    assert_eq!(task.status, TaskStatus::Pending);
    assert_eq!(task.callback_result.unwrap(), "response from remote");
    assert!(task.waiting_for_task_id.is_none());
}

#[test]
fn test_complete_task() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    list.create_task(make_task("t1", TaskStatus::Running));
    list.complete_task("t1");
    assert!(list.get_task("t1").is_none());
}

#[test]
fn test_persist_and_restore() {
    let dir = std::env::temp_dir().join("cluster_test_persist");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    {
        let list = ClusterTaskList::new(&dir);
        list.create_task(make_task("t1", TaskStatus::Pending));
        list.save_async_state(
            "t1",
            "child-1".to_string(),
            "tc_1".to_string(),
            serde_json::json!([{"role": "user", "content": "hello"}]),
        )
        .expect("save_async_state should succeed");
        list.persist_to_disk().unwrap();
    }

    let list2 = ClusterTaskList::new(&dir);
    list2.restore_from_disk().unwrap();

    let task = list2.get_task("t1").unwrap();
    assert_eq!(task.task_id, "t1");
    assert_eq!(task.status, TaskStatus::WaitingRemote);
    assert_eq!(task.waiting_for_task_id.unwrap(), "child-1");

    let _ = std::fs::remove_dir_all(&dir);
}

/// NB-CODE-009：create_task_if_absent 受理即落盘——排队窗口（首个持久化点
/// save_async_state 之前）内崩溃，重启 restore_from_disk + recover_task_ids
/// 仍能拿回排队任务重提工作队列（不再凭空丢失）。重复受理（Err 分支）
/// 不产生第二个条目。
#[test]
fn test_create_if_absent_persists_queued_task_for_crash_recovery() {
    let dir = std::env::temp_dir().join("cluster_test_create_persist");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    {
        let list = ClusterTaskList::new(&dir);
        list.create_task_if_absent(make_task("t-queued", TaskStatus::Pending))
            .expect("create should succeed");
        // 不调用任何显式 persist——受理本身就是持久化点。
        // 重复受理走 Err 分支：同 id 在途被拒，不产生第二个条目。
        let dup = make_task("t-queued", TaskStatus::Pending);
        assert!(list.create_task_if_absent(dup).is_err());
    }

    // 重启视角：restore + recover 拿回排队任务。
    let list2 = ClusterTaskList::new(&dir);
    list2.restore_from_disk().unwrap();
    let recovered = list2.recover_task_ids();
    assert_eq!(recovered, vec!["t-queued".to_string()]);
    let task = list2.get_task("t-queued").unwrap();
    assert_eq!(task.status, TaskStatus::Pending);

    let _ = std::fs::remove_dir_all(&dir);
}

/// （三轮审计）：B 端 conversation 路径成分消毒——远端可控
/// task_id（含 `../`）落盘/删除都必须留在 data_dir/cluster/ 内，且恢复
/// 路径（tasks.json 索引原 id 反查）与写入对称。
#[test]
fn test_hostile_task_id_conversation_stays_in_cluster_dir() {
    let dir = std::env::temp_dir().join("cluster_test_t9_hostile");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let hostile = "../../t9_escape";
    let list = ClusterTaskList::new(&dir);
    list.create_task(make_task(hostile, TaskStatus::Pending));
    list.save_async_state(
        hostile,
        "child-1".to_string(),
        "tc_1".to_string(),
        serde_json::json!([{"role": "user", "content": "hello"}]),
    )
    .expect("save_async_state should succeed");

    // 落盘文件 = 消毒名；`../../t9_escape` 前缀是 `.. /.. /` 共 6 个
    // 非白名单字符（`../` × 2），1:1 映射 = 6 个 `_` → `______t9_escape`；
    // 裸名/逃逸位置都不存在。
    let cluster_dir = dir.join("cluster");
    let safe_file = cluster_dir.join("______t9_escape.json");
    assert!(safe_file.exists(), "会话快照必须落消毒名: {:?}", safe_file);
    assert!(
        !dir.join("t9_escape.json").exists(),
        "不得逃出 cluster 目录"
    );

    // 恢复对称：新实例按 tasks.json 索引里的原 id 反查同一消毒名。
    drop(list);
    let list2 = ClusterTaskList::new(&dir);
    list2.restore_from_disk().unwrap();
    let task = list2.get_task(hostile).expect("原 id 恢复");
    assert!(task.conversation.is_some(), "会话快照按同源消毒名找回");

    // complete_task 删除也走消毒名。
    list2.complete_task(hostile);
    assert!(!safe_file.exists(), "complete_task 必须删掉消毒名文件");
    assert!(list2.get_task(hostile).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

// -------------------------------------------------------------------------
// Additional unit tests
// -------------------------------------------------------------------------

#[test]
fn test_recover_resets_waiting_remote() {
    let dir = std::env::temp_dir().join("cluster_test_recover_waiting");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let list = ClusterTaskList::new(&dir);
    list.create_task(make_task("t-wr", TaskStatus::Running));
    list.save_async_state(
        "t-wr",
        "child-x".to_string(),
        "tc_x".to_string(),
        serde_json::json!([{"role": "user", "content": "test"}]),
    )
    .expect("save_async_state should succeed");

    let task = list.get_task("t-wr").unwrap();
    assert_eq!(task.status, TaskStatus::WaitingRemote);

    let recovered = list.recover_task_ids();
    assert_eq!(recovered, vec!["t-wr".to_string()]);

    let task = list.get_task("t-wr").unwrap();
    assert_eq!(task.status, TaskStatus::Pending);

    let list2 = ClusterTaskList::new(&dir);
    list2.restore_from_disk().unwrap();
    let restored = list2.get_task("t-wr").unwrap();
    assert_eq!(restored.task_id, "t-wr");
    assert_eq!(restored.status, TaskStatus::Pending);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_requeue_orphan_running_and_waiting_remote() {
    // 动态停启孤儿恢复（第七轮审计 T7）：stop() abort 硬杀执行中任务留
    // Running 孤儿 + WaitingRemote 回调丢失——requeue_orphan_running 把
    // 两态重置 Pending 供动态 start 重提队列；Pending 与终态不触碰。
    let dir = std::env::temp_dir().join("cluster_test_requeue_orphan");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let list = ClusterTaskList::new(&dir);
    list.create_task(make_task("t-orphan-running", TaskStatus::Running));
    list.create_task(make_task("t-queued", TaskStatus::Pending));
    list.create_task(make_task("t-done", TaskStatus::Running));
    list.complete_task("t-done");
    list.create_task(make_task("t-wr", TaskStatus::Running));
    list.save_async_state(
        "t-wr",
        "child-x".to_string(),
        "tc_x".to_string(),
        serde_json::json!([{"role": "user", "content": "test"}]),
    )
    .expect("save_async_state should succeed");

    let mut orphans = list.requeue_orphan_running();
    orphans.sort();
    assert_eq!(
        orphans,
        vec!["t-orphan-running".to_string(), "t-wr".to_string()],
        "only Running/WaitingRemote orphans are re-queued"
    );
    assert_eq!(
        list.get_task("t-orphan-running").unwrap().status,
        TaskStatus::Pending
    );
    assert_eq!(list.get_task("t-wr").unwrap().status, TaskStatus::Pending);
    assert_eq!(
        list.get_task("t-queued").unwrap().status,
        TaskStatus::Pending,
        "already-queued Pending must not be re-queued (it would run twice)"
    );
    assert!(
        list.get_task("t-done").is_none(),
        "completed task entry was removed by complete_task (terminal cleanup)"
    );

    // 第二次调用幂等：孤儿已全部转 Pending，无新增。
    assert!(list.requeue_orphan_running().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_recover_skips_completed_failed() {
    let dir = std::env::temp_dir().join("cluster_test_recover_skip");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let list = ClusterTaskList::new(&dir);
    list.create_task(make_task("t-done", TaskStatus::Running));
    list.create_task(make_task("t-fail", TaskStatus::Running));

    list.complete_task("t-done");
    list.update_status("t-fail", TaskStatus::Failed);

    let recovered = list.recover_task_ids();
    assert!(
        recovered.is_empty(),
        "Completed and Failed tasks should not be recovered"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_save_async_state_clears_old_child() {
    let dir = std::env::temp_dir().join("cluster_test_clear_old_child");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let list = ClusterTaskList::new(&dir);
    list.create_task(make_task("t-chain", TaskStatus::Running));

    list.save_async_state(
        "t-chain",
        "child-1".to_string(),
        "tc-1".to_string(),
        serde_json::json!([{"role": "user", "content": "hop1"}]),
    )
    .expect("save_async_state should succeed");
    assert_eq!(list.find_by_child_task_id("child-1").unwrap(), "t-chain");

    list.inject_callback("t-chain", "result-1")
        .expect("inject_callback should succeed");
    assert!(list.find_by_child_task_id("child-1").is_none());

    list.save_async_state(
        "t-chain",
        "child-2".to_string(),
        "tc-2".to_string(),
        serde_json::json!([{"role": "user", "content": "hop2"}]),
    )
    .expect("save_async_state should succeed");

    assert!(list.find_by_child_task_id("child-1").is_none());
    assert_eq!(list.find_by_child_task_id("child-2").unwrap(), "t-chain");

    let task = list.get_task("t-chain").unwrap();
    assert_eq!(task.waiting_for_task_id.unwrap(), "child-2");
    assert_eq!(task.waiting_tool_call_id.unwrap(), "tc-2");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_work_queue_fifo_ordering() {
    let queue = ClusterWorkQueue::new(10);

    queue.submit("t1".to_string()).unwrap();
    queue.submit("t2".to_string()).unwrap();
    queue.submit("t3".to_string()).unwrap();

    assert_eq!(queue.next().await.unwrap(), "t1");
    assert_eq!(queue.next().await.unwrap(), "t2");
    assert_eq!(queue.next().await.unwrap(), "t3");
}

#[tokio::test]
async fn test_work_queue_returns_none_on_close() {
    use std::time::Duration;

    let (tx, rx) = tokio::sync::mpsc::channel::<String>(2);
    tx.send("last".to_string()).await.unwrap();
    drop(tx);

    let (dummy_tx, _) = tokio::sync::mpsc::channel::<String>(1);
    let (dummy_prio_tx, dummy_prio_rx) = tokio::sync::mpsc::channel::<String>(1);
    let queue = ClusterWorkQueue {
        tx: dummy_tx,
        rx: Mutex::new(rx),
        prio_tx: dummy_prio_tx,
        prio_rx: Mutex::new(dummy_prio_rx),
    };

    assert_eq!(queue.next().await.unwrap(), "last");

    let result = tokio::time::timeout(Duration::from_secs(2), queue.next()).await;
    assert!(result.is_ok(), "next() should return quickly, not hang");
    assert!(
        result.unwrap().is_none(),
        "Expected None when all senders are dropped"
    );
}

// 压测②（三设备）：取证优先通道语义。
#[tokio::test]
async fn test_work_queue_priority_lane_jumps_fifo() {
    let queue = ClusterWorkQueue::new(10);

    // 先灌普通任务，再提交取证优先任务 → 下一轮取号取证绝对插队。
    queue.submit("normal-1".to_string()).unwrap();
    queue.submit("normal-2".to_string()).unwrap();
    queue
        .submit_priority(format!(
            "{}NB-9]",
            crate::cluster_task::SELFCHECK_PROMPT_MARKER
        ))
        .unwrap();

    assert_eq!(
        queue.next().await.unwrap(),
        "[取证请求 board_selfcheck:NB-9]"
    );
    assert_eq!(queue.next().await.unwrap(), "normal-1");
    assert_eq!(queue.next().await.unwrap(), "normal-2");
}

#[tokio::test]
async fn test_work_queue_priority_lane_drains_before_normal() {
    let queue = ClusterWorkQueue::new(10);

    queue.submit_priority("prio-1".to_string()).unwrap();
    queue.submit_priority("prio-2".to_string()).unwrap();
    queue.submit("normal-1".to_string()).unwrap();

    // 已在优先通道排队的项保持 FIFO，全部先于普通通道。
    assert_eq!(queue.next().await.unwrap(), "prio-1");
    assert_eq!(queue.next().await.unwrap(), "prio-2");
    assert_eq!(queue.next().await.unwrap(), "normal-1");
}

#[tokio::test]
async fn test_work_queue_priority_empty_keeps_fifo() {
    use std::time::Duration;

    // 优先通道为空时普通通道语义逐字节不变（不受 select 双等影响）。
    let queue = ClusterWorkQueue::new(10);
    queue.submit("n1".to_string()).unwrap();
    queue.submit("n2".to_string()).unwrap();
    assert_eq!(queue.next().await.unwrap(), "n1");
    assert_eq!(queue.next().await.unwrap(), "n2");

    // 优先通道满载时 submit_priority 诚实报错（与 submit 同形态）。
    let tiny = ClusterWorkQueue::new(1);
    tiny.submit_priority("occupant".to_string()).unwrap();
    let err = tiny.submit_priority("nope".to_string()).unwrap_err();
    assert!(err.contains("work queue full"), "unexpected error: {}", err);

    // 双通道全关 → None 快速返回（不悬挂）。
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(1);
    drop(tx);
    let (ptx, prx) = tokio::sync::mpsc::channel::<String>(1);
    drop(ptx);
    let closed = ClusterWorkQueue {
        // 字段 sender 与被关闭的通道无关（无人读的哑发送端）；
        // 两个 receiver（rx/prx）才是真正被关闭的一方。
        tx: tokio::sync::mpsc::channel(1).0,
        rx: Mutex::new(rx),
        prio_tx: tokio::sync::mpsc::channel(1).0,
        prio_rx: Mutex::new(prx),
    };
    let result = tokio::time::timeout(Duration::from_secs(2), closed.next()).await;
    assert!(result.is_ok(), "next() should return quickly, not hang");
    assert!(result.unwrap().is_none());
}

#[test]
fn test_crash_recovery_restores_conversation() {
    let dir = std::env::temp_dir().join("cluster_test_crash_recovery");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let conversation = serde_json::json!([
        {"role": "system", "content": "You are a helpful assistant."},
        {"role": "user", "content": "What is the weather in Tokyo?"},
        {"role": "assistant", "content": "Let me check that for you."},
        {"role": "tool", "content": "Sunny, 25°C"}
    ]);

    {
        let list = ClusterTaskList::new(&dir);
        list.create_task(make_task("t-crash", TaskStatus::Running));
        list.save_async_state(
            "t-crash",
            "child-crash".to_string(),
            "tc_crash".to_string(),
            conversation.clone(),
        )
        .expect("save_async_state should succeed");
    }

    let list2 = ClusterTaskList::new(&dir);
    list2.restore_from_disk().unwrap();

    let task = list2.get_task("t-crash").unwrap();
    assert_eq!(task.task_id, "t-crash");
    assert_eq!(task.status, TaskStatus::WaitingRemote);
    assert_eq!(task.waiting_for_task_id.unwrap(), "child-crash");
    assert_eq!(task.waiting_tool_call_id.unwrap(), "tc_crash");

    let restored_conv = task.conversation.expect("conversation should be restored");
    assert_eq!(restored_conv, conversation);
    assert_eq!(restored_conv.as_array().unwrap().len(), 4);

    let recovered = list2.recover_task_ids();
    assert_eq!(recovered, vec!["t-crash".to_string()]);

    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================
// coverage batch: Display variants, queue sender/full,
// persistence failure warns (data_dir-as-file, conversation
// delete failure), restore error arms (read/parse), terminal
// status skip on restore, corrupt conversation.ok() fallback,
// tasks.json write failure.
// ============================================================

#[test]
fn test_w3b_task_status_display_all_variants() {
    assert_eq!(TaskStatus::Pending.to_string(), "pending");
    assert_eq!(TaskStatus::Running.to_string(), "running");
    assert_eq!(TaskStatus::WaitingRemote.to_string(), "waiting_remote");
    assert_eq!(TaskStatus::Completed.to_string(), "completed");
    assert_eq!(TaskStatus::Failed.to_string(), "failed");
    assert_eq!(TaskStatus::Cancelled.to_string(), "cancelled");
}

#[tokio::test]
async fn test_w3b_work_queue_sender_clone_and_capacity_zero_submit() {
    let queue = ClusterWorkQueue::new(4);

    // sender() yields a clonable handle that feeds the same queue
    let sender = queue.sender();
    sender.send("via-sender".to_string()).await.unwrap();
    queue.submit("via-submit".to_string()).unwrap();

    assert_eq!(queue.next().await.unwrap(), "via-sender");
    assert_eq!(queue.next().await.unwrap(), "via-submit");

    // A capacity-1 queue pre-filled with one item emulates a full queue:
    // the next try_send must fail. (tokio mpsc panics on capacity 0.)
    let full = ClusterWorkQueue::new(1);
    full.submit("occupant".to_string()).unwrap();
    let err = full.submit("nope".to_string()).unwrap_err();
    assert!(err.contains("work queue full"), "unexpected error: {}", err);
}

#[test]
fn test_w3b_persistence_failures_when_data_dir_is_file() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"i am a file").unwrap();

    let list = ClusterTaskList::new(&blocker);
    list.create_task(make_task("t-w3b", TaskStatus::Running));

    // save_async_state: in-memory update succeeds, both disk writes fail → Err
    let res = list.save_async_state(
        "t-w3b",
        "child-w3b".to_string(),
        "tc_w3b".to_string(),
        serde_json::json!([{"role": "user", "content": "x"}]),
    );
    assert!(res.is_err(), "双持久化全败必须诚实返回 Err: {:?}", res);
    let task = list.get_task("t-w3b").unwrap();
    assert_eq!(task.status, TaskStatus::WaitingRemote);
    assert_eq!(task.waiting_for_task_id.as_deref(), Some("child-w3b"));

    // Direct persist fails at create_dir_all
    let err = list.persist_to_disk().unwrap_err();
    assert!(err.contains("Failed to create cluster dir"), "got: {}", err);

    // recover_task_ids still recovers in-memory tasks (persist warns)
    let recovered = list.recover_task_ids();
    assert_eq!(recovered, vec!["t-w3b".to_string()]);

    // complete_task still removes the task from memory (persist warns)
    list.complete_task("t-w3b");
    assert!(list.get_task("t-w3b").is_none());
}

#[test]
fn test_w3b_restore_missing_read_error_and_parse_error() {
    // 1. No tasks.json at all → Ok, empty
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.restore_from_disk().unwrap();
    assert!(list.get_task("anything").is_none());

    // 2. tasks.json is a DIRECTORY → read fails → Err
    std::fs::create_dir_all(dir.path().join("cluster").join("tasks.json")).unwrap();
    let err = list.restore_from_disk().unwrap_err();
    assert!(err.contains("Failed to read tasks.json"), "got: {}", err);

    // 3. tasks.json is invalid JSON → parse fails → Err
    let dir2 = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir2.path().join("cluster")).unwrap();
    std::fs::write(dir2.path().join("cluster").join("tasks.json"), "{not json").unwrap();
    let list2 = ClusterTaskList::new(dir2.path());
    let err2 = list2.restore_from_disk().unwrap_err();
    assert!(err2.contains("Failed to parse tasks.json"), "got: {}", err2);
}

#[test]
fn test_w3b_restore_skips_terminal_and_running_and_tolerates_corrupt_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = dir.path().join("cluster");
    std::fs::create_dir_all(&cluster).unwrap();

    // Hand-build a tasks.json covering: Running (skipped), Completed (skipped),
    // Failed (skipped), WaitingRemote with NO conversation field in the index
    // but a CORRUPT conversation file on disk (parse.ok() → None).
    let wr_corrupt = {
        let mut t = make_task("t-wr-corrupt", TaskStatus::WaitingRemote);
        t.conversation = None;
        t.waiting_for_task_id = Some("child-c".into());
        t
    };
    let tasks = serde_json::json!([
        make_task("t-running", TaskStatus::Running),
        make_task("t-completed", TaskStatus::Completed),
        make_task("t-failed", TaskStatus::Failed),
        wr_corrupt,
    ]);
    std::fs::write(
        cluster.join("tasks.json"),
        serde_json::to_string_pretty(&tasks).unwrap(),
    )
    .unwrap();
    std::fs::write(cluster.join("t-wr-corrupt.json"), "<<<not json>>>").unwrap();

    let list = ClusterTaskList::new(dir.path());
    list.restore_from_disk().unwrap();

    assert!(
        list.get_task("t-running").is_none(),
        "Running must not be restored"
    );
    assert!(list.get_task("t-completed").is_none());
    assert!(list.get_task("t-failed").is_none());
    let restored = list.get_task("t-wr-corrupt").unwrap();
    assert_eq!(restored.status, TaskStatus::WaitingRemote);
    assert!(
        restored.conversation.is_none(),
        "corrupt conversation file must degrade to None, not fail the restore"
    );
}

#[test]
fn test_w3b_complete_task_conversation_delete_failure_still_removes_task() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = dir.path().join("cluster");
    std::fs::create_dir_all(cluster.join("t-w3b-del.json")).unwrap(); // DIRECTORY at conv path

    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-w3b-del", TaskStatus::Running));
    list.complete_task("t-w3b-del");

    assert!(
        list.get_task("t-w3b-del").is_none(),
        "task must be removed from memory even when the conversation file delete fails"
    );
}

#[test]
fn test_w3b_persist_to_disk_write_failure_when_tasks_json_is_dir() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = dir.path().join("cluster");
    std::fs::create_dir_all(cluster.join("tasks.json")).unwrap(); // dir blocks the write

    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-w3b-w", TaskStatus::Pending));
    let err = list.persist_to_disk().unwrap_err();
    assert!(err.contains("Failed to write tasks.json"), "got: {}", err);
}

// ============================================================
// coverage: tracing field lines, conversation restore,
// recover_task_ids field lines.
// ============================================================

struct S4AllEventsSubscriber;
impl tracing::Subscriber for S4AllEventsSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::Id {
        tracing::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::Id, _follows: &tracing::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {}
    fn enter(&self, _span: &tracing::Id) {}
    fn exit(&self, _span: &tracing::Id) {}
}

fn s4_tracing_subscriber() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = tracing::subscriber::set_global_default(S4AllEventsSubscriber);
    });
}

/// save_async_state persists the conversation file next to tasks.json and the
/// tracing info fields evaluate under the subscriber (cluster_task.rs
/// 178-184, 415-417).
#[test]
fn test_s4_save_async_state_persists_conversation_file() {
    s4_tracing_subscriber();
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-s4-a", TaskStatus::Running));

    let conversation = serde_json::json!([{"role": "user", "content": "s4 hi"}]);
    list.save_async_state(
        "t-s4-a",
        "child-s4".to_string(),
        "tc_s4".to_string(),
        conversation.clone(),
    )
    .expect("save_async_state should succeed");

    let conv_path = dir.path().join("cluster").join("t-s4-a.json");
    assert!(conv_path.exists(), "conversation file must be persisted");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&conv_path).unwrap()).unwrap();
    assert_eq!(on_disk, conversation);

    // tasks.json index is persisted too.
    assert!(dir.path().join("cluster").join("tasks.json").exists());
}

/// inject_callback's success path evaluates its info fields under the
/// subscriber (cluster_task.rs 225-229).
#[test]
fn test_s4_inject_callback_fields() {
    s4_tracing_subscriber();
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-s4-b", TaskStatus::Running));
    list.save_async_state(
        "t-s4-b",
        "child-b".to_string(),
        "tc_b".to_string(),
        serde_json::json!([]),
    )
    .expect("save_async_state should succeed");

    list.inject_callback("t-s4-b", "s4 callback payload")
        .expect("inject_callback should succeed");

    let task = list.get_task("t-s4-b").unwrap();
    assert_eq!(task.status, TaskStatus::Pending);
    assert_eq!(task.callback_result.as_deref(), Some("s4 callback payload"));
    assert!(task.waiting_for_task_id.is_none());
}

/// persist_conversation with the target path blocked by a directory hits the
/// write-failure Err with field expressions (cluster_task.rs 281-287).
#[test]
fn test_s4_persist_conversation_write_failure_warns() {
    s4_tracing_subscriber();
    let dir = tempfile::tempdir().unwrap();
    let conv_path = dir.path().join("cluster").join("t-s4-c.json");
    std::fs::create_dir_all(&conv_path).unwrap(); // directory blocks the write

    let list = ClusterTaskList::new(dir.path());
    let res = list.persist_conversation("t-s4-c", &serde_json::json!([{"role": "user"}]));
    assert!(res.is_err(), "写盘失败必须诚实返回 Err: {:?}", res);

    // Path is still the blocking directory (nothing overwrote it).
    assert!(conv_path.is_dir());
}

/// restore_from_disk re-attaches a conversation from disk when tasks.json has
/// conversation: null for a WaitingRemote task (cluster_task.rs 320-327).
#[test]
fn test_s4_restore_from_disk_loads_conversation_file() {
    let dir = tempfile::tempdir().unwrap();
    let cluster_dir = dir.path().join("cluster");
    std::fs::create_dir_all(&cluster_dir).unwrap();

    // Index entry without an inline conversation snapshot.
    let task = make_task("t-s4-r", TaskStatus::WaitingRemote);
    std::fs::write(
        cluster_dir.join("tasks.json"),
        serde_json::to_string(&vec![task]).unwrap(),
    )
    .unwrap();
    // ...and the snapshot on disk.
    let conversation = serde_json::json!([{"role": "user", "content": "restored"}]);
    std::fs::write(
        cluster_dir.join("t-s4-r.json"),
        serde_json::to_string(&conversation).unwrap(),
    )
    .unwrap();

    let list = ClusterTaskList::new(dir.path());
    list.restore_from_disk().unwrap();

    let restored = list.get_task("t-s4-r").unwrap();
    assert_eq!(restored.conversation.as_ref().unwrap(), &conversation);
    assert_eq!(restored.status, TaskStatus::WaitingRemote);
}

/// recover_task_ids evaluates its per-arm info fields for Pending and
/// WaitingRemote tasks and the summary field line (cluster_task.rs 362-391).
#[test]
fn test_s4_recover_task_ids_fields_for_pending_and_waiting() {
    s4_tracing_subscriber();
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-s4-p", TaskStatus::Pending));
    list.create_task(make_task("t-s4-w", TaskStatus::WaitingRemote));
    list.create_task(make_task("t-s4-done", TaskStatus::Completed));

    let ids = list.recover_task_ids();
    assert_eq!(ids.len(), 2, "pending + waiting tasks are re-queued");
    assert!(ids.contains(&"t-s4-p".to_string()));
    assert!(ids.contains(&"t-s4-w".to_string()));

    // WaitingRemote was reset to Pending.
    assert_eq!(list.get_task("t-s4-w").unwrap().status, TaskStatus::Pending);
    // Completed untouched.
    assert_eq!(
        list.get_task("t-s4-done").unwrap().status,
        TaskStatus::Completed
    );
}

// ============================================================
// per-task cancel（cancel_task / 取消令牌 / 迟到回调守卫）
// ============================================================

#[test]
fn test_p4_cancel_queued_pending_task() {
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-p4-q", TaskStatus::Pending));

    assert_eq!(list.cancel_task("t-p4-q"), CancelOutcome::QueuedCancelled);
    assert_eq!(
        list.get_task("t-p4-q").unwrap().status,
        TaskStatus::Cancelled
    );

    // 取消后的任务不进持久化索引（终态同待遇）。
    list.persist_to_disk().unwrap();
    let on_disk: Vec<ClusterTask> = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("cluster/tasks.json")).unwrap(),
    )
    .unwrap();
    assert!(
        on_disk.iter().all(|t| t.task_id != "t-p4-q"),
        "cancelled task must be excluded from tasks.json"
    );

    // 重复取消 → AlreadyTerminal。
    assert_eq!(
        list.cancel_task("t-p4-q"),
        CancelOutcome::AlreadyTerminal {
            status: "cancelled".to_string()
        }
    );
}

#[test]
fn test_p4_cancel_waiting_remote_and_late_callback_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-p4-w", TaskStatus::Running));
    list.save_async_state(
        "t-p4-w",
        "child-p4".to_string(),
        "tc_p4".to_string(),
        serde_json::json!([{"role": "user", "content": "x"}]),
    )
    .expect("save_async_state should succeed");
    assert_eq!(
        list.get_task("t-p4-w").unwrap().status,
        TaskStatus::WaitingRemote
    );

    // WaitingRemote → QueuedCancelled（排队/等待态都不会再执行）。
    assert_eq!(list.cancel_task("t-p4-w"), CancelOutcome::QueuedCancelled);

    // 迟到的子任务回调：不得复活回 Pending——取消守卫直接回收任务。
    list.inject_callback("t-p4-w", "late child result")
        .expect("inject_callback should succeed");
    assert!(
        list.get_task("t-p4-w").is_none(),
        "late callback on cancelled task must clean it up, not revive it"
    );
}

#[test]
fn test_p4_cancel_running_task_fires_token() {
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-p4-r", TaskStatus::Running));

    let token = tokio_util::sync::CancellationToken::new();
    assert!(!token.is_cancelled());
    list.register_cancel_token("t-p4-r", token.clone());

    assert_eq!(list.cancel_task("t-p4-r"), CancelOutcome::RunningCancelled);
    assert!(token.is_cancelled(), "running cancel must fire the token");
    assert_eq!(
        list.get_task("t-p4-r").unwrap().status,
        TaskStatus::Cancelled
    );

    // run 结束路径：agent 注销令牌（幂等）。
    list.unregister_cancel_token("t-p4-r");
    list.unregister_cancel_token("t-p4-r"); // 双重注销不 panic
}

#[test]
fn test_p4_cancel_terminal_and_missing_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-p4-done", TaskStatus::Completed));
    list.create_task(make_task("t-p4-fail", TaskStatus::Failed));

    assert!(list.cancel_task("never-existed") == CancelOutcome::NotFound);
    assert_eq!(
        list.cancel_task("t-p4-done"),
        CancelOutcome::AlreadyTerminal {
            status: "completed".to_string()
        }
    );
    assert_eq!(
        list.cancel_task("t-p4-fail"),
        CancelOutcome::AlreadyTerminal {
            status: "failed".to_string()
        }
    );
}

/// NB-CODE-007：inject_callback 落盘后，崩溃恢复（新实例 restore_from_disk）
/// 拿到 Pending + callback_result + conversation——回调结果不再因重启丢失。
#[test]
fn test_inject_callback_persist_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(dir.path());
    list.create_task(make_task("t-persist", TaskStatus::Running));
    list.save_async_state(
        "t-persist",
        "child-1".to_string(),
        "call-1".to_string(),
        serde_json::json!([{"role": "user", "content": "go"}]),
    )
    .expect("save_async_state should succeed");

    list.inject_callback("t-persist", "the remote answer")
        .expect("inject_callback should succeed");

    // 模拟崩溃重启：全新实例从磁盘恢复。
    let revived = ClusterTaskList::new(dir.path());
    revived.restore_from_disk().unwrap();
    let task = revived.get_task("t-persist").expect("任务应从磁盘恢复");
    assert_eq!(task.status, TaskStatus::Pending);
    assert_eq!(task.callback_result.as_deref(), Some("the remote answer"));
    assert!(task.waiting_for_task_id.is_none());
    assert!(
        task.conversation
            .as_ref()
            .is_some_and(|c| c.to_string().contains("\"go\"")),
        "resume 所需 conversation 必须随恢复回来: {:?}",
        task.conversation
    );
}

// ---------------------------------------------------------------------------
// remove_terminal_tasks（BUG-3）：终态残留防御清扫
// ---------------------------------------------------------------------------

// 终态（Completed/Failed/Cancelled）条目被清扫，非终态（Pending/Running/
// WaitingRemote）原样保留；空表返回 0。
#[test]
fn test_remove_terminal_tasks_sweeps_only_terminal() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    list.create_task(make_task("t-done", TaskStatus::Completed));
    list.create_task(make_task("t-fail", TaskStatus::Failed));
    list.create_task(make_task("t-cancel", TaskStatus::Cancelled));
    list.create_task(make_task("t-pending", TaskStatus::Pending));
    list.create_task(make_task("t-running", TaskStatus::Running));
    list.create_task(make_task("t-waiting", TaskStatus::WaitingRemote));

    let swept = list.remove_terminal_tasks();
    assert_eq!(swept, 3, "恰好三条终态被清扫");
    assert!(list.get_task("t-done").is_none());
    assert!(list.get_task("t-fail").is_none());
    assert!(list.get_task("t-cancel").is_none());
    assert!(list.get_task("t-pending").is_some(), "Pending 保留");
    assert!(list.get_task("t-running").is_some(), "Running 保留");
    assert!(list.get_task("t-waiting").is_some(), "WaitingRemote 保留");

    // 幂等：再扫一遍无事可做。
    assert_eq!(list.remove_terminal_tasks(), 0);
}

// 空表清扫返回 0（周期调用的常态路径）。
#[test]
fn test_remove_terminal_tasks_empty_is_zero() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    assert_eq!(list.remove_terminal_tasks(), 0);
}

// ===========================================================================
// 出队执行原子化（begin_execution）
//
// 旧消费序列（nemesisbot/src/cluster_agent.rs 修复前 169/182/205）三步分离：
// get_task 读快照 → 内存检查 Cancelled → update_status(Running)。A 侧
// task_cancel 的 cancel_task() 落在检查与转移之间时（读 Pending → 过检 →
// 写 Cancelled），随后的 update_status(Running) 无条件覆盖终态——A 端已
// 收到 QueuedCancelled 承诺（「不会再执行」），任务却照常执行到底。
// 与 inject_callback 的 LOW-4 同族（先 get 读后 get_mut 写的 TOCTOU），
// 修复 = 同款 guard 内原子判定：begin_execution 把「取消判定 + Running
// 转移 + 快照返回」收进单个 DashMap get_mut 临界区。
// ===========================================================================

// Pending 任务正常出队：原子置 Running 并返回快照。
#[test]
fn test_begin_execution_starts_pending_task() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    list.create_task(make_task("t1", TaskStatus::Pending));

    let started = list.begin_execution("t1");
    let task = match started {
        DequeueOutcome::Started(t) => t,
        other => panic!("期望 Started，实际 {:?}", queue_outcome_tag(&other)),
    };
    assert_eq!(task.task_id, "t1");
    assert_eq!(list.get_task("t1").unwrap().status, TaskStatus::Running);
}

// 核心不变量：已取消任务出队 → 拒绝执行且终态**不被覆盖**为 Running。
// 旧两步序列在此场景失约（update_status(Running) 覆盖 Cancelled）。
#[test]
fn test_begin_execution_refuses_cancelled_task() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    list.create_task(make_task("t1", TaskStatus::Cancelled));

    let outcome = list.begin_execution("t1");
    assert!(
        matches!(outcome, DequeueOutcome::Cancelled(ref t) if t.task_id == "t1"),
        "已取消任务出队必须落 Cancelled 臂"
    );
    assert_eq!(
        list.get_task("t1").unwrap().status,
        TaskStatus::Cancelled,
        "Cancelled 终态不得被出队转移覆盖"
    );
}

// WaitingRemote 出队同样原子置 Running（恢复路径与旧无条件转移等价）。
#[test]
fn test_begin_execution_starts_waiting_remote_task() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    list.create_task(make_task("t1", TaskStatus::WaitingRemote));

    assert!(matches!(
        list.begin_execution("t1"),
        DequeueOutcome::Started(_)
    ));
    assert_eq!(list.get_task("t1").unwrap().status, TaskStatus::Running);
}

// 任务不存在（从未入册/已回收）→ Missing，不 panic 不转移。
#[test]
fn test_begin_execution_missing_task() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    assert!(matches!(
        list.begin_execution("ghost"),
        DequeueOutcome::Missing
    ));
}

// 出队置 Running 后取消仍可达：命中 Running 分支（token 打断路径）。
#[test]
fn test_cancel_after_begin_execution_hits_running_branch() {
    let list = ClusterTaskList::new(std::env::temp_dir());
    list.create_task(make_task("t1", TaskStatus::Pending));

    assert!(matches!(
        list.begin_execution("t1"),
        DequeueOutcome::Started(_)
    ));

    let token = tokio_util::sync::CancellationToken::new();
    list.register_cancel_token("t1", token.clone());
    assert_eq!(list.cancel_task("t1"), CancelOutcome::RunningCancelled);
    assert!(token.is_cancelled());
    assert_eq!(list.get_task("t1").unwrap().status, TaskStatus::Cancelled);
}

// DequeueOutcome 无 Debug 时的标签辅助（panic 消息可读）。
fn queue_outcome_tag(o: &DequeueOutcome) -> &'static str {
    match o {
        DequeueOutcome::Missing => "Missing",
        DequeueOutcome::Cancelled(_) => "Cancelled",
        DequeueOutcome::Started(_) => "Started",
    }
}

// ---：conv 文件损坏恢复必须有可见信号 --------------------
// 写侧 write_file_atomic 原子，读侧遇到的损坏只剩外部篡改/历史残留/磁盘问题
// （session 坏档 WARN 同族口径， 的漏网点）。跳过语义不变：
// 任务照常恢复（不炸、不带半吊子上下文），但 WARN 必须在。

#[derive(Clone)]
struct Bug282Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Bug282Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for Bug282Capture {
    type Writer = Bug282Capture;
    fn make_writer(&self) -> Self::Writer {
        self.clone()
    }
}

#[test]
fn test_bug282_corrupt_conversation_file_warns_and_restores_without_context() {
    let dir = tempfile::tempdir().unwrap();
    let cluster_dir = dir.path().join("cluster");
    std::fs::create_dir_all(&cluster_dir).unwrap();

    // 索引条目无内嵌 conversation + 盘上快照是坏 JSON（外部篡改/磁盘问题形态）。
    let task = make_task("t-bug282", TaskStatus::WaitingRemote);
    std::fs::write(
        cluster_dir.join("tasks.json"),
        serde_json::to_string(&vec![task]).unwrap(),
    )
    .unwrap();
    std::fs::write(cluster_dir.join("t-bug282.json"), b"{not valid json!!").unwrap();

    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(Bug282Capture(captured.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let list = ClusterTaskList::new(dir.path());
    list.restore_from_disk().unwrap();

    let logs = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("Corrupt conversation file"),
        "损坏 conv 必须有可见信号（warn），实际日志: {logs}"
    );
    // 跳过语义不变：任务照常恢复，不带半吊子上下文。
    let restored = list.get_task("t-bug282").unwrap();
    assert_eq!(restored.status, TaskStatus::WaitingRemote);
    assert!(restored.conversation.is_none());
}

// ---------------------------------------------------------------------------
// BUG-20261108-015：cancel_task「读状态→写 Cancelled」两步分离竞态
// （LOW-4 / BUG-20261029-140 同族第三成员——回调注入、出队两处已原子化，
// cancel_task 本体漏网）。
//
// 不变量：cancel 与 begin_execution 对同一 Pending 任务的并发裁决必须
// 互斥且诚实——
//   cancel 先赢 → QueuedCancelled + begin 必见 Cancelled（任务确实没跑）；
//   begin 先赢 → Started + cancel 必须如实命中 Running 分支（RunningCancelled
//   + token 发射）。
// 旧两步实现的可观察违反：begin 的 get_mut 恰落在 cancel 的 get 与
// update_status 之间 → cancel 返回 QueuedCancelled（「不会再执行」）但任务
// 已 Started 且 token 永不发射——取消失约、LLM token 白烧。
// ---------------------------------------------------------------------------

#[test]
fn test_cancel_vs_begin_execution_atomic_invariant() {
    for i in 0..300 {
        let dir = tempfile::tempdir().unwrap();
        let list = std::sync::Arc::new(ClusterTaskList::new(dir.path()));
        list.create_task(make_task("t-race", TaskStatus::Pending));

        let token = tokio_util::sync::CancellationToken::new();
        list.register_cancel_token("t-race", token.clone());

        let list_begin = list.clone();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let barrier_cancel = barrier.clone();

        let (begin_out, cancel_out) = std::thread::scope(|s| {
            let hb = s.spawn(move || {
                barrier.wait();
                list_begin.begin_execution("t-race")
            });
            let hc = s.spawn(move || {
                barrier_cancel.wait();
                list.cancel_task("t-race")
            });
            (hb.join().unwrap(), hc.join().unwrap())
        });

        match (begin_out, cancel_out) {
            // cancel 先赢：任务必须真的没被执行（begin 见 Cancelled 快照）。
            (DequeueOutcome::Cancelled(_), CancelOutcome::QueuedCancelled) => {}
            // begin 先赢：cancel 必须如实报告 Running 分支并发射 token。
            (DequeueOutcome::Started(_), CancelOutcome::RunningCancelled) => {
                assert!(
                    token.is_cancelled(),
                    "iter {i}: RunningCancelled must fire the token"
                );
            }
            // 违反不变量（旧两步实现竞态窗口的可观察形态）：
            // QueuedCancelled 承诺「不会再执行」，任务却已 Started 且
            // token 无人发射——取消失约。
            (DequeueOutcome::Started(_), CancelOutcome::QueuedCancelled) => {
                panic!(
                    "iter {i}: cancel returned QueuedCancelled ('will not run') \
                     but begin_execution already Started — 取消承诺失约（两步分离竞态）"
                );
            }
            (other_begin, other_cancel) => {
                panic!(
                    "iter {i}: unexpected outcomes: begin={other_begin:?} cancel={other_cancel:?}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-20261114-024 并发投递窗口补强：create_task_if_absent 原子受理
// ---------------------------------------------------------------------------

/// N 线程并发对同一 task_id 调 create_task_if_absent：恰好一个 Ok、其余
/// Err（在途状态），胜者条目内容保持自己的副本——检查与插入必须收在单个
/// DashMap entry 锁内（两步 get-then-insert 在并发下双登记双入队）。
#[test]
fn create_task_if_absent_concurrent_single_winner() {
    use std::sync::Arc;
    const N: usize = 8;
    let tmp = tempfile::tempdir().unwrap();
    let list = Arc::new(ClusterTaskList::new(tmp.path().join("tasks")));
    let barrier = Arc::new(std::sync::Barrier::new(N));
    let mut joins = Vec::new();
    for i in 0..N {
        let list = list.clone();
        let barrier = barrier.clone();
        joins.push(std::thread::spawn(move || {
            barrier.wait();
            let mut t = make_task("race-1", TaskStatus::Pending);
            t.content = format!("copy-{i}");
            (i, list.create_task_if_absent(t))
        }));
    }
    let mut winners = Vec::new();
    let mut losers = Vec::new();
    for j in joins {
        let (i, res) = j.join().unwrap();
        match res {
            Ok(()) => winners.push(i),
            Err(status) => losers.push((i, status)),
        }
    }
    assert_eq!(winners.len(), 1, "恰好一个受理，got winners={winners:?}");
    assert_eq!(losers.len(), N - 1, "其余全部拒绝，got losers={losers:?}");
    assert!(
        losers.iter().all(|(_, s)| *s == TaskStatus::Pending),
        "拒绝状态应报在途 Pending，got losers={losers:?}"
    );
    let winner = list.get_task("race-1").expect("胜者条目在册");
    assert_eq!(
        winner.content,
        format!("copy-{}", winners[0]),
        "在册内容必须是胜者自己的副本"
    );
}

/// 终态残留覆盖放行：Occupied + Completed/Failed/Cancelled → 覆盖为新任务
/// （complete_task 正常即移除；残留视为异常态，宁可放行不误伤合法重发，
/// 与顺序闸同纪律）。
#[test]
fn create_task_if_absent_overwrites_terminal_residue() {
    for terminal in [
        TaskStatus::Completed,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let list = ClusterTaskList::new(tmp.path().join("tasks"));
        list.create_task(make_task("residue-1", terminal));
        let fresh = {
            let mut t = make_task("residue-1", TaskStatus::Pending);
            t.content = "fresh".into();
            t
        };
        assert!(
            list.create_task_if_absent(fresh).is_ok(),
            "终态残留 {terminal:?} 必须放行覆盖"
        );
        let now = list.get_task("residue-1").expect("新任务入册");
        assert_eq!(now.status, TaskStatus::Pending);
        assert_eq!(now.content, "fresh");
    }
}

/// 在途三态逐一拒绝（Pending/Running/WaitingRemote），且原条目不被覆盖。
#[test]
fn create_task_if_absent_rejects_each_inflight_status() {
    for inflight in [
        TaskStatus::Pending,
        TaskStatus::Running,
        TaskStatus::WaitingRemote,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let list = ClusterTaskList::new(tmp.path().join("tasks"));
        let original = {
            let mut t = make_task("inflight-1", inflight);
            t.content = "original".into();
            t
        };
        list.create_task(original);
        let duplicate = {
            let mut t = make_task("inflight-1", TaskStatus::Pending);
            t.content = "duplicate".into();
            t
        };
        let err = list
            .create_task_if_absent(duplicate)
            .expect_err("在途三态必须拒绝");
        assert_eq!(err, inflight);
        let kept = list.get_task("inflight-1").expect("原条目仍在");
        assert_eq!(kept.content, "original", "原条目不被重发内容覆盖");
        assert_eq!(kept.status, inflight);
    }
}

/// 恢复重提按 created_at 排序（2026-11-14 审查发现 A）：受理顺序跨重启
/// 延续——乱序插入的三个任务恢复后按受理时刻 FIFO 返回；旧 tasks.json
/// 缺 created_at 键（serde default 空串）排最后，不丢任务。
#[test]
fn recover_task_ids_orders_by_created_at() {
    let tmp = tempfile::tempdir().unwrap();
    let list = ClusterTaskList::new(tmp.path().join("tasks"));

    let mut late = make_task("reco-late", TaskStatus::Pending);
    late.created_at = "2026-11-14T10:00:00+08:00".into();
    let mut early = make_task("reco-early", TaskStatus::Pending);
    early.created_at = "2026-11-14T08:00:00+08:00".into();
    let mut mid = make_task("reco-mid", TaskStatus::Pending);
    mid.created_at = "2026-11-14T09:00:00+08:00".into();
    // 旧格式任务：无 created_at 键（空串）→ 解析失败排最后。
    let mut legacy = make_task("reco-legacy", TaskStatus::Pending);
    legacy.created_at = String::new();

    // 故意乱序受理。
    list.create_task(late);
    list.create_task(early);
    list.create_task(mid);
    list.create_task(legacy);

    let ids = list.recover_task_ids();
    assert_eq!(
        ids,
        vec![
            "reco-early".to_string(),
            "reco-mid".to_string(),
            "reco-late".to_string(),
            "reco-legacy".to_string(),
        ],
        "按受理时刻 FIFO；缺时间戳的旧任务垫底"
    );
}

/// 背压提交（2026-11-14 审查发现 A）：容量满时 submit（try_send）诚实
/// 拒绝，submit_backpressure 等消费者腾位后成功——恢复路径零丢失。
#[tokio::test]
async fn submit_backpressure_waits_for_capacity() {
    let wq = ClusterWorkQueue::new(1);

    assert!(wq.submit("first".into()).is_ok(), "空队列快速入队");
    assert!(wq.submit("second".into()).is_err(), "满队列 try_send 拒绝");

    // 背压提交在满队列上阻塞；消费者取走后应成功。
    let wq2 = ClusterWorkQueue::new(1);
    wq2.submit("filler".into()).unwrap();
    let pending = wq2.submit_backpressure("backpressed".into());
    let (res, got) = tokio::join!(pending, wq2.next());
    assert!(res.is_ok(), "消费者腾位后背压提交成功");
    assert_eq!(got.as_deref(), Some("filler"), "先入队者先出");
    // 背压条目此刻已可取。
    let backpressed = wq2.next().await;
    assert_eq!(backpressed.as_deref(), Some("backpressed"));
}
