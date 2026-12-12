//! nb_bus handler 单测（master 侧：信封路由 / 幂等 / 额度 / sync；
//! worker 侧：wake.post 投递 / 下行 seq 幂等 / sync 过滤。
//! 不启动集群网络——Cluster::new 纯内存形态，RPC client 缺省 →
//! wake 投递路径安全 no-op）。

use super::*;

use nemesis_board::quota::{QuotaConfig, QuotaLedger};
use nemesis_cluster::cluster::Cluster;
use nemesis_cluster::types::ClusterConfig;

fn make_deps(store: Arc<nemesis_board::BoardStore>, quota: Arc<QuotaLedger>) -> MasterBusDeps {
    static WS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let cluster = Cluster::new(ClusterConfig {
        node_id: "node-master".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: String::new(),
    });
    MasterBusDeps {
        store,
        // workspace 唯一名防御：delivery.files 是该字段唯一落盘点
        // （board_bus.rs create_dir_all+write），当前 make_deps 消费者不触
        // 它，但固定名一旦被未来测试真写即同 pid 内并行互踩——对齐
        // unique_home 的 pid+seq 惯例消雷。
        workspace: std::env::temp_dir().join(format!(
            "board-bus-test-ws-{}-{}",
            std::process::id(),
            WS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )),
        quota,
        cluster: Arc::new(cluster),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        now_ms: Arc::new(|| chrono::Utc::now().timestamp_millis()),
    }
}

fn temp_store(name: &str) -> (Arc<nemesis_board::BoardStore>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-bustest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    store.ensure_default_channels().unwrap();
    (Arc::new(store), dir)
}

fn quota(thread_cap: u32) -> Arc<QuotaLedger> {
    Arc::new(QuotaLedger::new(QuotaConfig {
        max_agent_turns_per_thread: thread_cap,
        hourly_budget_per_node: 0,
        rate_limit_per_min: 0,
    }))
}

/// 上行 comment.post 信封（worker 侧会构造的形状）。
fn post_payload(
    client_msg_id: &str,
    thread_kind: &str,
    thread_id: i64,
    content: &str,
) -> serde_json::Value {
    serde_json::json!({
        "v": 1, "ns": "board", "op": "comment.post", "corr_id": "c-1",
        "_rpc": {"from": "node-b"},
        "body": {
            "client_msg_id": client_msg_id,
            "thread": {"kind": thread_kind, "id": thread_id},
            "sender": {"type": "agent", "id": "node-b"},
            "content": content,
            "reply_to": null,
            "kind_tag": "text",
        }
    })
}

fn parse_reply(
    reply: Result<serde_json::Value, String>,
) -> (bool, Option<String>, serde_json::Value) {
    let v = reply.expect("handler never errs");
    let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
    let code = v
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(|c| c.as_str())
        .map(|s| s.to_string());
    (ok, code, v)
}

#[test]
fn test_rejects_bad_envelope_and_unknown_routes() {
    let (store, dir) = temp_store("route");
    let deps = make_deps(store.clone(), quota(8));

    // 缺 ns/op → bad_envelope。
    let (ok, code, _) = parse_reply(handle_nb_bus(&deps, serde_json::json!({"v": 1})));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::BAD_ENVELOPE)
    );

    // 版本不符 → bad_envelope。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 99, "ns": "board", "op": "sync"}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::BAD_ENVELOPE)
    );

    // 未知 ns / op → 各自错误码。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "file", "op": "read"}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::UNKNOWN_NS)
    );

    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "board", "op": "nope"}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::UNKNOWN_OP)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_comment_post_validation_errors() {
    let (store, dir) = temp_store("validation");
    let deps = make_deps(store.clone(), quota(8));

    // 缺 client_msg_id / thread / sender / content 逐个 VALIDATION。
    // （带 _rpc.from——身份闸在此四臂之前，不带会被身份错误短路而测不到
    // 目标字段臂。）
    for payload in [
        serde_json::json!({"v": 1, "ns": "board", "op": "comment.post",
            "_rpc": {"from": "node-b"}, "body": {}}),
        serde_json::json!({"v": 1, "ns": "board", "op": "comment.post",
            "_rpc": {"from": "node-b"},
            "body": {"client_msg_id": "x"}}),
        serde_json::json!({"v": 1, "ns": "board", "op": "comment.post",
            "_rpc": {"from": "node-b"},
            "body": {"client_msg_id": "x", "thread": {"kind": "channel", "id": 1}}}),
        serde_json::json!({"v": 1, "ns": "board", "op": "comment.post",
            "_rpc": {"from": "node-b"},
            "body": {"client_msg_id": "x", "thread": {"kind": "channel", "id": 1},
                "sender": {"type": "agent", "id": "node-b"}}}),
    ] {
        let (ok, code, _) = parse_reply(handle_nb_bus(&deps, payload));
        assert!(!ok);
        assert_eq!(
            code.as_deref(),
            Some(nemesis_cluster::envelope::error_code::VALIDATION)
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261107-008：comment.post 身份闸——sender 必须与传输层一致
/// （type=agent + id=_rpc.from）。三拒绝臂（缺 _rpc.from / id 冒名 /
/// type 冒充人类）+ type 缺省正控（缺省 agent 放行）。否则 worker 可
/// 轮换 sender.id 绕额度三闸、sender.type="admin" 冒充人类（actor_label
/// 信任标签）、冒名他节点污染溯源（swarm-impl-plan 原始契约回归）。
#[tokio::test]
async fn comment_post_rejects_sender_identity_mismatch() {
    let (store, dir) = temp_store("identity-gate");
    let deps = make_deps(store.clone(), quota(8));
    let ch = store.get_channel_by_name("#dev").unwrap().unwrap();
    let payload_with = |from: serde_json::Value, sender: serde_json::Value| {
        serde_json::json!({
            "v": 1, "ns": "board", "op": "comment.post", "corr_id": "id-1",
            "_rpc": from,
            "body": {
                "client_msg_id": "id-1",
                "thread": {"kind": "channel", "id": ch.id},
                "sender": sender,
                "content": "hello",
                "reply_to": null,
                "kind_tag": "text",
            }
        })
    };
    let sender_b = serde_json::json!({"type": "agent", "id": "node-b"});
    let sender_c = serde_json::json!({"type": "agent", "id": "node-c"});
    let sender_admin = serde_json::json!({"type": "admin", "id": "node-b"});

    // ① 缺 _rpc.from（本地误调/伪造面）。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        payload_with(serde_json::Value::Null, sender_b.clone()),
    ));
    assert!(!ok, "缺 _rpc.from 必须拒绝");
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );

    // ② sender.id 冒名（node-c 假冒 node-b）。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        payload_with(serde_json::json!({"from": "node-b"}), sender_c),
    ));
    assert!(!ok, "sender.id 与 _rpc.from 不一致必须拒绝");
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );

    // ③ sender.type="admin" 冒充人类。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        payload_with(serde_json::json!({"from": "node-b"}), sender_admin),
    ));
    assert!(!ok, "sender.type=admin 冒充必须拒绝");
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );

    // ④ 正控：type 缺省（=agent）+ id 与 from 一致 → 放行。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        payload_with(
            serde_json::json!({"from": "node-b"}),
            serde_json::json!({"id": "node-b"}),
        ),
    ));
    assert!(ok, "type 缺省 + 身份一致应放行（code={code:?}）");

    // 拒绝臂不落库（正控 1 条 + kind_tag 常规路径无关）。
    assert_eq!(
        store
            .list_channel_messages(ch.id, 0, i64::MAX)
            .unwrap()
            .len(),
        1
    );
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// D11-1（2026-10-13 第 6 轮审计）：远端 kind_tag 白名单——保留类型
/// （system/status_change/comment）worker 上行 VALIDATION 拒绝（否则
/// worker 自选 ctype 落成系统/状态变更/普通评论形态）；正常 tag 放行。
/// tokio::test：放行腿会走到 wake 派发的 tokio::spawn（无 reactor 即 panic）。
#[tokio::test]
async fn comment_post_rejects_reserved_kind_tags_from_remote() {
    let (store, dir) = temp_store("kind-tag-guard");
    let deps = make_deps(store.clone(), quota(8));
    let ch = store.get_channel_by_name("#dev").unwrap().unwrap();
    let payload_with_tag = |id: &str, tag: &str| {
        serde_json::json!({
            "v": 1, "ns": "board", "op": "comment.post", "corr_id": "c-1",
            "_rpc": {"from": "node-b"},
            "body": {
                "client_msg_id": id,
                "thread": {"kind": "channel", "id": ch.id},
                "sender": {"type": "agent", "id": "node-b"},
                "content": "hello",
                "reply_to": null,
                "kind_tag": tag,
            }
        })
    };
    for tag in ["system", "status_change", "comment"] {
        let (ok, code, _) = parse_reply(handle_nb_bus(&deps, payload_with_tag(tag, tag)));
        assert!(!ok, "kind_tag={tag} 必须拒绝");
        assert_eq!(
            code.as_deref(),
            Some(nemesis_cluster::envelope::error_code::VALIDATION),
            "kind_tag={tag}"
        );
    }
    // 正常 tag 放行（worker 常态 discussion/text + 协议余量 + 缺省空）。
    for (i, tag) in ["discussion", "text", "question", "delivery", ""]
        .iter()
        .enumerate()
    {
        let (ok, code, _) = parse_reply(handle_nb_bus(
            &deps,
            payload_with_tag(&format!("ok-{i}"), tag),
        ));
        assert!(ok, "kind_tag={tag:?} 必须放行: {code:?}");
    }
    // 拒绝路径不落库。
    let msgs = store.list_channel_messages(ch.id, 0, 100).unwrap();
    assert_eq!(msgs.len(), 5, "只有 5 条放行消息落库");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_comment_post_happy_path_and_idempotent() {
    let (store, dir) = temp_store("happy");
    let deps = make_deps(store.clone(), quota(8));
    let ch = store.get_channel_by_name("#dev").unwrap().unwrap();

    let payload = post_payload("u-1", "channel", ch.id, "第一条");
    let (ok, code, body) = parse_reply(handle_nb_bus(&deps, payload));
    assert!(ok, "code={code:?}");
    assert!(body.get("body").and_then(|b| b.get("seq")).is_some());

    // 落库可见。
    let msgs = store.list_channel_messages(ch.id, 0, 100).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].content, "第一条");

    // 同 id 重发 → 相同首响，不重复落库。
    let (ok2, _, body2) = parse_reply(handle_nb_bus(
        &deps,
        post_payload("u-1", "channel", ch.id, "第一条"),
    ));
    assert!(ok2);
    assert_eq!(body.get("body"), body2.get("body"));
    assert_eq!(store.list_channel_messages(ch.id, 0, 100).unwrap().len(), 1);

    // 异步 wake 任务安全结束（无 RPC client → no-op 不 panic）。
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_comment_post_quota_denied() {
    let (store, dir) = temp_store("quota");
    let deps = make_deps(store.clone(), quota(1));
    let ch = store.get_channel_by_name("#dev").unwrap().unwrap();

    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps,
        post_payload("q-1", "channel", ch.id, "第一条"),
    ));
    assert!(ok);
    // 线程额度=1 → 第二条 quota_exhausted（消息不落库）。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        post_payload("q-2", "channel", ch.id, "第二条"),
    ));
    assert!(!ok);
    assert_eq!(code.as_deref(), Some("quota_exhausted"));
    assert_eq!(store.list_channel_messages(ch.id, 0, 100).unwrap().len(), 1);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_sync_returns_ledger_entries() {
    let (store, dir) = temp_store("sync");
    let deps = make_deps(store.clone(), quota(8));
    let ch = store.get_channel_by_name("#dev").unwrap().unwrap();
    let issue = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "同步".to_string(),
            ..Default::default()
        })
        .unwrap();
    let _ = handle_nb_bus(&deps, post_payload("s-1", "channel", ch.id, "频道一"));
    let _ = handle_nb_bus(&deps, post_payload("s-2", "issue", issue.id, "评论一"));

    let (ok, code, body) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "board", "op": "sync", "body": {"since_seq": 0}}),
    ));
    assert!(ok, "code={code:?}");
    let messages = body
        .get("body")
        .and_then(|b| b.get("messages"))
        .and_then(|m| m.as_array())
        .expect("messages array");
    assert_eq!(messages.len(), 2);
    assert_eq!(
        body["body"]["latest_seq"],
        body["body"]["messages"][1]["seq"]
    );

    // since_seq 游标：只取增量。
    let (ok, _, body) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "board", "op": "sync", "body": {"since_seq": 1}}),
    ));
    assert!(ok);
    assert_eq!(body["body"]["messages"].as_array().unwrap().len(), 1);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Worker 侧（wake.post 下行 + G8 sync 过滤）
// ---------------------------------------------------------------------------

/// worker 侧组装依赖（含活跃 inbox——调用方需要时自行 set_sender）。
fn make_worker_deps(
    self_id: &str,
) -> (
    WorkerBusDeps,
    Arc<crate::cluster::cluster_agent::DiscussionInbox>,
) {
    let inbox = Arc::new(crate::cluster::cluster_agent::DiscussionInbox::new());
    let deps = WorkerBusDeps {
        self_node_id: self_id.to_string(),
        node_name: "Node-Alpha".to_string(),
        node_role: "worker".to_string(),
        node_category: "dev".to_string(),
        inbox: inbox.clone(),
        wake_state: Arc::new(WorkerWakeState::new()),
    };
    (deps, inbox)
}

/// 统一 handler 组装（BUG-20261118 全员装配形态）：master ∪ worker。
fn make_unified_deps(master: MasterBusDeps, worker: WorkerBusDeps) -> UnifiedBusDeps {
    UnifiedBusDeps { master, worker }
}

/// master wake.post 下行信封（build_wake_envelope 的形状）。
fn wake_payload(
    thread_kind: &str,
    thread_id: i64,
    seq: i64,
    content: &str,
    from_node: &str,
) -> serde_json::Value {
    serde_json::json!({
        "v": 1, "ns": "board", "op": "wake.post", "corr_id": "w-1",
        "_rpc": {"from": from_node},
        "body": {
            "seq": seq,
            "event": "mention",
            "thread": {"kind": thread_kind, "id": thread_id, "title": "标题",
                "messages": [{"sender": "node-master", "content": "早", "at": 1}]},
            "new_message": {"sender": "node-master", "sender_kind": "agent", "content": content, "at": 2},
            "reply_hint": {"reply_to": seq, "max_turns_left": 5},
        }
    })
}

#[test]
fn test_worker_wake_state_seq_semantics() {
    let state = WorkerWakeState::new();
    // 新线程：更大 seq 才要处理。
    assert!(state.peek("issue:1", 3));
    assert!(!state.peek("issue:1", 0));
    state.commit("issue:1", 3);
    // commit 后同 seq / 更小 seq 幂等丢弃；标记参与线程。
    assert!(!state.peek("issue:1", 3));
    assert!(!state.peek("issue:1", 2));
    assert!(state.is_participated("issue:1"));
    assert!(!state.is_participated("channel:9"));
    // 水位单调推进（回退值不生效）。
    state.advance_watermark(10);
    state.advance_watermark(5);
    assert_eq!(state.watermark(), 10);
}

