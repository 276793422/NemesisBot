use super::*;

fn test_bus() -> broadcast::Sender<InboundMessage> {
    let (tx, _) = broadcast::channel(256);
    tx
}

// Directly exercises the allow_from rule (single source of truth shared by
// process_sync_events and start()), without needing a live Matrix server.
#[test]
fn test_sender_allowed_rule() {
    // Empty allow_from = open (everyone allowed).
    assert!(MatrixChannel::sender_allowed(&[], "@anyone:matrix.org"));
    assert!(MatrixChannel::sender_allowed(&[], ""));
    // Non-empty = only listed senders pass.
    let list = vec!["@alice:m.org".to_string(), "@bob:m.org".to_string()];
    assert!(MatrixChannel::sender_allowed(&list, "@alice:m.org"));
    assert!(MatrixChannel::sender_allowed(&list, "@bob:m.org"));
    assert!(!MatrixChannel::sender_allowed(&list, "@eve:m.org")); // not listed
    assert!(!MatrixChannel::sender_allowed(&list, "")); // empty sender rejected
    // Exact-match semantics — no substring / prefix / case folding.
    assert!(!MatrixChannel::sender_allowed(&list, "alice:m.org")); // missing '@'
    assert!(!MatrixChannel::sender_allowed(&list, "@ALICE:M.ORG")); // case-sensitive
}

#[tokio::test]
async fn test_matrix_channel_new_validates() {
    let config = MatrixConfig {
        homeserver: String::new(),
        user_id: String::new(),
        access_token: String::new(),
        room_id: None,
        allow_from: Vec::new(),
    };
    assert!(MatrixChannel::new(config, test_bus()).is_err());
}

#[tokio::test]
async fn test_matrix_channel_lifecycle() {
    let config = MatrixConfig {
        homeserver: "https://matrix.org".to_string(),
        user_id: "@bot:matrix.org".to_string(),
        access_token: "token".to_string(),
        room_id: Some("!room:matrix.org".to_string()),
        allow_from: Vec::new(),
    };
    let ch = MatrixChannel::new(config, test_bus()).unwrap();
    assert_eq!(ch.name(), "matrix");

    ch.start().await.unwrap();
    assert!(*ch.running.read());

    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[test]
fn test_process_sync_events() {
    let config = MatrixConfig {
        homeserver: "https://matrix.org".to_string(),
        user_id: "@bot:matrix.org".to_string(),
        access_token: "token".to_string(),
        room_id: None,
        allow_from: Vec::new(),
    };
    let ch = MatrixChannel::new(config, test_bus()).unwrap();

    let sync = MatrixSyncResponse {
        next_batch: "batch-2".to_string(),
        rooms: Some(MatrixRooms {
            join: Some({
                let mut map = std::collections::HashMap::new();
                map.insert(
                    "!room:matrix.org".to_string(),
                    MatrixJoinedRoom {
                        timeline: Some(MatrixTimeline {
                            events: vec![
                                MatrixEvent {
                                    event_type: "m.room.message".to_string(),
                                    content: Some(MatrixContent {
                                        msgtype: Some("m.text".to_string()),
                                        body: Some("Hello".to_string()),
                                    }),
                                    sender: Some("@user:matrix.org".to_string()),
                                    event_id: Some("$event1".to_string()),
                                    origin_server_ts: Some(1234567890),
                                },
                                MatrixEvent {
                                    event_type: "m.room.message".to_string(),
                                    content: Some(MatrixContent {
                                        msgtype: Some("m.text".to_string()),
                                        body: Some("Bot message".to_string()),
                                    }),
                                    sender: Some("@bot:matrix.org".to_string()),
                                    event_id: Some("$event2".to_string()),
                                    origin_server_ts: Some(1234567891),
                                },
                            ],
                        }),
                    },
                );
                map
            }),
        }),
    };

    let messages = ch.process_sync_events(&sync, "@bot:matrix.org");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, "@user:matrix.org");
    assert_eq!(messages[0].2, "Hello");
}

// ---- New tests ----