#[tokio::test]
async fn test_worker_wake_post_happy_duplicate_and_routing() {
    let (deps, inbox) = make_worker_deps("node-b");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    inbox.set_sender(tx);

    // happy path：ok + queued:true，事件完整落箱（含 _rpc.from 注入的 from_node）。
    let reply = handle_worker_nb_bus(
        &deps,
        wake_payload("issue", 7, 4, "@node-b 看这个", "node-master"),
    );
    let v = reply.expect("handler never errs");
    assert!(v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false));
    assert_eq!(v["body"]["queued"], serde_json::json!(true));
    let event = rx.recv().await.expect("event delivered");
    assert_eq!(event.thread_kind, "issue");
    assert_eq!(event.thread_id, 7);
    assert_eq!(event.seq, 4);
    assert_eq!(event.event, "mention");
    assert_eq!(event.from_node, "node-master");
    assert_eq!(event.new_content, "@node-b 看这个");
    assert_eq!(event.sender_kind, "agent");
    assert_eq!(event.max_turns_left, 5);
    assert_eq!(event.reply_to, Some(4));
    assert_eq!(event.messages.len(), 1);

    // 同 seq 重发（RPC 层重传）→ duplicate:true，不再入队（下行侧）。
    let reply = handle_worker_nb_bus(
        &deps,
        wake_payload("issue", 7, 4, "@node-b 看这个", "node-master"),
    );
    let v = reply.expect("handler never errs");
    assert!(v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false));
    assert_eq!(v["body"]["duplicate"], serde_json::json!(true));
    assert!(rx.try_recv().is_err(), "duplicate must not enqueue");

    // 更大 seq 正常入队；worker 收 ns/op 错误码与 master 同表。
    let reply = handle_worker_nb_bus(&deps, wake_payload("issue", 7, 5, "again", "node-master"));
    assert!(reply.unwrap().get("ok").unwrap().as_bool().unwrap());
    assert!(rx.try_recv().is_ok());
    let (ok, code) = {
        let v = handle_worker_nb_bus(
            &deps,
            serde_json::json!({"v": 1, "ns": "file", "op": "read"}),
        )
        .unwrap();
        (
            v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false),
            v.pointer("/error/code")
                .and_then(|c| c.as_str())
                .map(String::from),
        )
    };
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::UNKNOWN_NS)
    );
}

#[test]
fn test_worker_wake_post_validation_errors() {
    let (deps, _inbox) = make_worker_deps("node-b");
    // 逐个抽掉必填字段 → VALIDATION。
    for body in [
        serde_json::json!({}),
        serde_json::json!({"thread": {"id": 1}}),
        serde_json::json!({"thread": {"kind": "issue", "id": 1}}),
        serde_json::json!({"thread": {"kind": "issue", "id": 1},
            "new_message": {"content": "x"}}),
        serde_json::json!({"thread": {"kind": "issue", "id": 1},
            "new_message": {"sender": "m", "content": "x"}}),
    ] {
        let payload = serde_json::json!({"v": 1, "ns": "board", "op": "wake.post", "body": body});
        let v = handle_worker_nb_bus(&deps, payload).expect("handler never errs");
        assert!(!v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false));
        assert_eq!(
            v.pointer("/error/code").and_then(|c| c.as_str()),
            Some(nemesis_cluster::envelope::error_code::VALIDATION),
            "body={body}"
        );
    }
}

#[tokio::test]
async fn test_worker_wake_post_max_turns_left_out_of_range() {
    // BUG-20261124-015：reply_hint.max_turns_left 越域（> u32::MAX）按
    // 「未设」落 u32::MAX（=不限哨兵）——裸 `as u32` 截断会把 2^32 截成
    // 0 =「无剩余轮次」（对端上报巨大上限反而被判立即耗尽，调度语义反转）。
    let (deps, inbox) = make_worker_deps("node-b");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    inbox.set_sender(tx);

    let mut payload = wake_payload("issue", 9, 1, "@node-b 越域", "node-master");
    payload["body"]["reply_hint"]["max_turns_left"] = serde_json::json!(4_294_967_296u64);
    let reply = handle_worker_nb_bus(&deps, payload);
    let v = reply.expect("handler never errs");
    assert!(v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false));
    let event = rx.recv().await.expect("event delivered");
    assert_eq!(
        event.max_turns_left,
        u32::MAX,
        "越域值按未设落不限哨兵，不得截成 0"
    );

    // u32::MAX 边界内合法值透传。
    let mut payload = wake_payload("issue", 9, 2, "@node-b 边界", "node-master");
    payload["body"]["reply_hint"]["max_turns_left"] = serde_json::json!(4_294_967_295u64);
    let reply = handle_worker_nb_bus(&deps, payload);
    assert!(
        reply
            .expect("handler never errs")
            .get("ok")
            .unwrap()
            .as_bool()
            .unwrap()
    );
    let event = rx.recv().await.expect("event delivered");
    assert_eq!(event.max_turns_left, u32::MAX, "边界内 u32::MAX 透传");
}

#[tokio::test]
async fn test_worker_wake_post_send_failure_not_committed() {
    let (deps, inbox) = make_worker_deps("node-b");
    // 无活跃 loop（cluster 停了）→ send 失败 → UNAVAILABLE，且**不记账**
    // （peek 仍为真：下一拍 board.sync / 重发可重处理）。
    let v = handle_worker_nb_bus(&deps, wake_payload("issue", 7, 4, "hi", "node-master"))
        .expect("handler never errs");
    assert!(!v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false));
    assert_eq!(
        v.pointer("/error/code").and_then(|c| c.as_str()),
        Some(nemesis_cluster::envelope::error_code::UNAVAILABLE)
    );
    assert!(
        deps.wake_state.peek("issue:7", 4),
        "send failure must not commit"
    );

    // loop 起来之后同一 seq 重发 → 正常入队（证明上面确实没记账）。
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    inbox.set_sender(tx);
    let v = handle_worker_nb_bus(&deps, wake_payload("issue", 7, 4, "hi", "node-master"))
        .expect("handler never errs");
    assert!(v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false));
    assert!(rx.try_recv().is_ok());
}

#[test]
fn test_sync_entry_targets_me() {
    let (deps, _inbox) = make_worker_deps("node-b");

    // 自己的发言永不唤醒自己。
    assert!(!sync_entry_targets_me(
        &deps,
        "@node-b 自问自答",
        "node-b",
        "channel:1"
    ));
    // 提到 id / name（大小写不敏感）→ 真。
    assert!(sync_entry_targets_me(
        &deps,
        "请 @node-b 确认",
        "node-master",
        "channel:1"
    ));
    assert!(sync_entry_targets_me(
        &deps,
        "@node-alpha 帮忙看下",
        "node-master",
        "channel:1"
    ));
    // @role: 命中拓扑角色（worker）或功能类别（dev）→ 真。
    assert!(sync_entry_targets_me(
        &deps,
        "@role:worker 都来看",
        "node-master",
        "channel:1"
    ));
    assert!(sync_entry_targets_me(
        &deps,
        "@role:dev 集合",
        "node-master",
        "channel:1"
    ));
    // @role: 未命中类别 → 假。
    assert!(!sync_entry_targets_me(
        &deps,
        "@role:qa 看这里",
        "node-master",
        "channel:1"
    ));
    // 无提及且未参与 → 假。
    assert!(!sync_entry_targets_me(
        &deps,
        "大家辛苦了",
        "node-master",
        "channel:1"
    ));
    // 参与过的线程（wake 处理过）→ 无提及也真（G8「我参与的线程」）。
    deps.wake_state.commit("channel:2", 1);
    assert!(sync_entry_targets_me(
        &deps,
        "后续讨论",
        "node-master",
        "channel:2"
    ));
}

/// 游标推进回归（2026-09-18 T26 根因）：sync 第一拍跑在 cluster agent
/// loop 就绪之前 → inbox.send 失败。此前 advance_watermark 无条件推进
/// latest → 该条目被跳过且永不重拉，补拉机制自己吞掉 wake 事件，离线
/// 韧性失效。修复后失败条目前停住，下一拍重拉重试。
#[test]
fn test_sync_advance_target_holds_back_on_undelivered() {
    // 无失败 → 推进到 master latest（见过的不重拉）。
    assert_eq!(sync_advance_target(None, 10), 10);
    assert_eq!(sync_advance_target(None, 0), 0);
    // 有失败条目（seq=10）→ 停在它之前，下一拍 since_seq=9 重拉重试。
    assert_eq!(sync_advance_target(Some(10), 10), 9);
    // 多个失败条目取最小（乱序防御）。
    assert_eq!(sync_advance_target(Some(12), 15), 11);
    // 失败条目 seq 异常大于 latest（响应乱序）→ 不越过 latest。
    assert_eq!(sync_advance_target(Some(15), 10), 10);
}

// -------------------------------------------------------------------------
// 批次 E：dashboard 本地发言入口（post_discussion_locally / LocalDiscussionIngress）
// -------------------------------------------------------------------------

use nemesis_board::service::DiscussionIngress as _;