#[test]
fn test_matrix_config_fields() {
    let config = MatrixConfig {
        homeserver: "https://matrix.org".into(),
        user_id: "@bot:matrix.org".into(),
        access_token: "secret".into(),
        room_id: Some("!room:matrix.org".into()),
        allow_from: vec!["@user:matrix.org".into()],
    };
    assert_eq!(config.homeserver, "https://matrix.org");
    assert_eq!(config.user_id, "@bot:matrix.org");
    assert!(config.room_id.is_some());
    assert_eq!(config.allow_from.len(), 1);
}

#[test]
fn test_matrix_sync_response_deserialize() {
    let json = r#"{"next_batch":"s1","rooms":{"join":{"!r:m.org":{"timeline":{"events":[{"type":"m.room.message","content":{"msgtype":"m.text","body":"hi"},"sender":"@u:m.org","event_id":"$e1","origin_server_ts":1}]}}}}}"#;
    let sync: MatrixSyncResponse = serde_json::from_str(json).unwrap();
    assert_eq!(sync.next_batch, "s1");
    assert!(sync.rooms.is_some());
}

#[test]
fn test_matrix_sync_empty_rooms() {
    let json = r#"{"next_batch":"b1"}"#;
    let sync: MatrixSyncResponse = serde_json::from_str(json).unwrap();
    assert!(sync.rooms.is_none());
}

#[test]
fn test_process_sync_empty() {
    let config = MatrixConfig {
        homeserver: "https://matrix.org".to_string(),
        user_id: "@bot:matrix.org".to_string(),
        access_token: "token".to_string(),
        room_id: None,
        allow_from: Vec::new(),
    };
    let ch = MatrixChannel::new(config, test_bus()).unwrap();

    let sync = MatrixSyncResponse {
        next_batch: "b1".to_string(),
        rooms: None,
    };
    let messages = ch.process_sync_events(&sync, "@bot:matrix.org");
    assert!(messages.is_empty());
}

#[test]
fn test_process_sync_non_message_events_ignored() {
    let config = MatrixConfig {
        homeserver: "https://matrix.org".to_string(),
        user_id: "@bot:matrix.org".to_string(),
        access_token: "token".to_string(),
        room_id: None,
        allow_from: Vec::new(),
    };
    let ch = MatrixChannel::new(config, test_bus()).unwrap();

    let sync = MatrixSyncResponse {
        next_batch: "b2".to_string(),
        rooms: Some(MatrixRooms {
            join: Some({
                let mut map = std::collections::HashMap::new();
                map.insert(
                    "!room:matrix.org".to_string(),
                    MatrixJoinedRoom {
                        timeline: Some(MatrixTimeline {
                            events: vec![MatrixEvent {
                                event_type: "m.room.member".to_string(),
                                content: Some(MatrixContent {
                                    msgtype: None,
                                    body: None,
                                }),
                                sender: Some("@user:matrix.org".to_string()),
                                event_id: Some("$e1".to_string()),
                                origin_server_ts: Some(1),
                            }],
                        }),
                    },
                );
                map
            }),
        }),
    };
    let messages = ch.process_sync_events(&sync, "@bot:matrix.org");
    assert!(messages.is_empty());
}

#[test]
fn test_process_sync_allow_from_filter() {
    let config = MatrixConfig {
        homeserver: "https://matrix.org".to_string(),
        user_id: "@bot:matrix.org".to_string(),
        access_token: "token".to_string(),
        room_id: None,
        allow_from: vec!["@allowed:matrix.org".to_string()],
    };
    let ch = MatrixChannel::new(config, test_bus()).unwrap();

    let sync = MatrixSyncResponse {
        next_batch: "b3".to_string(),
        rooms: Some(MatrixRooms {
            join: Some({
                let mut map = std::collections::HashMap::new();
                map.insert(
                    "!room:matrix.org".to_string(),
                    MatrixJoinedRoom {
                        timeline: Some(MatrixTimeline {
                            events: vec![MatrixEvent {
                                event_type: "m.room.message".to_string(),
                                content: Some(MatrixContent {
                                    msgtype: Some("m.text".to_string()),
                                    body: Some("Hello".to_string()),
                                }),
                                sender: Some("@blocked:matrix.org".to_string()),
                                event_id: Some("$e1".to_string()),
                                origin_server_ts: Some(1),
                            }],
                        }),
                    },
                );
                map
            }),
        }),
    };
    let messages = ch.process_sync_events(&sync, "@bot:matrix.org");
    assert!(messages.is_empty()); // sender not in allow_from
}

/// BUG-20261121-050 回归锁：start/stop 必须维护 base running 旗标（trait
/// is_running 契约面——manager 运行中守卫读它，恒 false 时守卫对本通道
/// 失效）；二次 start 走幂等守卫诚实跳过（不 spawn 第二个 sync loop）。
/// homeserver 指 loopback 死端口（连接拒绝，零外网；initial_sync/sync
/// 失败均为非阻断分支）。
#[tokio::test]
async fn b050_start_stop_maintain_base_running_flag_and_guard_duplicate_start() {
    let config = MatrixConfig {
        homeserver: "http://127.0.0.1:1".to_string(),
        user_id: "@bot:matrix.org".to_string(),
        access_token: "token".to_string(),
        room_id: None,
        allow_from: Vec::new(),
    };
    let ch = MatrixChannel::new(config, test_bus()).unwrap();
    assert!(!ch.base.is_running());

    ch.start().await.unwrap();
    assert!(
        ch.base.is_running(),
        "start 成功后 trait is_running 必须为 true（BUG-20261121-050）"
    );
    assert!(*ch.running.read());

    // 幂等守卫：已运行时二次 start 诚实跳过（不 spawn 第二个 sync loop）。
    ch.start().await.unwrap();
    assert!(ch.base.is_running());

    ch.stop().await.unwrap();
    assert!(
        !ch.base.is_running(),
        "stop 后 trait is_running 必须为 false"
    );
    assert!(!*ch.running.read());
}

// ---- BUG-20261125-020 / BUG-20261125-021 回归锁 ----