#[tokio::test]
async fn test_local_post_ingress_happy_and_idempotent() {
    let (store, dir) = temp_store("local-post");
    let deps = make_deps(store.clone(), quota(8));
    let ingress = LocalDiscussionIngress { deps };

    let first = ingress
        .post(
            &Actor::admin("zoo"),
            thread_kind::CHANNEL,
            1,
            "dash-1",
            "大家好",
            None,
            "text",
        )
        .expect("local post ok");
    assert!(first["message_id"].as_i64().unwrap() > 0);
    assert!(first["seq"].as_i64().unwrap() > 0);

    // 落库：channel_message 一行，sender=admin/zoo。
    let msgs = store.list_channel_messages(1, 0, 10).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].sender.kind, "admin");
    assert_eq!(msgs[0].sender.id, "zoo");
    assert_eq!(msgs[0].content, "大家好");

    // 同 client_msg_id 重发 → 缓存首响，不重复落库。
    let second = ingress
        .post(
            &Actor::admin("zoo"),
            thread_kind::CHANNEL,
            1,
            "dash-1",
            "大家好",
            None,
            "text",
        )
        .expect("duplicate returns cached first response");
    assert_eq!(first, second);
    assert_eq!(store.list_channel_messages(1, 0, 10).unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_local_post_quota_denial_maps_to_message() {
    let (store, dir) = temp_store("local-quota");
    let deps = make_deps(store.clone(), quota(1));
    let ingress = LocalDiscussionIngress { deps };

    ingress
        .post(
            &Actor::admin("zoo"),
            thread_kind::CHANNEL,
            1,
            "d-1",
            "第一条",
            None,
            "text",
        )
        .expect("first post within quota");
    let err = ingress
        .post(
            &Actor::agent("node-b"),
            thread_kind::CHANNEL,
            1,
            "d-2",
            "第二条",
            None,
            "text",
        )
        .expect_err("thread quota exhausted → denied");
    assert!(err.starts_with("[quota_exhausted]"), "got: {err}");
    // 拒绝不落库（护栏语义：被拦下的发言不留痕于消息表）。
    assert_eq!(store.list_channel_messages(1, 0, 10).unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

// =======================================================================
// （2026-09-09） WorkerWakeState 持久化——重启零重放
// =======================================================================

#[test]
fn test_wake_state_load_missing_file_starts_empty() {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-wakestate-g8-{}-missing",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("board_wake_state.json");

    // 无文件 → 空账起步，不炸；peek 按未见过处理。
    let state = WorkerWakeState::load_or_create(path.clone());
    assert!(state.peek("t1", 5), "missing snapshot → all seqs fresh");
    assert_eq!(state.watermark(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_wake_state_commit_persists_and_survives_reload() {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-wakestate-g8-{}-reload",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("board_wake_state.json");

    // 实例 1：commit + advance。
    let state = WorkerWakeState::load_or_create(path.clone());
    state.commit("t1", 7);
    state.commit("t2", 3);
    state.advance_watermark(9);
    assert!(path.exists(), "commit must persist snapshot");

    // 实例 2（模拟重启）：水位接续——旧 seq 不再当作新鲜。
    let reloaded = WorkerWakeState::load_or_create(path.clone());
    assert!(
        !reloaded.peek("t1", 7),
        "old seq must not replay after restart"
    );
    assert!(
        !reloaded.peek("t1", 3),
        "older seq must not replay after restart"
    );
    assert!(reloaded.peek("t1", 8), "newer seq is still fresh");
    assert!(!reloaded.peek("t2", 3));
    assert_eq!(reloaded.watermark(), 9, "watermark survives restart");
    // participated 从 threads.keys() 重建。
    assert!(reloaded.is_participated("t1"));
    assert!(reloaded.is_participated("t2"));
    assert!(!reloaded.is_participated("t3"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_wake_state_corrupt_snapshot_starts_empty() {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-wakestate-g8-{}-corrupt",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("board_wake_state.json");
    std::fs::write(&path, "{not valid json").unwrap();

    // 损坏快照 → 空账起步（诚实重放比卡死安全），不 panic。
    let state = WorkerWakeState::load_or_create(path.clone());
    assert!(state.peek("t1", 1));
    // 后续 commit 能覆盖损坏文件恢复正常。
    state.commit("t1", 2);
    let reloaded = WorkerWakeState::load_or_create(path);
    assert!(!reloaded.peek("t1", 2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_wake_state_new_is_pure_memory() {
    // new()（None 路径）：commit 不落盘、无副作用。
    let dir = std::env::temp_dir().join(format!("nemesis-wakestate-g8-{}-mem", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("board_wake_state.json");

    let state = WorkerWakeState::new();
    state.commit("t1", 5);
    state.advance_watermark(6);
    assert!(!path.exists(), "new() must not write any file");
    assert!(!state.peek("t1", 5));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// goal P2/D0b：task.started 上报 → dispatch running（queued vs executing 分界）。
// ---------------------------------------------------------------------------

#[test]
fn test_task_started_marks_dispatch_running() {
    let (store, _dir) = temp_store("task-started");
    let deps = make_deps(store.clone(), quota(8));
    let actor = Actor::admin("test");

    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "t".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("tk-1", issue.id, "node-b", &actor)
        .unwrap();

    let payload = serde_json::json!({
        "v": 1, "ns": "task", "op": "started", "corr_id": "c1",
        "_rpc": { "from": "node-b" },
        "body": { "task_id": "tk-1" }
    });
    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, payload));
    assert!(ok, "started 应成功");
    assert_eq!(
        body.pointer("/body/running"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(
        store.get_dispatch("tk-1").unwrap().unwrap().state,
        "running"
    );

    // 重复上报（已 running，非 dispatched）→ 诚实 failure。
    let payload2 = serde_json::json!({
        "v": 1, "ns": "task", "op": "started", "corr_id": "c2",
        "_rpc": { "from": "node-b" },
        "body": { "task_id": "tk-1" }
    });
    let (ok2, _, _) = parse_reply(handle_nb_bus(&deps, payload2));
    assert!(!ok2, "重复上报应被拒");

    // 伪造来源（worker 不匹配）→ failure。
    let issue2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "t2".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("tk-2", issue2.id, "node-b", &actor)
        .unwrap();
    let payload3 = serde_json::json!({
        "v": 1, "ns": "task", "op": "started", "corr_id": "c3",
        "_rpc": { "from": "node-evil" },
        "body": { "task_id": "tk-2" }
    });
    let (ok3, _, _) = parse_reply(handle_nb_bus(&deps, payload3));
    assert!(!ok3, "来源与派发 worker 不匹配应被拒");
}

// claim 竞速（实证）：dispatch_issue_core 的派发行在 submit ACK 之后
// 才落库，空闲 worker 的 started 上报可跑赢插行——此刻任务正在执行，
// 必须回 UNAVAILABLE（worker 退避重报）而不是 VALIDATION（永久拒绝）。
// 行已存在但状态/worker 不符才维持 VALIDATION。
#[test]
fn test_task_started_row_missing_is_unavailable_not_validation() {
    let (store, _dir) = temp_store("task-started-race");
    let deps = make_deps(store.clone(), quota(8));
    let actor = Actor::admin("test");

    // 行不存在（claim 竞速窗口）→ UNAVAILABLE，可重试。
    let payload = serde_json::json!({
        "v": 1, "ns": "task", "op": "started", "corr_id": "r1",
        "_rpc": { "from": "node-b" },
        "body": { "task_id": "tk-not-yet-claimed" }
    });
    let (ok, code, _) = parse_reply(handle_nb_bus(&deps, payload));
    assert!(!ok, "行未落库时 started 不应成功");
    assert_eq!(
        code.as_deref(),
        Some("unavailable"),
        "claim 竞速必须回 UNAVAILABLE（worker 据此重报）"
    );

    // 竞速窗口闭合（行落库）→ 同一 task_id 重报成功（worker 重试路径）。
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "race".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("tk-not-yet-claimed", issue.id, "node-b", &actor)
        .unwrap();
    let payload_retry = serde_json::json!({
        "v": 1, "ns": "task", "op": "started", "corr_id": "r2",
        "_rpc": { "from": "node-b" },
        "body": { "task_id": "tk-not-yet-claimed" }
    });
    let (ok2, code2, _) = parse_reply(handle_nb_bus(&deps, payload_retry));
    assert!(ok2, "行落库后的重报应成功（竞速自愈）");
    assert_eq!(code2, None);

    // 行已存在但已终态（done）→ VALIDATION（永久拒绝，不可重试）。
    let issue3 = store
        .create_issue(nemesis_board::NewIssue {
            title: "done".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("tk-done", issue3.id, "node-b", &actor)
        .unwrap();
    store.finish_dispatch("tk-done", "done").unwrap();
    let payload_done = serde_json::json!({
        "v": 1, "ns": "task", "op": "started", "corr_id": "r3",
        "_rpc": { "from": "node-b" },
        "body": { "task_id": "tk-done" }
    });
    let (ok3, code3, _) = parse_reply(handle_nb_bus(&deps, payload_done));
    assert!(!ok3, "终态单的 started 应被拒");
    assert_eq!(
        code3.as_deref(),
        Some("validation"),
        "终态拒绝是永久的，必须不是 UNAVAILABLE"
    );
}

// ===========================================================================
// Coverage 追加（2026-09-24）：master handler 入口/校验臂、delivery.files
// 全链（校验矩阵 + 落盘 + INTERNAL 臂）、额度拒绝映射、wake 计划投影与
// 投递臂、主持人裁决（脚本化 LLM 直调 process_direct）、wake 信封组装、
// worker 路由臂、持久化失败、sync 前置臂。
// 主持人裁决测试触达真实 AgentLoop::process_direct → chat_log 单例按
// home env 解析（进程全局态）→ 持 GLOBAL_STATE_LOCK + EnvHomeGuard 隔离
// （#[cfg(windows)]，同 commands/session::tests 先例）。
// ===========================================================================

use nemesis_cluster::rpc::client::RpcClient;
use nemesis_cluster::types::{ExtendedNodeInfo, NodeStatus};
use nemesis_types::cluster::{NodeInfo, NodeRole};

/// 注册一个内存节点到集群注册表（wake 计划投影 / sync 目标的数据源）。
/// 地址固定 127.0.0.1:1（保留端口，连接必被拒——投递失败臂不依赖网络）。
fn register_node(cluster: &Cluster, id: &str, role: NodeRole, category: &str, online: bool) {
    cluster.register_node(ExtendedNodeInfo {
        base: NodeInfo {
            id: id.to_string(),
            name: id.to_string(),
            role,
            address: "127.0.0.1:1".to_string(),
            category: category.to_string(),
            last_seen: String::new(),
        },
        status: if online {
            NodeStatus::Online
        } else {
            NodeStatus::Offline
        },
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".to_string(),
        build: String::new(),
        security_level: None,
    });
}

/// 自定 sender 的 comment.post 上行（post_payload 固定 node-b，投影测试
/// 需要 sender ≠ assignee）。BUG-20261107-008 身份闸要求 _rpc.from 与
/// sender 一致——同源注入。
fn comment_payload(
    client_msg_id: &str,
    sender: &str,
    thread_kind: &str,
    thread_id: i64,
    content: &str,
) -> serde_json::Value {
    serde_json::json!({
        "v": 1, "ns": "board", "op": "comment.post", "corr_id": "c-x",
        "_rpc": {"from": sender},
        "body": {
            "client_msg_id": client_msg_id,
            "thread": {"kind": thread_kind, "id": thread_id},
            "sender": {"type": "agent", "id": sender},
            "content": content,
            "reply_to": null,
            "kind_tag": "text",
        }
    })
}

/// delivery.files 上行（task_id None → body 缺字段臂）。
fn delivery_payload(
    task_id: Option<&str>,
    from: &str,
    files: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "v": 1, "ns": "task", "op": "delivery.files", "corr_id": "d-1",
        "_rpc": {"from": from},
        "body": {"task_id": task_id, "files": files}
    })
}

/// 手搓 MasterBusDeps（make_deps 的 workspace 固定共享目录；落盘测试要
/// 独立 workspace）。
fn deps_with_workspace(
    store: Arc<nemesis_board::BoardStore>,
    workspace: std::path::PathBuf,
    q: Arc<QuotaLedger>,
) -> MasterBusDeps {
    let cluster = Cluster::new(ClusterConfig {
        node_id: "node-master".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: String::new(),
    });
    MasterBusDeps {
        store,
        workspace,
        quota: q,
        cluster: Arc::new(cluster),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        now_ms: Arc::new(|| chrono::Utc::now().timestamp_millis()),
    }
}

/// 脚本化主持人 LLM：按序弹出回复，耗尽后回落 `fallback`（形态同
/// board_review::tests::ScriptedLlm）。唯一消费方 attach_scripted_moderator
/// 是 Windows 形态——Linux 下门控防 dead_code 撞 clippy 门禁。
#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, 2026-09-02 sweep)
struct ScriptedModeratorLlm {
    script: std::sync::Mutex<std::collections::VecDeque<String>>,
    fallback: String,
}

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, 2026-09-02 sweep)
#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for ScriptedModeratorLlm {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
        let raw = self
            .script
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone());
        Ok(nemesis_agent::r#loop::LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: raw,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 把脚本化 provider 装进主持人后置装配桥。
#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, 2026-09-02 sweep)
fn attach_scripted_moderator(deps: &MasterBusDeps, replies: &[&str], fallback: &str) {
    let llm = ScriptedModeratorLlm {
        script: std::sync::Mutex::new(replies.iter().map(|s| s.to_string()).collect()),
        fallback: fallback.to_string(),
    };
    *deps.moderator_loop.write() = Some(Arc::new(nemesis_agent::r#loop::AgentLoop::new(
        Box::new(llm),
        nemesis_agent::types::AgentConfig::default(),
    )));
}

/// 主持人裁决测试的隔离前置（在每个 windows-gated async 测试体内联展开）：
/// `let _lock = crate::GLOBAL_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());` + TempDir home +
/// `crate::tests::EnvHomeGuard::point_at(&home)`——三个守卫绑定到测试函数
/// 作用域，跨 await 存活（spawn 的裁决任务在锁内被 current_thread 轮询，
/// board_review::tests 同款纪律）。

#[test]
fn sweep_master_handler_entry_and_task_started_validation_arms() {
    let (store, dir) = temp_store("handler-entry");
    let _ = tracing_subscriber::fmt::try_init();

    // 入口转发（Box::new 闭包）+ ns=task 未知 op。统一 handler：
    // ns=task 落 master 臂（worker 臂只认 wake.post）。
    let handler = build_nb_bus_handler(make_unified_deps(
        make_deps(store.clone(), quota(8)),
        make_worker_deps("node-master").0,
    ));
    let (ok, code, _) = parse_reply(handler(
        serde_json::json!({"v": 1, "ns": "task", "op": "nope"}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::UNKNOWN_OP)
    );

    // ns=bogus → UNKNOWN_NS（task 分支之外）。
    let deps = make_deps(store.clone(), quota(8));
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "bogus", "op": "x"}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::UNKNOWN_NS)
    );

    // task.started 缺 task_id → VALIDATION。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "task", "op": "started", "_rpc": {"from": "node-b"}, "body": {}}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );

    // 有 task_id 缺 _rpc.from → VALIDATION（伪造不了的发送者身份）。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "task", "op": "started", "body": {"task_id": "tk-9"}}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );

    // happy（tracing subscriber 已装 → debug! 格式参数行真实执行）。
    let actor = Actor::admin("test");
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "t".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("tk-h", issue.id, "node-b", &actor)
        .unwrap();
    let (ok, _, body) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "task", "op": "started", "_rpc": {"from": "node-b"}, "body": {"task_id": "tk-h"}}),
    ));
    assert!(ok, "在途派发 + 来源匹配应成功");
    assert_eq!(
        body.pointer("/body/running"),
        Some(&serde_json::json!(true))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261118 回归锁（当年挤死唤醒场景的结构性防护）：统一 handler
/// 在**同一节点**上 `wake.post`（worker 臂）与 `comment.post`（master 臂）
/// 双通——worker 节点发帖后远端回帖不再被打回 UNKNOWN_OP。
#[tokio::test]
async fn unified_handler_routes_wake_and_comment_union() {
    // master 臂（comment.post）落库后进④投递段（tokio::spawn），需要
    // reactor 在场——故 async 测试（spawn 的任务测试内不 await，随 runtime
    // drop 回收，零副作用）。
    let (store, dir) = temp_store("union");
    let _ = tracing_subscriber::fmt::try_init();
    let (wdeps, inbox) = make_worker_deps("node-union");
    let handler =
        build_nb_bus_handler(make_unified_deps(make_deps(store.clone(), quota(8)), wdeps));

    // ① wake.post → worker 臂：活跃 inbox 在手 → queued。
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    inbox.set_sender(tx);
    let (ok, _, body) = parse_reply(handler(wake_payload(
        "channel",
        7,
        1,
        "@node-union 你怎么看？",
        "node-a",
    )));
    assert!(
        ok,
        "wake.post 必须双通（历史上 worker 只认它，master 节点打回）"
    );
    assert_eq!(body.pointer("/body/queued"), Some(&serde_json::json!(true)));
    let ev = rx.try_recv().expect("wake event forwarded to inbox");
    assert_eq!(ev.thread_kind, "channel");
    assert_eq!(ev.thread_id, 7);

    // ② comment.post → master 臂：落库成功（历史上 worker 节点打回
    // UNKNOWN_OP = 讨论半残根因）。
    store.ensure_default_channels().unwrap();
    let channels = store.list_channels().unwrap();
    let ch_id = channels.first().expect("default channel").id;
    let (ok, code, _) = parse_reply(handler(post_payload(
        "um-1",
        "channel",
        ch_id,
        "远端回复落发帖节点本地库",
    )));
    assert!(
        ok,
        "comment.post 必须双通（BUG-20261118：worker 收帖被拒根因），code={code:?}"
    );

    // ③ 双通顺序无关：再来一次 wake.post 仍通（槽位被统一 handler 独占，
    // 不存在二选一）。
    let (ok, _, body) = parse_reply(handler(wake_payload(
        "channel",
        7,
        2,
        "第二条 @node-union",
        "node-a",
    )));
    assert!(ok, "wake.post 在 comment.post 之后仍须双通");
    assert_eq!(body.pointer("/body/queued"), Some(&serde_json::json!(true)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// note_discussion_reply_failure（B.3 失败可见）：channel 按标题匹配落
/// 系统注记；不认识的线程诚实跳过不污染。
#[test]
fn note_reply_failure_lands_on_matching_channel_only() {
    use nemesis_types::cluster::{DiscussionCtxMessage, DiscussionEvent};
    let (store, dir) = temp_store("note-fail");
    let _ = tracing_subscriber::fmt::try_init();
    store.ensure_default_channels().unwrap();
    let channels = store.list_channels().unwrap();
    let team = channels.first().expect("default channel");

    let event = DiscussionEvent {
        event: "mention".to_string(),
        // BUG-20261118-159 根修后生产 stamp 形态 = 库内规范名（单 `#`）。
        thread_title: team.name.clone(),
        messages: vec![DiscussionCtxMessage {
            sender: "node-a".to_string(),
            kind: "agent".to_string(),
            content: "原帖".to_string(),
            at: 1,
        }],
        new_at: 2,
        reply_to: None,
        max_turns_left: 5,
        thread_kind: "channel".to_string(),
        thread_id: 999_999, // 发帖节点的本地 id——本节点对不上（按标题寻址）
        from_node: "node-a".to_string(),
        new_sender: "node-union".to_string(),
        sender_kind: "agent".to_string(),
        new_content: "这是一条远端回复".to_string(),
        seq: 3,
    };

    // 标题匹配 → 注记落库。
    note_discussion_reply_failure(&store, &event, "RPC 投递失败：conn refused", "远端回复正文");
    let msgs = store
        .list_channel_messages(team.id, 0, 50)
        .expect("list messages");
    let note = msgs.iter().find(|m| m.content.contains("回复投递失败"));
    assert!(
        note.is_some(),
        "失败注记必须落在标题匹配的频道，got {msgs:?}"
    );
    assert_eq!(note.expect("note").sender.kind, "system");
    assert!(
        note.expect("note").content.contains("远端回复正文"),
        "注记必须带回帖原文（本地可见说了什么）"
    );

    // 遗留 `##` 形态（159 根修前在途事件 / 旧 master wake 包）→ trim 容忍
    // 照常落库（纵深防御层的形态兼容钉死）。
    let mut legacy = event.clone();
    legacy.thread_title = format!("##{}", team.name.trim_start_matches('#'));
    // 与主事件正文区分开：另落一条可寻址注记（同线程第二条系统消息）。
    legacy.new_content = "遗留形态回复".to_string();
    note_discussion_reply_failure(&store, &legacy, "detail", "遗留形态回复");
    let msgs = store.list_channel_messages(team.id, 0, 50).unwrap();
    assert!(
        msgs.iter().any(|m| m.content.contains("遗留形态回复")),
        "`##`/`#`/裸名三形态 trim 容忍必须继续生效"
    );

    // 不认识的线程（标题对不上任何本地频道）→ 诚实跳过，零副作用。
    let mut foreign = event.clone();
    foreign.thread_title = "#no-such-channel".to_string();
    let before = store.list_channel_messages(team.id, 0, 50).unwrap().len();
    note_discussion_reply_failure(&store, &foreign, "detail", "x");
    assert_eq!(
        store.list_channel_messages(team.id, 0, 50).unwrap().len(),
        before,
        "标题不匹配不得污染本地频道"
    );

    // issue 线程：同 id 同题 → 系统评论；标题不匹配 → 跳过。
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "修复讨论闭环".into(),
            ..Default::default()
        })
        .unwrap();
    let mut issue_ev = event.clone();
    issue_ev.thread_kind = "issue".to_string();
    issue_ev.thread_id = issue.id;
    issue_ev.thread_title = issue.title.clone();
    note_discussion_reply_failure(&store, &issue_ev, "被对方拒绝：quota_exhausted", "回复");
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("回复投递失败")),
        "issue 线程注记应落系统评论"
    );
    let mut mismatch = issue_ev.clone();
    mismatch.thread_title = "不是这个单子的标题".to_string();
    let before = store.list_comments(issue.id).unwrap().len();
    note_discussion_reply_failure(&store, &mismatch, "d", "r");
    assert_eq!(
        store.list_comments(issue.id).unwrap().len(),
        before,
        "issue 标题不匹配不得污染"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sweep_delivery_files_validation_matrix_and_happy_path() {
    use base64::Engine as _;
    let (store, dir) = temp_store("delivery");
    let ws = std::env::temp_dir().join(format!("nemesis-board-dl-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ws);
    let deps = deps_with_workspace(store.clone(), ws.clone(), quota(8));

    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "交付".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("df-1", issue.id, "node-b", &Actor::admin("test"))
        .unwrap();

    // 缺 task_id → VALIDATION。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        delivery_payload(None, "node-b", serde_json::json!([])),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );

    // 来源 worker 不匹配 / 无在途派发 → 同一 VALIDATION 臂。
    for (from, task) in [("node-evil", "df-1"), ("node-b", "df-ghost")] {
        let (ok, code, _) = parse_reply(handle_nb_bus(
            &deps,
            delivery_payload(
                Some(task),
                from,
                serde_json::json!([{"name": "a.txt", "content_b64": "aGk="}]),
            ),
        ));
        assert!(!ok, "{from}/{task} 应被拒");
        assert_eq!(
            code.as_deref(),
            Some(nemesis_cluster::envelope::error_code::VALIDATION)
        );
    }

    // files 空 / 超上限（21 个）。
    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps,
        delivery_payload(Some("df-1"), "node-b", serde_json::json!([])),
    ));
    assert!(!ok);
    let many: Vec<_> = (0..21)
        .map(|i| serde_json::json!({"name": format!("f{i}.txt"), "content_b64": "aGk="}))
        .collect();
    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps,
        delivery_payload(Some("df-1"), "node-b", serde_json::json!(many)),
    ));
    assert!(!ok, "21 个文件应超上限");

    // base64 解码失败。
    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps,
        delivery_payload(
            Some("df-1"),
            "node-b",
            serde_json::json!([{"name": "a.txt", "content_b64": "!!!不是b64"}]),
        ),
    ));
    assert!(!ok);

    // 单文件超 8MB。
    let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 8 * 1024 * 1024 + 1]);
    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps,
        delivery_payload(
            Some("df-1"),
            "node-b",
            serde_json::json!([{"name": "big.bin", "content_b64": big}]),
        ),
    ));
    assert!(!ok);

    // 非法文件名（basename 以点开头 / 空名）。
    for name in [".env", "dir/", "dir\\"] {
        let (ok, _, _) = parse_reply(handle_nb_bus(
            &deps,
            delivery_payload(
                Some("df-1"),
                "node-b",
                serde_json::json!([{"name": name, "content_b64": "aGk="}]),
            ),
        ));
        assert!(!ok, "非法文件名 {name:?} 应被拒");
    }

    // happy：两个文件（含子路径 → basename），落盘 + 登记 + 系统评论留痕。
    let before = store.list_comments(issue.id).unwrap().len();
    let (ok, _, v) = parse_reply(handle_nb_bus(
        &deps,
        delivery_payload(
            Some("df-1"),
            "node-b",
            serde_json::json!([
                {"name": "report.txt", "content_b64": base64::engine::general_purpose::STANDARD.encode(b"hello report")},
                {"name": "sub/data.json", "content_b64": base64::engine::general_purpose::STANDARD.encode(b"{}")},
            ]),
        ),
    ));
    assert!(ok, "合法交付应成功");
    assert_eq!(v.pointer("/body/stored"), Some(&serde_json::json!(2)));
    let files_dir = ws
        .join("board")
        .join("files")
        .join(format!("issue_{}", issue.id));
    let written: Vec<_> = std::fs::read_dir(&files_dir).unwrap().collect();
    assert_eq!(written.len(), 2, "应落盘两个文件");
    let comments = store.list_comments(issue.id).unwrap();
    assert_eq!(comments.len(), before + 1, "应追加一条系统评论");
    assert!(
        comments
            .last()
            .unwrap()
            .content
            .contains("交付回传 2 个文件")
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn sweep_delivery_files_internal_dir_create_failure() {
    use base64::Engine as _;
    let (store, dir) = temp_store("delivery-internal");
    // workspace 指向一个普通文件 → create_dir_all 必败 → INTERNAL 落盘失败。
    let ws_file =
        std::env::temp_dir().join(format!("nemesis-board-wsfile-{}.txt", std::process::id()));
    std::fs::write(&ws_file, "not a dir").unwrap();
    let deps = deps_with_workspace(store.clone(), ws_file.clone(), quota(8));

    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "t".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("df-2", issue.id, "node-b", &Actor::admin("test"))
        .unwrap();
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        delivery_payload(
            Some("df-2"),
            "node-b",
            serde_json::json!([{"name": "a.txt", "content_b64": base64::engine::general_purpose::STANDARD.encode(b"x")}]),
        ),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::INTERNAL)
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&ws_file);
}

#[tokio::test]
async fn sweep_comment_post_missing_thread_id_and_rate_limit_denied() {
    let _ = tracing_subscriber::fmt::try_init();
    let (store, dir) = temp_store("rate-limit");
    let rate = Arc::new(QuotaLedger::new(QuotaConfig {
        max_agent_turns_per_thread: 8,
        hourly_budget_per_node: 0,
        rate_limit_per_min: 1,
    }));
    let deps = make_deps(store.clone(), rate);
    let channel_id = store.list_channels().unwrap()[0].id;

    // thread.kind 有、thread.id 缺 → missing thread.id。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "board", "op": "comment.post", "corr_id": "q-0",
            "_rpc": {"from": "node-b"},
            "body": {"client_msg_id": "q0", "thread": {"kind": "channel"},
                "sender": {"type": "agent", "id": "node-b"}, "content": "x"}}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );

    // 第一条过闸；1/min 限速下第二条拒绝（rate_limited）。
    let (ok1, _, _) = parse_reply(handle_nb_bus(
        &deps,
        post_payload("q1", "channel", channel_id, "第一条"),
    ));
    assert!(ok1, "第一条应过闸");
    let (ok2, code2, _) = parse_reply(handle_nb_bus(
        &deps,
        post_payload("q2", "channel", channel_id, "第二条"),
    ));
    assert!(!ok2, "限速第二条应被拒");
    assert_eq!(
        code2.as_deref(),
        Some(nemesis_cluster::envelope::error_code::RATE_LIMITED)
    );
    // 拒绝不落库。
    assert_eq!(
        store
            .list_channel_messages(channel_id, 0, i64::MAX)
            .unwrap()
            .len(),
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sweep_issue_assignee_wake_projection_and_no_rpc_skip() {
    let (store, dir) = temp_store("wake-proj");
    let deps = make_deps(store.clone(), quota(8));
    register_node(&deps.cluster, "node-b", NodeRole::Worker, "qa", true);
    register_node(&deps.cluster, "node-c", NodeRole::Worker, "qa", false);

    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "指派".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .assign_issue(
            issue.id,
            Some(nemesis_board::AssignmentType::Worker),
            Some("node-b".to_string()),
            &Actor::agent("node-master"),
        )
        .unwrap();

    // 无 @ + issue 指派 → 定点 assignee（在线者），不推主持人。
    let (ok, _, v) = parse_reply(handle_nb_bus(
        &deps,
        comment_payload("w1", "node-x", "issue", issue.id, "进度如何？"),
    ));
    assert!(ok);
    assert_eq!(
        v.pointer("/body/wake/woke"),
        Some(&serde_json::json!(["node-b"]))
    );
    assert_eq!(
        v.pointer("/body/wake/to_moderator"),
        Some(&serde_json::json!(false))
    );

    // 投递任务跑在 rpc client 缺席臂（warn + return，无副作用）。
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sweep_thread_quota_exhausted_suppresses_delivery() {
    let (store, dir) = temp_store("quota-exhaust");
    // 线程额度 1：首帖过闸用掉唯一一档 → 投递任务撞 turns_left==0 提前返回。
    let deps = make_deps(store.clone(), quota(1));
    let channel_id = store.list_channels().unwrap()[0].id;
    let (ok, _, v) = parse_reply(handle_nb_bus(
        &deps,
        post_payload("e1", "channel", channel_id, "占用额度"),
    ));
    assert!(ok, "首帖应过闸");
    assert_eq!(
        v.pointer("/body/wake/to_moderator"),
        Some(&serde_json::json!(true))
    );
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sweep_wake_delivery_rpc_failure_is_warn_not_fatal() {
    let (store, dir) = temp_store("wake-rpc");
    let deps = make_deps(store.clone(), quota(8));
    deps.cluster.set_rpc_client(Arc::new(RpcClient::new()));
    register_node(&deps.cluster, "node-b", NodeRole::Worker, "qa", true);

    // 600 字描述 → wake 信封 prd_summary 截断臂。
    let long_desc = "长".repeat(600);
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "RPC失败".into(),
            description: long_desc,
            ..Default::default()
        })
        .unwrap();
    store
        .assign_issue(
            issue.id,
            Some(nemesis_board::AssignmentType::Worker),
            Some("node-b".to_string()),
            &Actor::agent("node-master"),
        )
        .unwrap();

    let (ok, _, v) = parse_reply(handle_nb_bus(
        &deps,
        comment_payload("r1", "node-x", "issue", issue.id, "看一下"),
    ));
    assert!(ok);
    assert_eq!(
        v.pointer("/body/wake/woke"),
        Some(&serde_json::json!(["node-b"]))
    );
    // 投递任务：wake 信封组装（issue 分支 + 截断）→ rpc.call 被拒 → warn。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sweep_build_wake_envelope_issue_and_channel_branches() {
    let (store, dir) = temp_store("wake-envelope");
    let channel_id = store.list_channels().unwrap()[0].id;

    // issue 分支：title + prd_summary（300 字描述 → 截断到 500 不触发省略号）。
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "信封".into(),
            description: "描".repeat(300),
            ..Default::default()
        })
        .unwrap();
    // 线程上下文需要至少一条评论。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: Actor::new("agent", "node-x"),
            content: "你好".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Discussion,
        })
        .unwrap();
    let ctx_issue = make_wake_ctx("issue", issue.id);
    let env = build_wake_envelope(&store, &ctx_issue, 5, "assignee_comment").unwrap();
    assert_eq!(env["ok"], serde_json::json!(true));
    assert_eq!(env["op"], serde_json::json!("wake.post"));
    assert_eq!(env["body"]["event"], serde_json::json!("assignee_comment"));
    assert_eq!(env["body"]["thread"]["title"], serde_json::json!("信封"));
    assert!(
        env["body"]["thread"]["prd_summary"]
            .as_str()
            .unwrap()
            .chars()
            .count()
            == 300
    );
    assert_eq!(
        env["body"]["new_message"]["sender"],
        serde_json::json!("node-x")
    );
    // 身份透传（2026-10-23）：wake 信封带 sender_kind。
    assert_eq!(
        env["body"]["new_message"]["sender_kind"],
        serde_json::json!("agent")
    );
    assert_eq!(
        env["body"]["reply_hint"]["max_turns_left"],
        serde_json::json!(5)
    );
    assert_eq!(env["body"]["seq"], serde_json::json!(9));

    // issue 不存在 → title/prd_summary 空串诚实降级。
    let ctx_ghost = make_wake_ctx("issue", 999_999);
    let env = build_wake_envelope(&store, &ctx_ghost, 1, "mention").unwrap();
    assert_eq!(env["body"]["thread"]["title"], serde_json::json!(""));

    // channel 分支：title = 频道名库内规范形态（恒带单个 `#` 前缀），
    // prd_summary 恒空。（BUG-20261118-159：此前期望值用
    // `format!("#{}", c.name)` 拼出 `##dev` 把 stamp 侧双井号钉成预期——
    // 根修后期望 = 库内原名透传。）
    let ctx_channel = make_wake_ctx("channel", channel_id);
    let env = build_wake_envelope(&store, &ctx_channel, 7, "moderator_call").unwrap();
    let want = store.list_channels().unwrap()[0].name.clone();
    assert!(
        want.starts_with('#'),
        "库内频道名规范形态应带 # 前缀: {want}"
    );
    assert!(!want.starts_with("##"), "规范形态不叠双井号: {want}");
    assert_eq!(env["body"]["thread"]["title"], serde_json::json!(want));
    assert_eq!(env["body"]["thread"]["prd_summary"], serde_json::json!(""));

    // 线程上下文：主持人纯文本形态（标题行 + 消息行带身份标注）。
    let text = build_thread_context_text(&store, &ctx_issue).unwrap();
    assert!(text.starts_with("# Thread (issue "), "got: {text}");
    assert!(text.contains("- node-x (agent node): 你好"), "got: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 测试侧 WakeContext 构造（生产结构未实现 Clone，不能动生产代码）。
#[allow(dead_code)] // 多分支各用一处；统一构造器防字段漂移
fn make_wake_ctx(thread_kind: &str, thread_id: i64) -> WakeContext {
    WakeContext {
        thread_kind: thread_kind.to_string(),
        thread_id,
        sender: Actor::new("agent", "node-x"),
        content: "你好".to_string(),
        reply_to: Some(3),
        seq: 9,
        at: 42,
    }
}

#[test]
fn sweep_truncate_chars_passthrough_boundary_and_ellipsis() {
    assert_eq!(truncate_chars("短文本", 10), "短文本");
    assert_eq!(truncate_chars("", 5), "");
    let long = "abcdef";
    assert_eq!(truncate_chars(long, 3), "abc…");
    // 多字节 char boundary 安全（中文逐字截断 + 省略号）。
    let cn = "甲乙丙丁";
    assert_eq!(truncate_chars(cn, 2), "甲乙…");
    assert_eq!(truncate_chars(cn, 4), cn);
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn sweep_channel_post_moderator_silent_adds_no_comment() {
    let _lock = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(&home).unwrap();
    let _env = crate::tests::EnvHomeGuard::point_at(&home);
    let (store, dir) = temp_store("mod-silent");
    let deps = make_deps(store.clone(), quota(8));
    attach_scripted_moderator(&deps, &[], "[SILENT]");
    let channel_id = store.list_channels().unwrap()[0].id;

    let (ok, _, v) = parse_reply(handle_nb_bus(
        &deps,
        comment_payload("m1", "node-x", "channel", channel_id, "大家好"),
    ));
    assert!(ok);
    assert_eq!(
        v.pointer("/body/wake/to_moderator"),
        Some(&serde_json::json!(true))
    );

    // spawn 的裁决任务：process_direct 回 [SILENT] → 静默不落评论。
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let msgs = store
        .list_channel_messages(channel_id, 0, i64::MAX)
        .unwrap();
    assert_eq!(msgs.len(), 1, "[SILENT] 不得落评论");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn sweep_moderator_reply_posts_comment_and_wakes_mentioned_node() {
    let _lock = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(&home).unwrap();
    let _env = crate::tests::EnvHomeGuard::point_at(&home);
    let (store, dir) = temp_store("mod-reply");
    let deps = make_deps(store.clone(), quota(8));
    deps.cluster.set_rpc_client(Arc::new(RpcClient::new()));
    register_node(&deps.cluster, "node-b", NodeRole::Worker, "qa", true);
    attach_scripted_moderator(&deps, &[], "@node-b 请复述这条消息");
    let channel_id = store.list_channels().unwrap()[0].id;

    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps,
        comment_payload("m1", "node-x", "channel", channel_id, "谁是负责人？"),
    ));
    assert!(ok);

    // 等主持人回复落库（rpc 下行必被拒端口拒绝 → 只 warn）。
    let mut reply_seen = false;
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if store
            .list_channel_messages(channel_id, 0, i64::MAX)
            .unwrap()
            .len()
            >= 2
        {
            reply_seen = true;
            break;
        }
    }
    assert!(reply_seen, "主持人回复应落库");
    let msgs = store
        .list_channel_messages(channel_id, 0, i64::MAX)
        .unwrap();
    assert_eq!(msgs[1].sender.id, "node-master", "回复 origin=主持人节点");
    assert!(msgs[1].content.contains("@node-b"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn sweep_moderator_reply_without_mentions_posts_and_stops() {
    let _lock = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(&home).unwrap();
    let _env = crate::tests::EnvHomeGuard::point_at(&home);
    let (store, dir) = temp_store("mod-nomention");
    let deps = make_deps(store.clone(), quota(8));
    attach_scripted_moderator(&deps, &[], "已阅，无需行动。");
    let channel_id = store.list_channels().unwrap()[0].id;

    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps,
        comment_payload("m1", "node-x", "channel", channel_id, "例行同步"),
    ));
    assert!(ok);

    let mut posted = false;
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if store
            .list_channel_messages(channel_id, 0, i64::MAX)
            .unwrap()
            .len()
            >= 2
        {
            posted = true;
            break;
        }
    }
    assert!(posted, "无 @ 回复也应落库");
    // 无点名 → plan 空 → 不再往下走（不碰 rpc）。
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        store
            .list_channel_messages(channel_id, 0, i64::MAX)
            .unwrap()
            .len(),
        2
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn sweep_mention_of_master_routes_to_local_adjudication() {
    let _lock = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(&home).unwrap();
    let _env = crate::tests::EnvHomeGuard::point_at(&home);
    let (store, dir) = temp_store("mod-self");
    let deps = make_deps(store.clone(), quota(8));
    deps.cluster.set_rpc_client(Arc::new(RpcClient::new()));
    // 注册与 master 同 id 的内存节点（@ 点名主持人自己 → 本地裁决）。
    register_node(
        &deps.cluster,
        "node-master",
        NodeRole::Coordinator,
        "dev",
        true,
    );
    attach_scripted_moderator(&deps, &[], "[SILENT]");
    let channel_id = store.list_channels().unwrap()[0].id;

    let (ok, _, v) = parse_reply(handle_nb_bus(
        &deps,
        comment_payload("m1", "node-x", "channel", channel_id, "@node-master 请裁决"),
    ));
    assert!(ok);
    assert_eq!(
        v.pointer("/body/wake/woke"),
        Some(&serde_json::json!(["node-master"]))
    );
    assert_eq!(
        v.pointer("/body/wake/to_moderator"),
        Some(&serde_json::json!(false))
    );

    // 投递任务：target == self → need_moderator（不发 wake.post 给自己）→ 静默。
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let msgs = store
        .list_channel_messages(channel_id, 0, i64::MAX)
        .unwrap();
    assert_eq!(msgs.len(), 1, "主持人静默不得落评论");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sweep_worker_bad_envelope_unknown_routes_and_wake_validation() {
    let (wdeps, _inbox) = make_worker_deps("node-b");

    // 缺 ns → bad_envelope（fallback 回带空 ns / 原 op）。
    let (ok, code, v) = parse_reply(handle_worker_nb_bus(
        &wdeps,
        serde_json::json!({"v": 1, "op": "wake.post"}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::BAD_ENVELOPE)
    );
    assert_eq!(
        v["ns"],
        serde_json::json!(""),
        "fallback 应尽力回带路由字段"
    );

    // ns=file → UNKNOWN_NS；board + 未知 op → UNKNOWN_OP。
    let (ok, code, _) = parse_reply(handle_worker_nb_bus(
        &wdeps,
        serde_json::json!({"v": 1, "ns": "file", "op": "read"}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::UNKNOWN_NS)
    );
    let (ok, code, _) = parse_reply(handle_worker_nb_bus(
        &wdeps,
        serde_json::json!({"v": 1, "ns": "board", "op": "flush"}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::UNKNOWN_OP)
    );

    // wake.post 缺 thread.id → VALIDATION。
    let (ok, _, _) = parse_reply(handle_worker_nb_bus(
        &wdeps,
        serde_json::json!({"v": 1, "ns": "board", "op": "wake.post", "corr_id": "w",
            "_rpc": {"from": "node-master"},
            "body": {"seq": 1, "thread": {"kind": "issue"},
                "new_message": {"sender": "node-master", "content": "x"}}}),
    ));
    assert!(!ok, "缺 thread.id 应被拒");

    // 缺 new_message.content → VALIDATION。
    let (ok, _, _) = parse_reply(handle_worker_nb_bus(
        &wdeps,
        serde_json::json!({"v": 1, "ns": "board", "op": "wake.post", "corr_id": "w2",
            "_rpc": {"from": "node-master"},
            "body": {"seq": 2, "thread": {"kind": "issue", "id": 1},
                "new_message": {"sender": "node-master"}}}),
    ));
    assert!(!ok, "缺 new_message.content 应被拒");
}

#[test]
fn sweep_wake_state_persist_failure_continues_in_memory() {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-wakestate-persistfail-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // 快照路径的父级是普通文件 → create_dir_all 失败 → warn 不上抛。
    let blocked = dir.join("blocked.txt");
    std::fs::write(&blocked, "not a dir").unwrap();

    let state = WorkerWakeState::load_or_create(blocked.join("state.json"));
    state.commit("t1", 7); // persist 失败只 warn；内存账照常推进。
    assert!(!state.peek("t1", 7), "commit 后同 seq 幂等");
    state.advance_watermark(9);
    assert_eq!(state.watermark(), 9);
    assert!(state.is_participated("t1"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sweep_worker_sync_once_requires_coordinator_then_rpc() {
    let _ = tracing_subscriber::fmt::try_init();
    let (wdeps, _inbox) = make_worker_deps("node-b");
    let cluster = Cluster::new(ClusterConfig {
        node_id: "node-b".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: String::new(),
    });

    // 无任何节点 → 找不到在线 coordinator。
    let err = worker_sync_once(&wdeps, &cluster).await.unwrap_err();
    assert!(err.contains("no online coordinator"), "got: {err}");

    // 只有自己是 coordinator → 防御性跳过（master 形态误装 worker 通道）。
    register_node(&cluster, "node-b", NodeRole::Coordinator, "dev", true);
    let err = worker_sync_once(&wdeps, &cluster).await.unwrap_err();
    assert!(err.contains("no online coordinator"), "got: {err}");

    // 有在线 coordinator 但无 rpc client → rpc unavailable。
    register_node(&cluster, "node-master", NodeRole::Coordinator, "dev", true);
    let err = worker_sync_once(&wdeps, &cluster).await.unwrap_err();
    assert!(err.contains("rpc client unavailable"), "got: {err}");

    // load_or_create 的 tracing 行（subscriber 已装 → 格式参数真实执行）。
    let dir =
        std::env::temp_dir().join(format!("nemesis-wakestate-tracing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let state = WorkerWakeState::load_or_create(dir.join("state.json"));
    state.commit("issue:1", 4);
    assert!(!state.peek("issue:1", 4));
    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// wave4 追加（coverage）：worker_sync_once 成功路径（此前只有前置错误臂）
// + spawn_worker_sync_loop 常驻任务 + run_moderator 残余臂（loop 未就绪 /
// 额度归零静默收敛 / 无 rpc client）。
//
// RPC 真回环：本机 mock master（4 字节大端长度前缀 + WireMessage JSON，
// 与 nemesis-cluster 帧协议同构；client_extra_tests::spawn_response_server
// 同款手法）——worker_sync_once 的 rpc.call 走真实 TCP 往返，响应载荷 =
// EnvelopeResponse::to_json 形态（{ok:true, body:{latest_seq, messages}}）。
// RpcClient::with_timeout(10s) 兜底（默认 60min 超时不可进测试）。
// ===========================================================================

/// 固定地址解析器：对端恒在线、恒指 mock master（dial 地址与端口测试自定）。
struct FixedPeerResolver {
    addr: String,
    port: u16,
}

impl nemesis_cluster::rpc::client::PeerResolver for FixedPeerResolver {
    fn get_peer_info(&self, _peer: &str) -> Option<(Vec<String>, u16, bool)> {
        Some((vec![self.addr.clone()], self.port, true))
    }
    fn get_local_interfaces(&self) -> Vec<nemesis_cluster::rpc::client::LocalNetworkInterface> {
        vec![]
    }
    fn get_node_id(&self) -> String {
        "node-b".into()
    }
}

/// mock master：accept 一条连接 → 读请求帧 → 回 sync 成功信封（id 回显——
/// 客户端按 id 关联响应，错 id 会挂到超时）。返回监听端口。
async fn spawn_sync_mock_server(latest_seq: i64, messages: serde_json::Value) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut len_buf = [0u8; 4];
        if sock.read_exact(&mut len_buf).await.is_err() {
            return;
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut buf = vec![0u8; len];
        if sock.read_exact(&mut buf).await.is_err() {
            return;
        }
        // 回显请求 id（关联锚点）。
        let req_id = serde_json::from_slice::<serde_json::Value>(&buf)
            .ok()
            .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(String::from))
            .unwrap_or_default();
        let wire = nemesis_cluster::transport::conn::WireMessage {
            version: "1.0".into(),
            id: req_id,
            msg_type: "response".into(),
            from: "node-master".into(),
            to: "node-b".into(),
            action: "nb_bus".into(),
            payload: serde_json::json!({
                "v": 1, "ok": true, "ns": "board", "op": "sync", "corr_id": "mock",
                "body": {"latest_seq": latest_seq, "messages": messages}
            }),
            timestamp: chrono::Local::now().timestamp(),
            error: String::new(),
        };
        let json = serde_json::to_vec(&wire).unwrap();
        let total = (json.len() as u32).to_be_bytes();
        let _ = sock.write_all(&total).await;
        let _ = sock.write_all(&json).await;
        let _ = sock.flush().await;
        // 连接随即关闭（单次调用语义；连接池复用失败会重连，不在路径上）。
    });
    port
}

/// 组装带 mock master 的 worker 侧环境：集群注册表登记在线 coordinator +
/// 带固定解析器的 RPC client（10s 超时兜底）。返回 (deps, inbox, rx)。
async fn worker_sync_env(
    port: u16,
) -> (
    WorkerBusDeps,
    Arc<nemesis_cluster::cluster::Cluster>,
    Arc<crate::cluster::cluster_agent::DiscussionInbox>,
    tokio::sync::mpsc::UnboundedReceiver<nemesis_types::cluster::DiscussionEvent>,
) {
    use nemesis_cluster::types::{ExtendedNodeInfo, NodeStatus};
    use nemesis_types::cluster::NodeInfo;
    let cluster = Arc::new(Cluster::new(ClusterConfig {
        node_id: "node-b".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: "Node-Alpha".to_string(),
    }));
    cluster.register_node(ExtendedNodeInfo {
        base: NodeInfo {
            id: "node-master".to_string(),
            name: "node-master".to_string(),
            role: NodeRole::Coordinator,
            address: format!("127.0.0.1:{port}"),
            category: "dev".to_string(),
            last_seen: String::new(),
        },
        status: NodeStatus::Online,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".to_string(),
        build: String::new(),
        security_level: None,
    });
    let client = Arc::new(RpcClient::with_resolver(Arc::new(FixedPeerResolver {
        addr: "127.0.0.1".to_string(),
        port,
    })));
    cluster.set_rpc_client(client);

    let inbox = Arc::new(crate::cluster::cluster_agent::DiscussionInbox::new());
    let deps = WorkerBusDeps {
        self_node_id: "node-b".to_string(),
        node_name: "Node-Alpha".to_string(),
        node_role: "worker".to_string(),
        node_category: "dev".to_string(),
        inbox: inbox.clone(),
        wake_state: Arc::new(WorkerWakeState::new()),
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    inbox.set_sender(tx);
    (deps, cluster, inbox, rx)
}

/// sync 台账条目（worker_sync_once 消费的 master 形态）。
fn sync_entry(seq: i64, kind: &str, tid: i64, sender: &str, content: &str) -> serde_json::Value {
    serde_json::json!({
        "seq": seq, "thread_kind": kind, "thread_id": tid,
        "sender_id": sender, "content": content, "created_at": 111
    })
}

/// 成功路径全链：@ 提名入队（commit + 水位推进到 latest）、无提名过滤、
/// 自己的发言过滤。断言事件字段（sync_backfill 最小信息形态）与幂等水位。
#[tokio::test]
async fn sweep_worker_sync_once_happy_path_enqueues_and_advances() {
    let _ = tracing_subscriber::fmt::try_init();
    let port = spawn_sync_mock_server(
        5,
        serde_json::json!([
            sync_entry(3, "issue", 7, "node-master", "@node-b 请处理"),
            sync_entry(4, "channel", 2, "node-master", "普通闲聊"),
            sync_entry(5, "channel", 9, "node-b", "我自己的话")
        ]),
    )
    .await;
    let (wdeps, cluster, _inbox, mut rx) = worker_sync_env(port).await;

    let enqueued = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        worker_sync_once(&wdeps, &cluster),
    )
    .await
    .expect("sync 往返必须在 15s 内完成（mock 卡死快速失败）")
    .expect("sync 应成功");
    assert_eq!(
        enqueued, 1,
        "只有 @node-b 一条入队（闲聊过滤 + 自己的发言过滤）"
    );

    let ev = rx.try_recv().expect("补拉事件应已入箱");
    assert_eq!(ev.event, "sync_backfill");
    assert_eq!(ev.seq, 3);
    assert_eq!(ev.thread_kind, "issue");
    assert_eq!(ev.thread_id, 7);
    assert_eq!(ev.new_sender, "node-master");
    assert!(ev.new_content.contains("@node-b"));
    assert_eq!(ev.from_node, "node-master");
    assert_eq!(ev.max_turns_left, u32::MAX, "补拉事件不设轮次上限");
    assert!(ev.thread_title.is_empty(), "补拉不带线程历史");
    assert!(rx.try_recv().is_err(), "其余两条被过滤，不得入箱");

    // 水位推进到 master latest；已处理 seq 幂等。
    assert_eq!(wdeps.wake_state.watermark(), 5);
    assert!(
        !wdeps.wake_state.peek("issue:7", 3),
        "已 commit 的 seq 不得重跑"
    );
    assert!(wdeps.wake_state.peek("issue:7", 4), "更大的 seq 仍要处理");
}

/// 投递失败（inbox 无接收端）→ 游标只推进到失败条目之前（T26 根因修复：
/// 补拉机制不得自己吞掉 wake 事件）。
#[tokio::test]
async fn sweep_worker_sync_undelivered_holds_watermark() {
    let _ = tracing_subscriber::fmt::try_init();
    let port = spawn_sync_mock_server(
        9,
        serde_json::json!([
            sync_entry(3, "issue", 7, "node-master", "@node-b 甲"),
            sync_entry(4, "channel", 2, "node-master", "@node-b 乙")
        ]),
    )
    .await;
    let (wdeps, cluster, _inbox, rx) = worker_sync_env(port).await;
    // 接收端已关闭（cluster agent loop 刚退出）→ inbox.send 全数失败。
    drop(rx);

    let enqueued = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        worker_sync_once(&wdeps, &cluster),
    )
    .await
    .expect("sync 往返必须在 15s 内完成")
    .expect("sync 应成功");
    assert_eq!(enqueued, 0);
    // 两条都失败：first_undelivered=3 → advance = min(3-1, 9) = 2。
    assert_eq!(
        wdeps.wake_state.watermark(),
        2,
        "游标必须停在失败条目之前，下一拍重拉重试"
    );
    assert!(
        wdeps.wake_state.peek("issue:7", 3),
        "失败条目未 commit，可重拉"
    );
}

/// 常驻补拉任务：首拍立即执行（interval 首 tick 即时）→ 经 mock master
/// 补投 @ 提名事件进 inbox。
#[tokio::test]
async fn sweep_spawn_worker_sync_loop_first_tick_backfills() {
    let _ = tracing_subscriber::fmt::try_init();
    let port = spawn_sync_mock_server(
        3,
        serde_json::json!([sync_entry(3, "issue", 7, "node-master", "@node-b 走起")]),
    )
    .await;
    let (wdeps, cluster, _inbox, mut rx) = worker_sync_env(port).await;

    spawn_worker_sync_loop(wdeps.clone(), cluster.clone());
    // 首拍即时；轮询等事件落箱（上限 3s）。
    let mut got = None;
    for _ in 0..60 {
        if let Ok(ev) = rx.try_recv() {
            got = Some(ev);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let ev = got.expect("常驻补拉任务首拍必须把 @ 提名事件补进 inbox");
    assert_eq!(ev.event, "sync_backfill");
    assert_eq!(ev.seq, 3);
    // reply_to 必须是台账 message id——sync 投影只有线程 seq，冒充 id 会
    // 与全局评论 id 空间相撞（parent_id 跨单错挂，run4 实录）。补拉恒 None。
    assert_eq!(ev.reply_to, None);
    assert_eq!(wdeps.wake_state.watermark(), 3);
}

/// run_moderator 残余臂：① agent loop 未就绪 → 静默跳过；② 回复落库后
/// 线程额度归零 → 静默收敛（不再投递）；③ 有提名但 rpc client 缺席 →
/// 诚实收敛。进程内全离线。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn sweep_run_moderator_not_ready_quota_zero_and_no_rpc() {
    use nemesis_board::arbitrator::NodeCandidate;
    let _lock = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(&home).unwrap();
    let _env = crate::tests::EnvHomeGuard::point_at(&home);

    let nodes = vec![NodeCandidate {
        id: "node-b".to_string(),
        name: "node-b".to_string(),
        role: "worker".to_string(),
        category: "qa".to_string(),
        online: true,
    }];
    let ctx = || WakeContext {
        thread_kind: "channel".to_string(),
        thread_id: 0, // 由调用方按 store 实际频道替换
        sender: Actor::new("agent", "node-x"),
        content: "问题".to_string(),
        reply_to: None,
        seq: 1,
        at: 42,
    };

    // ① loop 未就绪 → Ok + 不落任何消息。
    let (store, dir) = temp_store("mod-notready");
    let deps = deps_with_workspace(store.clone(), dir.join("ws"), quota(8));
    let ch0 = store.list_channels().unwrap()[0].id;
    let d = DepsForTask {
        store: store.clone(),
        quota: quota(8),
        cluster: deps.cluster.clone(),
        moderator_loop: deps.moderator_loop.clone(),
    };
    let mut c = ctx();
    c.thread_id = ch0;
    let r = run_moderator(d, c, &nodes, "node-master", false, "mention").await;
    assert!(r.is_ok(), "loop 未就绪必须静默 Ok：{r:?}");
    assert_eq!(
        store.list_channel_messages(ch0, 0, i64::MAX).unwrap().len(),
        0,
        "未就绪不得落消息"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // ② 回复带 @ 提名但线程额度归零 → 落库后静默收敛（不再投递）。
    let (store, dir) = temp_store("mod-quota0");
    let deps = deps_with_workspace(store.clone(), dir.join("ws"), quota(0));
    attach_scripted_moderator(&deps, &[], "@node-b 已收到");
    let ch0 = store.list_channels().unwrap()[0].id;
    let d = DepsForTask {
        store: store.clone(),
        quota: quota(0),
        cluster: deps.cluster.clone(),
        moderator_loop: deps.moderator_loop.clone(),
    };
    let mut c = ctx();
    c.thread_id = ch0;
    let r = run_moderator(d, c, &nodes, "node-master", false, "mention").await;
    assert!(r.is_ok(), "额度归零必须静默 Ok：{r:?}");
    let msgs = store.list_channel_messages(ch0, 0, i64::MAX).unwrap();
    assert_eq!(msgs.len(), 1, "主持人回复已落库");
    assert_eq!(msgs[0].sender.id, "node-master");
    assert!(msgs[0].content.contains("@node-b"));
    let _ = std::fs::remove_dir_all(&dir);

    // ③ 回复带 @ 提名、额度充足、但 rpc client 缺席 → 诚实收敛不炸。
    let (store, dir) = temp_store("mod-norpc");
    let deps = deps_with_workspace(store.clone(), dir.join("ws"), quota(8));
    attach_scripted_moderator(&deps, &[], "@node-b 请继续");
    let ch0 = store.list_channels().unwrap()[0].id;
    let d = DepsForTask {
        store: store.clone(),
        quota: quota(8),
        cluster: deps.cluster.clone(),
        moderator_loop: deps.moderator_loop.clone(),
    };
    let mut c = ctx();
    c.thread_id = ch0;
    let r = run_moderator(d, c, &nodes, "node-master", false, "mention").await;
    assert!(r.is_ok(), "rpc 缺席必须静默 Ok：{r:?}");
    assert_eq!(
        store.list_channel_messages(ch0, 0, i64::MAX).unwrap().len(),
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// wave5 round2（2026-09-25）：delivery.files 落盘写失败臂（目录只读 →
// fs::write 失败 → INTERNAL「写入失败」）、post_discussion_locally 的
// Store Err 映射臂（空白 content 穿过核心直达 store 校验）、
// build_thread_context_text 纯函数（issue 评论线程 / channel 消息线程 /
// 标题回退三形态）、WorkerWakeState::load_or_create 盘上快照恢复 + commit
// 持久化（生产 worker 形态；测试此前只用纯内存 new()）。
// ===========================================================================

mod w5r2 {
    use super::*;

    /// delivery.files：目录已存在但目标名被同名**目录**占用 →
    /// create_dir_all Ok、fs::write 必败 → INTERNAL「写入失败」（区别于
    /// 目录自建失败臂）。stored_name = `{Utc 毫秒}_a.txt`——写入发生在
    /// 布阵**之后**，漂移单向为正，所以窗口锚定**布阵结束时刻**（自校
    /// 准循环：布阵本身超预算就把窗再向前推 8s），不是 t0 时刻的定宽窗
    /// ——CI 慢机上 8101 次 create_dir 自身超 8s（实录 20.4s），定宽窗
    /// 全部漏接假红（2026-10-10 CI shard1 三连红根因）。
    #[test]
    fn w5_delivery_files_write_fail_readonly_dir() {
        use base64::Engine as _;
        let (store, dir) = temp_store("w5-dl-readonly");
        let ws = tempfile::tempdir().unwrap();
        let deps = deps_with_workspace(store.clone(), ws.path().to_path_buf(), quota(8));

        let issue = store
            .create_issue(nemesis_board::NewIssue {
                title: "撞名交付".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .insert_dispatch("w5-dl-1", issue.id, "node-b", &Actor::admin("test"))
            .unwrap();

        // 时间戳注入（2026-10-11 根治，2026-10-10 CI run170 s1 假红）：
        // 旧实现预埋 8s 静态目录阵赌处理器取点落窗内——慢机上布阵+前置
        // 开销吃穿窗沿（实录该测试墙钟 20.4s，处理器取到窗外时间戳 →
        // 无碰撞 → 写成功 → 断言假红）；布阵线程又追不上爬行时钟，一切
        // 铺窗策略治不了这个类。改为 deps.now_ms 注入固定值：处理器取点
        // 确定，预埋单个同名目录必命中，快慢机零竞态。
        let fixed_ms: i64 = 1_700_000_001_234;
        let deps = MasterBusDeps {
            store: deps.store.clone(),
            quota: deps.quota.clone(),
            cluster: deps.cluster.clone(),
            moderator_loop: deps.moderator_loop.clone(),
            workspace: deps.workspace.clone(),
            now_ms: Arc::new(move || fixed_ms),
        };

        // 预埋处理器将取的那个时间戳的同名目录（fs::write 撞目录必失败）。
        let files_dir = ws
            .path()
            .join("board")
            .join("files")
            .join(format!("issue_{}", issue.id));
        std::fs::create_dir_all(&files_dir).unwrap();
        std::fs::create_dir(files_dir.join(format!("{fixed_ms}_a.txt"))).unwrap();

        let (ok, code, _) = parse_reply(handle_nb_bus(
            &deps,
            delivery_payload(
                Some("w5-dl-1"),
                "node-b",
                serde_json::json!([{"name": "a.txt", "content_b64": base64::engine::general_purpose::STANDARD.encode(b"x")}]),
            ),
        ));
        assert!(!ok, "同名目录占用写入路径必须失败");
        assert_eq!(
            code.as_deref(),
            Some(nemesis_cluster::envelope::error_code::INTERNAL)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// post_discussion_locally：空白 content 穿过核心（幂等预检/额度后）
    /// 直达 store 校验 Err → PostError::Store → 人读 Err 映射臂。
    #[test]
    fn w5_post_locally_store_err_arm() {
        let (store, dir) = temp_store("w5-post-store-err");
        let deps = make_deps(store.clone(), quota(8));
        let err = post_discussion_locally(
            &deps,
            &Actor::agent("node-b"),
            "issue",
            1,
            "w5-blank-1",
            "   ",
            None,
            "text",
        )
        .expect_err("空白 content 必须 Store Err");
        assert!(err.contains("content"), "错误应来自 store 校验: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// build_thread_context_text：issue 线程（评论投影 + 标题行）与
    /// channel 线程（消息投影）两形态 + 超 20 条截尾语义。
    #[test]
    fn w5_build_thread_context_text_issue_and_channel() {
        let (store, dir) = temp_store("w5-ctx-text");
        let issue = store
            .create_issue(nemesis_board::NewIssue {
                title: "上下文标题甲".into(),
                ..Default::default()
            })
            .unwrap();
        for i in 0..25 {
            store
                .add_comment(nemesis_board::NewComment {
                    issue_id: issue.id,
                    author: Actor::agent(&format!("node-{i}")),
                    content: format!("评论{i}"),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::Comment,
                })
                .unwrap();
        }
        let ctx_issue = WakeContext {
            thread_kind: "issue".to_string(),
            thread_id: issue.id,
            sender: Actor::agent("node-b"),
            content: "触发词".to_string(),
            reply_to: None,
            seq: 1,
            at: 0,
        };
        let text = build_thread_context_text(&store, &ctx_issue).unwrap();
        assert!(
            text.contains("上下文标题甲"),
            "issue 线程必须带标题: {text}"
        );
        assert!(text.contains("评论24"), "截尾必须保留最新评论");
        assert!(!text.contains("评论0\n"), "最旧评论应被截掉");

        // channel 线程形态。
        let ch = store.get_channel_by_name("#dev").unwrap().unwrap();
        store
            .append_channel_message(nemesis_board::NewChannelMessage {
                channel_id: ch.id,
                sender: Actor::agent("node-b"),
                content: "频道消息一".to_string(),
                parent_id: None,
                mtype: String::new(),
            })
            .unwrap();
        let ctx_ch = WakeContext {
            thread_kind: "channel".to_string(),
            thread_id: ch.id,
            sender: Actor::agent("node-b"),
            content: "频道触发".to_string(),
            reply_to: None,
            seq: 1,
            at: 0,
        };
        let text2 = build_thread_context_text(&store, &ctx_ch).unwrap();
        assert!(
            text2.contains("频道消息一"),
            "channel 投影必须可见: {text2}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WorkerWakeState::load_or_create：盘上合法快照恢复（水位 + 参与集）
    /// → peek/commit/advance_watermark → 快照文件回写。
    #[test]
    fn w5_wake_state_snapshot_restore_and_persist() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("wake-snap.json");
        std::fs::write(
            &snap,
            r#"{"threads": {"issue:7": 5, "channel:2": 9}, "watermark": 42}"#,
        )
        .unwrap();

        let state = WorkerWakeState::load_or_create(snap.clone());
        assert_eq!(state.watermark(), 42, "全局游标必须从盘上恢复");
        assert!(!state.peek("issue:7", 5), "已处理 seq 不得重放");
        assert!(state.peek("issue:7", 6), "新 seq 必须放行");
        assert!(state.is_participated("channel:2"), "参与集必须恢复");

        // commit → 线程水位推进 + 快照回写（盘上可见新水位）。
        state.commit("issue:7", 6);
        let reloaded = WorkerWakeState::load_or_create(snap.clone());
        assert!(
            !reloaded.peek("issue:7", 6),
            "commit 后新 seq 必须入账（持久化）"
        );
        state.advance_watermark(50);
        assert_eq!(state.watermark(), 50);
    }
}

/// （2026-10-10 集群无人值守硬化） ns="approval" 路由（ask 上行登记/摘除）
/// 与看板评论回源 relay。注册表是进程全局——用例用独立 request_id + 结尾
/// 摘除防串扰；SSE EventHub 未安装 = 发布静默跳过（不炸）。
mod m5_approval {
    use super::*;

    /// §2 免打扰短路测试会置换进程级 APPROVAL_AUTO 槽——登记路径的断言
    /// 依赖「开关关」基线，统一在 crate 级锁下跑（question_broker 同锁）。
    fn slot_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::APPROVAL_AUTO_SLOT_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn approval_payload(op: &str, body: serde_json::Value, from: &str) -> serde_json::Value {
        let mut v = serde_json::json!({
            "v": 1, "ns": "approval", "op": op, "corr_id": "c-m5",
            "body": body,
        });
        if !from.is_empty() {
            v["_rpc"] = serde_json::json!({ "from": from });
        }
        v
    }

    #[tokio::test]
    async fn ask_register_routes_into_registry() {
        let _serial = slot_lock();
        let (store, dir) = temp_store("m5-register");
        let deps = make_deps(store.clone(), quota(5));
        let rid = "m5-reg-request-0001";
        let (ok, code, v) = parse_reply(handle_nb_bus(
            &deps,
            approval_payload(
                "ask_register",
                serde_json::json!({
                    "request_id": rid,
                    "operation": "process_exec",
                    "target": "cargo build",
                    "risk_level": "HIGH",
                    "reason": "m5 test",
                    "timeout_secs": 300,
                    "worker": "node-b",
                    "issue_number": 9,
                }),
                "node-b",
            ),
        ));
        assert!(ok, "register must succeed: {code:?}");
        let short = v
            .pointer("/body/short_id")
            .and_then(|x| x.as_str())
            .unwrap()
            .to_string();
        assert_eq!(short, "m5-reg-r");
        // 注册表真实入表（短号与完整 id 双形态解析）。
        let entry = nemesis_web::remote_approval::registry()
            .resolve(&short)
            .expect("entry");
        assert_eq!(entry.worker_node, "node-b");
        assert_eq!(entry.issue_number, Some(9));
        assert_eq!(
            nemesis_web::remote_approval::registry()
                .resolve(rid)
                .unwrap()
                .operation,
            "process_exec"
        );
        nemesis_web::remote_approval::registry().remove_by_request_id(rid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ask_register_requires_rpc_from() {
        let _serial = slot_lock();
        let (store, dir) = temp_store("m5-nofrom");
        let deps = make_deps(store, quota(5));
        let (ok, code, _) = parse_reply(handle_nb_bus(
            &deps,
            approval_payload(
                "ask_register",
                serde_json::json!({ "request_id": "x-1" }),
                "",
            ),
        ));
        assert!(!ok);
        assert_eq!(
            code.as_deref(),
            Some(nemesis_cluster::envelope::error_code::VALIDATION)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ask_closed_is_idempotent() {
        let _serial = slot_lock();
        let (store, dir) = temp_store("m5-closed");
        let deps = make_deps(store, quota(5));
        let rid = "m5-closed-request-01";
        let (ok, _, _) = parse_reply(handle_nb_bus(
            &deps,
            approval_payload(
                "ask_register",
                serde_json::json!({ "request_id": rid }),
                "node-b",
            ),
        ));
        assert!(ok);
        let (ok, _, v) = parse_reply(handle_nb_bus(
            &deps,
            approval_payload(
                "ask_closed",
                serde_json::json!({ "request_id": rid, "approved": true }),
                "node-b",
            ),
        ));
        assert!(ok);
        assert_eq!(
            v.pointer("/body/closed").and_then(|x| x.as_bool()),
            Some(true)
        );
        // 重复摘除 = 幂等 success {closed:false}。
        let (ok, _, v) = parse_reply(handle_nb_bus(
            &deps,
            approval_payload(
                "ask_closed",
                serde_json::json!({ "request_id": rid }),
                "node-b",
            ),
        ));
        assert!(ok);
        assert_eq!(
            v.pointer("/body/closed").and_then(|x| x.as_bool()),
            Some(false)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn approval_unknown_op_fails() {
        let (store, dir) = temp_store("m5-unknown-op");
        let deps = make_deps(store, quota(5));
        let (ok, code, _) = parse_reply(handle_nb_bus(
            &deps,
            approval_payload("bogus", serde_json::json!({}), "node-b"),
        ));
        assert!(!ok);
        assert_eq!(
            code.as_deref(),
            Some(nemesis_cluster::envelope::error_code::UNKNOWN_OP)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 看板评论回源 relay：issue 线程 `/approve <短号>` 评论经
    /// post_discussion_core 落库后异步转发远程审批——裸 Cluster 无 RPC
    /// 客户端 → 诚实失败留痕（❌ 系统评论）；杂散同形评论（短号未登记）
    /// 零影响。旁路 spawn 无 join → 轮询等待留痕。
    /// D11-2（2026-10-13 第 6 轮审计）：回源只走 dashboard 本地发言
    /// （post_discussion_locally）——worker RPC 上行同形文本不得触发
    /// （审批 verdict 是人的裁决，worker 上行批复自己待审批卡 = 闸被
    /// 执行方自答击穿）。
    #[tokio::test]
    async fn board_comment_reply_relays_remote_approval() {
        let (store, dir) = temp_store("m5-relay");
        let deps = make_deps(store.clone(), quota(5));
        let issue = store
            .create_issue(nemesis_board::NewIssue {
                title: "m5 relay".into(),
                ..Default::default()
            })
            .unwrap();
        let rid = "m5-relay-request-001";
        let short = &rid[..8];
        nemesis_web::remote_approval::registry().register(
            nemesis_web::remote_approval::RemoteAskEntry {
                request_id: rid.into(),
                worker_node: "node-b".into(),
                operation: "process_exec".into(),
                target: "t".into(),
                risk_level: "HIGH".into(),
                reason: String::new(),
                issue_number: Some(issue.id),
                timeout_secs: 300,
                created_at: std::time::Instant::now(),
            },
        );
        let sender = nemesis_board::Actor::new("user", "dashboard-admin");
        let (ok, code) = {
            let r = post_discussion_locally(
                &deps,
                &sender,
                "issue",
                issue.id,
                "m5-msg-1",
                &format!("/approve {short}"),
                None,
                "text",
            );
            match r {
                Ok(_) => (true, None),
                Err(e) => (false, Some(e)),
            }
        };
        assert!(ok, "comment must post: {code:?}");
        let mut receipt = None;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if let Ok(comments) = store.list_comments(issue.id)
                && let Some(c) = comments.iter().find(|c| c.content.contains("批复转发失败"))
            {
                receipt = Some(c.content.clone());
                break;
            }
        }
        let receipt = receipt.expect("failure receipt comment must appear");
        assert!(receipt.contains("node-b"));
        // D11-2 负向锁：worker RPC 上行（comment.post 信封）同形 /approve
        // 文本不触发回源——照常落库，但无新回执。
        let receipt_count = || {
            store
                .list_comments(issue.id)
                .unwrap()
                .iter()
                .filter(|c| c.content.contains("批复已转发") || c.content.contains("批复转发失败"))
                .count()
        };
        let before = receipt_count();
        assert_eq!(before, 1);
        let (ok, code, _) = parse_reply(handle_nb_bus(
            &deps,
            post_payload("m5-msg-2", "issue", issue.id, &format!("/approve {short}")),
        ));
        assert!(ok, "worker 上行照常落库: {code:?}");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(receipt_count(), before, "rpc path must not relay approval");
        // 杂散同形评论（短号未登记）零影响——不产生新的回执系统评论
        //（worker 发言本身照常落库，计数必须按回执文案过滤）。
        let (ok, _, _) = parse_reply(handle_nb_bus(
            &deps,
            post_payload("m5-msg-3", "issue", issue.id, "/approve nosuch1"),
        ));
        assert!(ok);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(receipt_count(), before, "unknown short id must be a no-op");
        nemesis_web::remote_approval::registry().remove_by_request_id(rid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 置换窗口守卫（question_broker 同款，Drop 恢复 Some(disabled)）：
    /// 窗口内 panic 若把进程级槽留在 enabled 会毒化后续全部 ask 路径测试。
    /// （批 0 编译裁剪：install_auto_approve/approval_auto 均在 security
    /// 门后，守卫与用例同门。）
    #[cfg(feature = "security")]
    struct AutoApproveSwapGuard;

    #[cfg(feature = "security")]
    impl AutoApproveSwapGuard {
        fn install() -> Self {
            nemesis_web::handlers::security::install_auto_approve(std::sync::Arc::new(
                nemesis_security::approval_auto::ApprovalAutoApproveState::new(true),
            ));
            AutoApproveSwapGuard
        }
    }

    #[cfg(feature = "security")]
    impl Drop for AutoApproveSwapGuard {
        fn drop(&mut self) {
            nemesis_web::handlers::security::install_auto_approve(std::sync::Arc::new(
                nemesis_security::approval_auto::ApprovalAutoApproveState::new(false),
            ));
        }
    }

    /// §2 免打扰（无人值守计划 Part 2）：开关开 = ask_register 不登记不广播，
    /// 直接应答 `auto_approved: true`（worker 侧放行继续）；裁决下发由
    /// spawn 的 send_verdict 负责（裸 Cluster 无 RPC 客户端 → 后台诚实失败
    /// ——不 join，断言不依赖它）。
    #[cfg(feature = "security")]
    #[tokio::test]
    async fn ask_register_auto_approve_short_circuits_registration() {
        let _serial = slot_lock();
        let _swapped = AutoApproveSwapGuard::install();
        let (store, dir) = temp_store("m5-auto");
        let deps = make_deps(store, quota(5));
        let rid = "m5-auto-request-001";
        let (ok, code, v) = parse_reply(handle_nb_bus(
            &deps,
            approval_payload(
                "ask_register",
                serde_json::json!({
                    "request_id": rid,
                    "operation": "process_exec",
                    "target": "cargo build",
                    "risk_level": "HIGH",
                }),
                "node-b",
            ),
        ));
        // 锁必须持到函数结束（question_broker 同纪律）：逆序 drop 保证
        // `_swapped` 先恢复、`_serial` 后释放，置换窗口全程被锁覆盖；提前
        // drop 锁 = 「锁空闲但 enabled 仍在装」窗口，毒化并行 ask 测试
        //（run3 挂死实证，2026-10-13）。

        assert!(ok, "short-circuit reply must succeed: {code:?}");
        assert_eq!(
            v.pointer("/body/registered").and_then(|x| x.as_bool()),
            Some(false),
            "免打扰开：不登记进注册表"
        );
        assert_eq!(
            v.pointer("/body/auto_approved").and_then(|x| x.as_bool()),
            Some(true),
            "应答须带 auto_approved 旗标"
        );
        assert!(v.pointer("/body/short_id").is_none(), "短路路径不产生短号");
        assert!(
            nemesis_web::remote_approval::registry()
                .resolve(rid)
                .is_none(),
            "注册表不得出现该请求"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// 读取臂：comment.list（worker 轮询线程；纯查表不占额度）
// ---------------------------------------------------------------------------

fn list_payload(thread_kind: &str, thread_id: i64) -> serde_json::Value {
    serde_json::json!({
        "v": 1, "ns": "board", "op": "comment.list", "corr_id": "cl-1",
        "body": {"thread": {"kind": thread_kind, "id": thread_id}}
    })
}

#[tokio::test]
async fn test_comment_list_happy_empty_and_validation() {
    let (store, dir) = temp_store("list");
    let deps = make_deps(store.clone(), quota(8));

    // 空线程 = ok + 空数组（不是错误——轮询等待中的正常中间态）。
    let (ok, code, body) = parse_reply(handle_nb_bus(&deps, list_payload("issue", 999)));
    assert!(ok, "code={code:?}");
    assert_eq!(body.pointer("/body/messages"), Some(&serde_json::json!([])));
    assert_eq!(
        body.pointer("/body/thread/id"),
        Some(&serde_json::json!(999))
    );

    // 建单 + 上行两条评论 → list 回全量（ORDER BY id ASC，含 sender/content）。
    let issue = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "D2 读取臂".to_string(),
            ..Default::default()
        })
        .unwrap();
    let _ = handle_nb_bus(
        &deps,
        post_payload("l-1", "issue", issue.id, "变体 A 风险：依赖 X"),
    );
    let _ = handle_nb_bus(
        &deps,
        post_payload("l-2", "issue", issue.id, "变体 B 可测性更好"),
    );
    let (ok, code, body) = parse_reply(handle_nb_bus(&deps, list_payload("issue", issue.id)));
    assert!(ok, "code={code:?}");
    let messages = body
        .pointer("/body/messages")
        .and_then(|m| m.as_array())
        .expect("messages array");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["content"], "变体 A 风险：依赖 X");
    assert_eq!(messages[1]["content"], "变体 B 可测性更好");
    assert_eq!(messages[0]["sender"]["id"], "node-b");
    // issue 线程 kind_tag 落库为 comment（text 是频道专属类型，issue 侧归一）。
    assert_eq!(messages[0]["kind_tag"], "comment");

    // 频道线程同构（经 ensure_default_channels 的 #dev）。
    let ch = store.get_channel_by_name("#dev").unwrap().unwrap();
    let _ = handle_nb_bus(&deps, post_payload("l-3", "channel", ch.id, "频道消息"));
    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, list_payload("channel", ch.id)));
    assert!(ok);
    assert_eq!(
        body.pointer("/body/messages/0/content"),
        Some(&serde_json::json!("频道消息"))
    );

    // 校验错误同 comment.post 先例：缺 thread 字段 = validation。
    let (ok, code, _) = parse_reply(handle_nb_bus(
        &deps,
        serde_json::json!({"v": 1, "ns": "board", "op": "comment.list", "body": {}}),
    ));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );
    // 词表外 thread_kind = validation（handler 侧词表分支，非 store 错误）。
    let (ok, code, _) = parse_reply(handle_nb_bus(&deps, list_payload("file", 1)));
    assert!(!ok);
    assert_eq!(
        code.as_deref(),
        Some(nemesis_cluster::envelope::error_code::VALIDATION)
    );

    // 读不占额度：同线程写满额度后读仍 ok（额度管写侧噪声，读是廉价操作）。
    let q1 = quota(1);
    let (store2, dir2) = temp_store("list-quota");
    let deps2 = make_deps(store2.clone(), q1);
    let issue2 = store2
        .create_issue(nemesis_board::models::NewIssue {
            title: "额度不涉读".to_string(),
            ..Default::default()
        })
        .unwrap();
    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps2,
        post_payload("lq-1", "issue", issue2.id, "占满"),
    ));
    assert!(ok);
    let (ok, _, _) = parse_reply(handle_nb_bus(
        &deps2,
        post_payload("lq-2", "issue", issue2.id, "被拒"),
    ));
    assert!(!ok, "第二条写必须被额度拒");
    let (ok, code, body) = parse_reply(handle_nb_bus(&deps2, list_payload("issue", issue2.id)));
    assert!(ok, "额度拒写不波及读：code={code:?}");
    assert_eq!(
        body.pointer("/body/messages/0/content"),
        Some(&serde_json::json!("占满"))
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

// ===========================================================================
// 集群任务认领（board.claim / board.claimable.list，2026-10-22 计划 §4）
//
// unit 边界：Cluster::new 纯内存形态无 rpc client → claim 后派发必在
// 「RPC client 未就绪」诚实失败 → handler 测试天然覆盖「认领→派发失败
// →回滚」链；全胜链路（assignee 保持 + 播报 + 出队开跑）归 cluster-uat
// 双节点真流。播报逻辑 announce_claim 是纯函数可直接单测（含 #team 缺席
// 补种）。
// ===========================================================================

/// 注册带职能/档位宣告的节点（认领硬闸的数据源；地址保留端口不依赖网络）。
fn register_claim_node(cluster: &Cluster, id: &str, professions: &[&str], tier: Option<&str>) {
    cluster.register_node(ExtendedNodeInfo {
        base: NodeInfo {
            id: id.to_string(),
            name: id.to_string(),
            role: NodeRole::Worker,
            address: "127.0.0.1:1".to_string(),
            category: "development".to_string(),
            last_seen: String::new(),
        },
        status: NodeStatus::Online,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: professions.iter().map(|s| s.to_string()).collect(),
        tier: tier.map(|s| s.to_string()),
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".to_string(),
        build: String::new(),
        security_level: None,
    });
}

/// claim 上行信封（`_rpc.from` 即认领人身份——RPC server 注入位）。
fn claim_payload(from: &str, issue: &str) -> serde_json::Value {
    serde_json::json!({
        "v": 1, "ns": "board", "op": "claim", "corr_id": "cl-1",
        "_rpc": { "from": from },
        "body": { "issue": issue }
    })
}

/// browse 上行信封。
fn browse_payload(from: &str) -> serde_json::Value {
    serde_json::json!({
        "v": 1, "ns": "board", "op": "claimable.list", "corr_id": "cl-2",
        "_rpc": { "from": from },
        "body": {}
    })
}

fn new_issue(store: &nemesis_board::BoardStore, title: &str) -> nemesis_board::Issue {
    store
        .create_issue(nemesis_board::NewIssue {
            title: title.into(),
            ..Default::default()
        })
        .unwrap()
}

#[test]
fn claim_then_dispatch_failure_rolls_back_assignee() {
    let (store, dir) = temp_store("claim-rollback");
    let deps = make_deps(store.clone(), quota(8));
    let actor = Actor::admin("test");
    register_claim_node(&deps.cluster, "node-b", &[], Some("big"));

    let issue = new_issue(&store, "认领后派发失败回滚");
    store
        .transition_issue(issue.id, nemesis_board::IssueStatus::Todo, &actor)
        .unwrap();

    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, claim_payload("node-b", &issue.number)));
    // Cluster::new 无 rpc client → dispatch_issue_core 在「RPC client 未
    // 就绪」失败 → 诚实失败 + 回滚（不是假成功）。
    assert!(!ok, "无 rpc client 时 claim 必须诚实失败：{body:?}");
    let msg = body
        .pointer("/error/message")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(msg.contains("回滚"), "失败信息必须说明已回滚：{msg}");
    let after = store.get_issue(issue.id).unwrap();
    assert!(after.assignee_id.is_none(), "回滚后 assignee 必须还原为空");
    // 单子回到待领池：再次资格闸通过（他人仍可领）。
    assert!(store.claimable_check(issue.id).is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claim_rejects_missing_identity_master_self_and_unknown_issue() {
    let (store, dir) = temp_store("claim-guard");
    let deps = make_deps(store.clone(), quota(8));
    let issue = new_issue(&store, "守卫测试单");

    // ① `_rpc.from` 空（伪造面/本地误调）。
    let (ok, code, _) = parse_reply(handle_nb_bus(&deps, claim_payload("", &issue.number)));
    assert!(!ok);
    assert_eq!(code.as_deref(), Some("validation"));

    // ② master 本尊不认领。
    let (ok, _, body) = parse_reply(handle_nb_bus(
        &deps,
        claim_payload(deps.cluster.node_id(), &issue.number),
    ));
    assert!(!ok);
    assert!(
        body.pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("master")
    );

    // ③ 未知单（编号与数字 id 双形态都诚实拒）。
    for bad in ["NB-99999", "424242"] {
        let (ok, _, body) = parse_reply(handle_nb_bus(&deps, claim_payload("node-b", bad)));
        assert!(!ok, "未知单 {bad} 必须拒");
        assert!(
            body.pointer("/error/message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .contains("not found")
                || body
                    .pointer("/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .contains("未找到"),
            "拒绝原因必须明示单不存在"
        );
    }

    // ④ 缺 issue 字段。
    let payload = serde_json::json!({
        "v": 1, "ns": "board", "op": "claim", "corr_id": "c",
        "_rpc": { "from": "node-b" }, "body": {}
    });
    let (ok, _, _) = parse_reply(handle_nb_bus(&deps, payload));
    assert!(!ok);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claim_rejects_unclaimable_matrix() {
    let (store, dir) = temp_store("claim-matrix");
    let deps = make_deps(store.clone(), quota(8));
    let actor = Actor::admin("test");
    register_claim_node(&deps.cluster, "node-b", &[], Some("big"));

    // ① 已被领。
    let taken = new_issue(&store, "已被领");
    store
        .assign_issue(
            taken.id,
            Some(nemesis_board::AssignmentType::Worker),
            Some("node-c".into()),
            &actor,
        )
        .unwrap();
    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, claim_payload("node-b", &taken.number)));
    assert!(!ok);
    assert!(
        body.pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("已被 node-c"),
        "拒绝原因必须点名认领人"
    );

    // ② 状态不符（in_progress）。
    let busy = new_issue(&store, "进行中不可领");
    store
        .transition_issue(busy.id, nemesis_board::IssueStatus::InProgress, &actor)
        .unwrap();
    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, claim_payload("node-b", &busy.number)));
    assert!(!ok);
    assert!(
        body.pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("状态")
    );

    // ③ 父单/容器单不可领。
    let parent = new_issue(&store, "父单");
    let _child = store
        .create_issue(nemesis_board::NewIssue {
            title: "子单".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let (ok, _, body) = parse_reply(handle_nb_bus(
        &deps,
        claim_payload("node-b", &parent.number),
    ));
    assert!(!ok);
    assert!(
        body.pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("父单")
    );

    // ④ 依赖未完成。
    let dep = new_issue(&store, "前置依赖");
    let dependent = new_issue(&store, "被依赖闸挡住");
    store
        .set_issue_dependencies(dependent.id, &[dep.id])
        .unwrap();
    let (ok, _, body) = parse_reply(handle_nb_bus(
        &deps,
        claim_payload("node-b", &dependent.number),
    ));
    assert!(!ok);
    assert!(
        body.pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("依赖")
    );

    // ⑤ 节点不在注册表（自评硬闸无从谈起）。
    let free = new_issue(&store, "无需求单");
    let (ok, _, body) = parse_reply(handle_nb_bus(
        &deps,
        claim_payload("node-ghost", &free.number),
    ));
    assert!(!ok);
    assert!(
        body.pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("注册表")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claim_rejects_hard_gate_with_reason() {
    let (store, dir) = temp_store("claim-gate");
    let deps = make_deps(store.clone(), quota(8));
    // 节点宣告 dev:cpp + big——能过 dev:cpp 闸，过不了 ui-design 闸。
    register_claim_node(&deps.cluster, "node-b", &["dev:cpp"], Some("big"));

    // ① 职能不匹配（ui-design 单给 dev:cpp 节点）。
    let ui = store
        .create_issue(nemesis_board::NewIssue {
            title: "UI 设计单".into(),
            required_profession: Some("ui-design".into()),
            ..Default::default()
        })
        .unwrap();
    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, claim_payload("node-b", &ui.number)));
    assert!(!ok, "职能不匹配必须拒");
    let msg = body
        .pointer("/error/message")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        msg.contains("ui-design") && msg.contains("dev:cpp"),
        "拒绝原因必须带双方职能：{msg}"
    );

    // ② tier 闸（architecture min_tier=big，normal 档节点拒）。
    register_claim_node(&deps.cluster, "node-c", &["architecture"], Some("normal"));
    let arch = store
        .create_issue(nemesis_board::NewIssue {
            title: "架构单".into(),
            required_profession: Some("architecture".into()),
            ..Default::default()
        })
        .unwrap();
    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, claim_payload("node-c", &arch.number)));
    assert!(!ok, "tier 不足必须拒");
    let msg = body
        .pointer("/error/message")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        msg.contains("big") && msg.contains("normal"),
        "拒绝原因必须带档位：{msg}"
    );

    // ③ dev:cpp 单给 dev:cpp+big 节点过闸（职能精确匹配 + dev:cpp
    // min_tier=big 档位达标——进入派发段：无 rpc client 回滚，但失败
    // 原因必须是派发失败不是硬闸拒）。
    let cpp = store
        .create_issue(nemesis_board::NewIssue {
            title: "C++ 开发单".into(),
            required_profession: Some("dev:cpp".into()),
            ..Default::default()
        })
        .unwrap();
    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, claim_payload("node-b", &cpp.number)));
    assert!(!ok, "无 rpc client 派发必失败");
    let msg = body
        .pointer("/error/message")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        msg.contains("回滚"),
        "dev:cpp+big 节点应过硬闸、败在派发段：{msg}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claimable_list_marks_eligibility_and_skips_unclaimable() {
    let (store, dir) = temp_store("claim-browse");
    let deps = make_deps(store.clone(), quota(8));
    let actor = Actor::admin("test");
    register_claim_node(&deps.cluster, "node-b", &["dev:cpp"], Some("big"));

    let plain = new_issue(&store, "无需求单");
    let cpp = store
        .create_issue(nemesis_board::NewIssue {
            title: "C++ 单".into(),
            required_profession: Some("dev:cpp".into()),
            ..Default::default()
        })
        .unwrap();
    let ui = store
        .create_issue(nemesis_board::NewIssue {
            title: "UI 单".into(),
            required_profession: Some("ui-design".into()),
            ..Default::default()
        })
        .unwrap();
    let busy = new_issue(&store, "进行中不可见");
    store
        .transition_issue(busy.id, nemesis_board::IssueStatus::InProgress, &actor)
        .unwrap();
    let blocked = new_issue(&store, "依赖未完不可见");
    store
        .set_issue_dependencies(blocked.id, &[busy.id])
        .unwrap();

    let (ok, _, body) = parse_reply(handle_nb_bus(&deps, browse_payload("node-b")));
    assert!(ok, "browse 必须成功");
    let items = body
        .pointer("/body/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let numbers: Vec<&str> = items
        .iter()
        .filter_map(|i| i.get("number").and_then(|v| v.as_str()))
        .collect();
    assert!(!numbers.contains(&busy.number.as_str()), "进行中单不可出现");
    assert!(
        !numbers.contains(&blocked.number.as_str()),
        "依赖未完单不可出现"
    );

    let find = |n: &str| {
        items
            .iter()
            .find(|i| i.get("number").and_then(|v| v.as_str()) == Some(n))
            .cloned()
            .unwrap_or_else(|| panic!("{n} 应在 browse 列表"))
    };
    // node-b 宣告 dev:cpp+big：plain 与 cpp 可领，ui 被硬闸标记。
    assert_eq!(find(&plain.number)["eligible"], serde_json::json!(true));
    assert_eq!(find(&cpp.number)["eligible"], serde_json::json!(true));
    let ui_item = find(&ui.number);
    assert_eq!(ui_item["eligible"], serde_json::json!(false));
    assert!(
        ui_item["blocked_reason"]
            .as_str()
            .unwrap_or("")
            .contains("ui-design"),
        "blocked 原因必须明示职能缺口"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn browse_rejects_missing_identity() {
    let (store, dir) = temp_store("browse-guard");
    let deps = make_deps(store.clone(), quota(8));
    let (ok, code, _) = parse_reply(handle_nb_bus(&deps, browse_payload("")));
    assert!(!ok);
    assert_eq!(code.as_deref(), Some("validation"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn announce_claim_drops_comment_and_team_message() {
    // 不预种频道：#team 缺席 → announce 内部补种（INSERT OR IGNORE 幂等）。
    let wdir = std::env::temp_dir().join(format!("nemesis-board-claim-ann-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&wdir);
    let store =
        std::sync::Arc::new(nemesis_board::BoardStore::open(&wdir.join("board.db"), "NB").unwrap());
    let issue = new_issue(&store, "播报双落单");

    announce_claim(&store, &issue, "node-b");

    // ① issue 系统评论落库。
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("已被 node-b 认领")),
        "issue 必须有认领系统评论"
    );
    // ② #team 频道补种 + 播报消息。
    let ch = store
        .get_channel_by_name("#team")
        .unwrap()
        .expect("#team 缺席必须补种");
    let msgs = store.list_channel_messages(ch.id, 0, 100).unwrap();
    assert!(
        msgs.iter().any(|m| m.content.contains("已被 node-b 认领")),
        "#team 必须有认领播报"
    );
    // ③ 幂等补种不重复（再 announce 一次仍只有一个 #team）。
    announce_claim(&store, &issue, "node-c");
    let names = store.list_channels().unwrap();
    assert_eq!(names.iter().filter(|c| c.name == "#team").count(), 1);

    let _ = std::fs::remove_dir_all(&wdir);
}

#[test]
fn claim_gate_reason_collects_all_failures() {
    let peer = nemesis_board::PeerCandidate {
        id: "node-x".into(),
        name: "node-x".into(),
        role: "worker".into(),
        tags: vec!["rust".into()],
        capabilities: vec![],
        professions: vec!["ui-design".into()],
        tier: Some("normal".into()),
        runtime_backend: None,
    };
    let issue = nemesis_board::Issue {
        required_role: Some("coordinator".into()),
        required_tags: vec!["gpu".into()],
        required_profession: Some("dev:cpp".into()),
        required_capabilities: vec!["cuda".into()],
        required_backend: Some("vm".into()),
        ..new_issue_shape()
    };
    let input = claim_match_input(&issue);
    let reason = claim_gate_reason(&input, &peer);
    // Q2「原因明示」：硬闸全不符时逐条可见，不首条即停。
    assert!(reason.contains("coordinator"), "{reason}");
    assert!(reason.contains("gpu"), "{reason}");
    assert!(reason.contains("dev:cpp"), "{reason}");
    assert!(reason.contains("cuda"), "{reason}");
    assert!(reason.contains("vm"), "{reason}");
}

/// claim_gate_reason 测试的 Issue 骨架（只填 required_* 字段）。
fn new_issue_shape() -> nemesis_board::Issue {
    nemesis_board::Issue {
        id: 0,
        number: "NB-T".into(),
        title: "t".into(),
        description: String::new(),
        status: nemesis_board::IssueStatus::Todo,
        priority: 0,
        assignee: None,
        assignee_id: None,
        creator: Actor::admin("test"),
        parent_issue_id: None,
        project_id: None,
        due_date: None,
        position: 0,
        acceptance_criteria: None,
        origin: None,
        required_role: None,
        required_tags: Vec::new(),
        required_profession: None,
        required_capabilities: Vec::new(),
        required_backend: None,
        requires_evidence: false,
        hidden: false,
        quality: String::new(),
        unattended: None,
        milestone: false,
        execution: None,
        created_at: 0,
        updated_at: 0,
    }
}

// ===========================================================================
// build_moderator_prompt 双模式（2026-10-23）：@all/@点名显式唤醒 master
// → 参与者模式（正常回话，不转达点名）；规则③无 @ → 裁决者模式（现行）。
// ===========================================================================

#[test]
fn sweep_moderator_prompt_dual_mode() {
    let thread_ctx = "# Thread (channel 1) #dev\n- admin (human user): @all 有人在么";
    let roster = "- Product Manager (role: worker, category: qa, online)";
    let adjudicator = super::build_moderator_prompt(
        thread_ctx,
        roster,
        "mention",
        &super::actor_label("admin", "admin"),
        "@all 有人在么",
        "node-master",
        false,
    );
    // 裁决者：点名指令在（现行契约），不含参与者措辞。
    assert!(adjudicator.contains("You are the discussion moderator"));
    assert!(adjudicator.contains("@node-name to mention them"));
    assert!(!adjudicator.contains("already notified"));

    let participant = super::build_moderator_prompt(
        thread_ctx,
        roster,
        "mention",
        &super::actor_label("admin", "admin"),
        "@all 有人在么",
        "node-master",
        true,
    );
    // 参与者：与 worker 讨论轮同语义（正文或 [SILENT]），名册标注已直唤醒、
    // 不诱导转达；发送者身份透传（human user）——行为引导靠数据不靠
    // 「别 @ 自己」类补丁措辞（2026-10-23 用户裁定）。
    assert!(participant.contains("You are node node-master in a multi-agent board discussion"));
    assert!(participant.contains("output ONLY your"));
    assert!(participant.contains("output exactly [SILENT]"));
    assert!(participant.contains("already notified"));
    assert!(participant.contains("New message from admin (human user)"));
    assert!(!participant.contains("never @mention yourself"));
    assert!(!participant.contains("mention them"));
    // 两种模式都带线程上下文 + 名册 + 新消息。
    for p in [&adjudicator, &participant] {
        assert!(p.contains("# Thread (channel 1)"));
        assert!(p.contains("Product Manager"));
        assert!(p.contains("@all 有人在么"));
    }
}

/// 发送者身份渲染单一真相源（actor_label）：admin/agent/system 三态标注，
/// 未知/空 kind 退化为裸 id（旧 master wake 包兼容）。
#[test]
fn sweep_actor_label_kinds() {
    assert_eq!(
        super::actor_label("admin", "dashboard"),
        "dashboard (human user)"
    );
    assert_eq!(
        super::actor_label("agent", "Product Manager"),
        "Product Manager (agent node)"
    );
    assert_eq!(super::actor_label("system", "board"), "board (system)");
    assert_eq!(super::actor_label("", "node-x"), "node-x");
    assert_eq!(super::actor_label("weird", "node-x"), "node-x");
}