/// loopback HTTP 记录器：对第 k 个请求调 `script(k)` 拿 (状态码, body)，
/// 回响应（Connection: close 强制 reqwest 每请求新连接，accept 循环即
/// 请求序列），并记录 (请求行, 到达时刻)。返回 (地址, 命中列表)。
async fn spawn_http_recorder<F>(
    script: F,
) -> (
    std::net::SocketAddr,
    Arc<parking_lot::Mutex<Vec<(String, std::time::Instant)>>>,
)
where
    F: Fn(usize) -> (u16, String) + Send + Sync + 'static,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(parking_lot::Mutex::new(
        Vec::<(String, std::time::Instant)>::new(),
    ));
    let hits_srv = Arc::clone(&hits);
    let script = Arc::new(script);
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let hits_srv = Arc::clone(&hits_srv);
            let script = Arc::clone(&script);
            let counter = Arc::clone(&counter);
            tokio::spawn(async move {
                // 读请求头直到 \r\n\r\n（简化解析：只需请求行）。
                let mut buf = vec![0u8; 4096];
                let mut got = 0usize;
                loop {
                    match stream.read(&mut buf[got..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            got += n;
                            if buf[..got].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                            if got == buf.len() {
                                buf.extend(std::iter::repeat_n(0u8, 4096));
                            }
                            if got > 64 * 1024 {
                                return;
                            }
                        }
                    }
                }
                let head = String::from_utf8_lossy(&buf[..got]).into_owned();
                let request_line = head.lines().next().unwrap_or("").to_string();
                let k = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                hits_srv
                    .lock()
                    .push((request_line, std::time::Instant::now()));
                let (status, body) = script(k);
                let reason = if status == 200 { "OK" } else { "Err" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (addr, hits)
}

fn loopback_matrix_config(addr: std::net::SocketAddr) -> MatrixConfig {
    MatrixConfig {
        homeserver: format!("http://{addr}"),
        user_id: "@bot:matrix.org".to_string(),
        access_token: "token".to_string(),
        room_id: None,
        allow_from: Vec::new(),
    }
}

/// BUG-20261125-020 回归锁：200-非JSON 响应（反向代理故障页/响应截断形态）
/// 下 sync loop 必须带退避重发，不得紧密循环洪水打 homeserver。脚本：第 1
/// 个请求回合法 initial sync token（让预取段成功），其余回 200 HTML
/// （json parse 必失败）。3s 观测窗 + 0.8s 收尾缓冲内请求数 ∈ [2, 6]：
/// 修复后主循环退避阶梯 1s/2s/4s 至多 4 次；修复前裸 continue 毫秒级循环
/// 打出数百次（上限断言对慢机安全——调度延迟只会减少请求数）。
#[tokio::test]
async fn b020_parse_failure_backs_off_no_tight_loop_flood() {
    let (addr, hits) = spawn_http_recorder(|k| {
        if k == 1 {
            (200, "{\"next_batch\":\"t1\"}".to_string())
        } else {
            (200, "<html>gateway error page</html>".to_string())
        }
    })
    .await;
    let ch = MatrixChannel::new(loopback_matrix_config(addr), test_bus()).unwrap();

    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    ch.stop().await.unwrap();
    // 收尾缓冲：让边缘在途请求落地（stop 时循环可能正睡在 backoff 中）。
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;

    let n = hits.lock().len();
    assert!(
        (2..=6).contains(&n),
        "200-非JSON 响应下观测窗请求数应为 [2,6]（退避阶梯），实际 {n}——\
         紧密循环洪水形态（BUG-20261125-020 修复前）会打出数百次"
    );
}

/// BUG-20261125-021 回归锁：initial sync 失败时 loop 必须在预取段带退避
/// 重试拿 token，不得静默直进主循环发无 since 的全量 /sync（无 since =
/// 全量初始同步语义，历史事件全部当新消息投递）。listener 恒回 500：
/// 观测窗内所有请求必须都是 initial sync 形态（timeout=0 + limit:0）；
/// 修复前 start 静默吞 initial_sync 失败，loop 第一发就是 timeout=30000
/// 的全量形态。
#[tokio::test]
async fn b021_initial_sync_failure_retries_without_full_sync_fallback() {
    let (addr, hits) =
        spawn_http_recorder(|_| (500, "{\"errcode\":\"M_UNKNOWN\"}".to_string())).await;
    let ch = MatrixChannel::new(loopback_matrix_config(addr), test_bus()).unwrap();

    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    ch.stop().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;

    let paths: Vec<String> = hits.lock().iter().map(|(line, _)| line.clone()).collect();
    assert!(
        !paths.is_empty(),
        "预取重试应持续发起 initial sync 请求（500 下退避重试）"
    );
    for p in &paths {
        assert!(
            p.contains("timeout=0") && p.contains("limit"),
            "initial sync 失败期间只允许 initial sync 形态请求（timeout=0 limit:0），\
             实际出现 {p:?} = 无 token 直进主循环全量拉取（BUG-20261125-021 修复前形态）"
        );
        assert!(
            !p.contains("timeout=30000"),
            "观测窗内出现主循环全量 sync 请求（timeout=30000）：{p:?}"
        );
    }
}

// ---- BUG-20261201-123 回归锁 ----

/// 构造快路径（serde_json::Value 形态）的 /sync 单事件。
fn b123_json_event(
    event_id: Option<&str>,
    sender: Option<&str>,
    event_type: &str,
    msgtype: &str,
) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("type".into(), event_type.into());
    obj.insert(
        "content".into(),
        serde_json::json!({"msgtype": msgtype, "body": "hello"}),
    );
    if let Some(s) = sender {
        obj.insert("sender".into(), s.into());
    }
    if let Some(id) = event_id {
        obj.insert("event_id".into(), id.into());
    }
    serde_json::Value::Object(obj)
}

/// BUG-20261201-123 快路径闸序锁：publish_sync_event_json 的全部闸
/// （event_type → sender 缺失/空【本 BUG 新增】→ bot 自身 → allow_from →
/// msgtype → 空 body → event_id 去重【本 BUG 新增，重放丢弃 + 键缺失保守
/// 放行】）。单 dedup 实例内顺序断言，try_recv 计数精确到每闸。
#[test]
fn b123_fast_path_publish_sync_event_json_gates_and_dedup() {
    let dedup = crate::base::EventDedup::new();
    let (tx, mut rx) = broadcast::channel::<InboundMessage>(16);
    let allow_from: Vec<String> = Vec::new(); // 开放语义（空 allow_from）
    let room = "!r:m.org";
    let bot = "@bot:matrix.org";

    // ① 正常消息（带 event_id）→ 发布一次；重放同 event_id → 去重丢弃。
    let e1 = b123_json_event(Some("$a1"), Some("@u:m.org"), "m.room.message", "m.text");
    MatrixChannel::publish_sync_event_json(&e1, room, bot, &allow_from, &dedup, &tx);
    let msg = rx.try_recv().expect("首个合法事件必须发布");
    assert_eq!(msg.sender_id, "@u:m.org");
    assert_eq!(msg.content, "hello");
    MatrixChannel::publish_sync_event_json(&e1, room, bot, &allow_from, &dedup, &tx);
    assert!(
        rx.try_recv().is_err(),
        "同 event_id 重放必须被去重丢弃（BUG-20261201-123）"
    );

    // ② sender 字段缺失 → 不发布（BUG-123 新闸：慢路径 None→continue 对齐）。
    let e2 = b123_json_event(Some("$a2"), None, "m.room.message", "m.text");
    MatrixChannel::publish_sync_event_json(&e2, room, bot, &allow_from, &dedup, &tx);
    // ③ sender 空串 → 不发布（开放 allow_from 下不再放行）。
    let e3 = b123_json_event(Some("$a3"), Some(""), "m.room.message", "m.text");
    MatrixChannel::publish_sync_event_json(&e3, room, bot, &allow_from, &dedup, &tx);
    assert!(
        rx.try_recv().is_err(),
        "sender 缺失/空的事件不得发布（BUG-20261201-123 快慢路径对齐）"
    );

    // ④ 非 m.room.message → 不发布。
    let e4 = b123_json_event(Some("$a4"), Some("@u:m.org"), "m.room.member", "m.text");
    MatrixChannel::publish_sync_event_json(&e4, room, bot, &allow_from, &dedup, &tx);
    // ⑤ msgtype 非 m.text → 不发布（BUG-20261121-055 同口径）。
    let e5 = b123_json_event(Some("$a5"), Some("@u:m.org"), "m.room.message", "m.image");
    MatrixChannel::publish_sync_event_json(&e5, room, bot, &allow_from, &dedup, &tx);
    // ⑥ bot 自身消息 → 不发布。
    let e6 = b123_json_event(Some("$a6"), Some(bot), "m.room.message", "m.text");
    MatrixChannel::publish_sync_event_json(&e6, room, bot, &allow_from, &dedup, &tx);
    assert!(
        rx.try_recv().is_err(),
        "非消息事件 / 非 m.text / bot 自身事件不得发布"
    );

    // ⑦ event_id 缺失 → 保守放行（宁重复不丢），且同形态重发两次都发布。
    let e7 = b123_json_event(None, Some("@u:m.org"), "m.room.message", "m.text");
    MatrixChannel::publish_sync_event_json(&e7, room, bot, &allow_from, &dedup, &tx);
    assert!(rx.try_recv().is_ok(), "event_id 缺失必须保守放行");
    MatrixChannel::publish_sync_event_json(&e7, room, bot, &allow_from, &dedup, &tx);
    assert!(
        rx.try_recv().is_ok(),
        "event_id 缺失时重发也不丢弃（键缺失宁重复不丢语义）"
    );
    assert!(rx.try_recv().is_err(), "观测完毕不应有残留消息");
}

/// BUG-20261201-123 慢路径去重锁：process_sync_events 同 event_id 处理两次
/// 只产出一次（homeserver at-least-once 重推 / next_batch 缺失轮重拉同窗口
/// 的进程内投影）；event_id 全缺 → 保守放行全产出；channel 级 dedup 实例
/// 跨快慢路径共享（慢路径消费过的 id，快路径同 id 也丢）。
#[test]
fn b123_slow_path_dedup_and_missing_id_conservative_pass() {
    let config = MatrixConfig {
        homeserver: "https://matrix.org".to_string(),
        user_id: "@bot:matrix.org".to_string(),
        access_token: "token".to_string(),
        room_id: None,
        allow_from: Vec::new(),
    };
    let ch = MatrixChannel::new(config, test_bus()).unwrap();

    let mk_event = |id: Option<&str>| MatrixEvent {
        event_type: "m.room.message".to_string(),
        content: Some(MatrixContent {
            msgtype: Some("m.text".to_string()),
            body: Some("Hello".to_string()),
        }),
        sender: Some("@user:matrix.org".to_string()),
        event_id: id.map(|s| s.to_string()),
        origin_server_ts: Some(1),
    };
    let mk_sync = |events: Vec<MatrixEvent>| MatrixSyncResponse {
        next_batch: "b1".to_string(),
        rooms: Some(MatrixRooms {
            join: Some({
                let mut map = std::collections::HashMap::new();
                map.insert(
                    "!room:matrix.org".to_string(),
                    MatrixJoinedRoom {
                        timeline: Some(MatrixTimeline { events }),
                    },
                );
                map
            }),
        }),
    };

    // ① 同 event_id 处理两次：第一次产出，第二次去重丢弃。
    let sync_dup = mk_sync(vec![mk_event(Some("$dup1"))]);
    let first = ch.process_sync_events(&sync_dup, "@bot:matrix.org");
    assert_eq!(first.len(), 1, "首次处理必须产出");
    let second = ch.process_sync_events(&sync_dup, "@bot:matrix.org");
    assert!(
        second.is_empty(),
        "同 event_id 第二次处理必须被去重丢弃（BUG-20261201-123）"
    );

    // ② 跨路径共享：慢路径消费过的 id，快路径同 id 也丢（channel 级
    // 单实例 EventDedup）。
    let (tx, mut rx) = broadcast::channel::<InboundMessage>(16);
    let allow_from: Vec<String> = Vec::new();
    let fast = b123_json_event(
        Some("$dup1"),
        Some("@user:matrix.org"),
        "m.room.message",
        "m.text",
    );
    MatrixChannel::publish_sync_event_json(
        &fast,
        "!room:matrix.org",
        "@bot:matrix.org",
        &allow_from,
        &ch.event_dedup,
        &tx,
    );
    assert!(
        rx.try_recv().is_err(),
        "慢路径已消费的 event_id 必须经共享 dedup 在快路径同样丢弃"
    );

    // ③ event_id 全缺 → 保守放行（两条都产出，宁重复不丢）。
    let ch2 = MatrixChannel::new(
        MatrixConfig {
            homeserver: "https://matrix.org".to_string(),
            user_id: "@bot:matrix.org".to_string(),
            access_token: "token".to_string(),
            room_id: None,
            allow_from: Vec::new(),
        },
        test_bus(),
    )
    .unwrap();
    let sync_missing = mk_sync(vec![mk_event(None), mk_event(None)]);
    let got = ch2.process_sync_events(&sync_missing, "@bot:matrix.org");
    assert_eq!(
        got.len(),
        2,
        "event_id 缺失的事件必须保守放行（宁重复不丢）"
    );
}

// BUG-20261221-046 回归锁：空 user_id 构造期 loud 拒绝——user_id 是自回声闸
// 唯一防线（/sync 送回 bot 自己的消息；缺失时每条 bot 回复被当新消息再答 =
// 无限自对话，event_id 去重拦不住）。齐备放行。
#[test]
fn test_matrix_new_rejects_empty_user_id() {
    let base = MatrixConfig {
        homeserver: "https://matrix.org".to_string(),
        user_id: String::new(),
        access_token: "token".to_string(),
        room_id: None,
        allow_from: Vec::new(),
    };
    // MatrixChannel 无 Debug，expect_err 不可用——match 取 Err。
    let err = match MatrixChannel::new(base.clone(), test_bus()) {
        Err(e) => e,
        Ok(_) => panic!("空 user_id 应被拒绝"),
    };
    assert!(
        err.to_string().contains("user_id"),
        "错误应指向 user_id: {err}"
    );

    let ok = MatrixChannel::new(
        MatrixConfig {
            user_id: "@bot:matrix.org".to_string(),
            ..base
        },
        test_bus(),
    );
    assert!(ok.is_ok(), "齐备 user_id 应构造通过");
}
