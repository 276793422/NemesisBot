use super::*;

fn test_bus() -> broadcast::Sender<InboundMessage> {
    let (tx, _) = broadcast::channel(256);
    tx
}

#[tokio::test]
async fn test_bluesky_channel_new_validates() {
    let config = BlueskyConfig {
        server: String::new(),
        handle: String::new(),
        password: String::new(),
        did: None,
        poll_interval: 0,
        allow_from: Vec::new(),
    };
    assert!(BlueskyChannel::new(config, test_bus()).is_err());
}

#[tokio::test]
async fn test_bluesky_channel_lifecycle() {
    let config = BlueskyConfig {
        server: "https://bsky.social".to_string(),
        handle: "test.bsky.social".to_string(),
        password: "password".to_string(),
        did: None,
        poll_interval: 10,
        allow_from: Vec::new(),
    };
    let ch = BlueskyChannel::new(config, test_bus()).unwrap();
    assert_eq!(ch.name(), "bluesky");

    ch.start().await.unwrap();
    assert!(*ch.running.read());

    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[test]
fn test_build_post_uri() {
    let uri = BlueskyChannel::build_post_uri("did:plc:abc123", "3k2la7bfx2x2y");
    assert_eq!(uri, "at://did:plc:abc123/app.bsky.feed.post/3k2la7bfx2x2y");
}

#[test]
fn test_seen_tracking() {
    let config = BlueskyConfig {
        server: "https://bsky.social".to_string(),
        handle: "test.bsky.social".to_string(),
        password: "password".to_string(),
        did: None,
        poll_interval: 10,
        allow_from: Vec::new(),
    };
    let ch = BlueskyChannel::new(config, test_bus()).unwrap();

    assert!(!ch.is_seen("notif-1"));
    ch.mark_seen("notif-1");
    assert!(ch.is_seen("notif-1"));
}

#[test]
fn test_default_poll_interval() {
    let config = BlueskyConfig {
        server: "https://bsky.social".to_string(),
        handle: "test.bsky.social".to_string(),
        password: "password".to_string(),
        did: None,
        poll_interval: 0,
        allow_from: Vec::new(),
    };
    let ch = BlueskyChannel::new(config, test_bus()).unwrap();
    assert_eq!(ch.config.poll_interval, 10);
}

// ---- New tests ----

#[test]
fn test_bluesky_config_with_did() {
    let config = BlueskyConfig {
        server: "https://bsky.social".into(),
        handle: "user.bsky.social".into(),
        password: "pass".into(),
        did: Some("did:plc:abc".into()),
        poll_interval: 30,
        allow_from: vec!["did:plc:other".into()],
    };
    assert!(config.did.is_some());
    assert_eq!(config.poll_interval, 30);
}

#[test]
fn test_seen_tracking_multiple() {
    let config = BlueskyConfig {
        server: "https://bsky.social".to_string(),
        handle: "test.bsky.social".to_string(),
        password: "password".to_string(),
        did: None,
        poll_interval: 10,
        allow_from: Vec::new(),
    };
    let ch = BlueskyChannel::new(config, test_bus()).unwrap();

    for i in 0..10 {
        assert!(!ch.is_seen(&format!("n-{}", i)));
        ch.mark_seen(&format!("n-{}", i));
        assert!(ch.is_seen(&format!("n-{}", i)));
    }
}

#[test]
fn test_build_post_uri_various() {
    let uri = BlueskyChannel::build_post_uri("did:plc:test123", "abc");
    assert!(uri.starts_with("at://"));
    assert!(uri.contains("did:plc:test123"));
    assert!(uri.ends_with("/abc"));
}

#[tokio::test]
async fn test_bluesky_double_stop() {
    let config = BlueskyConfig {
        server: "https://bsky.social".to_string(),
        handle: "test.bsky.social".to_string(),
        password: "password".to_string(),
        did: None,
        poll_interval: 10,
        allow_from: Vec::new(),
    };
    let ch = BlueskyChannel::new(config, test_bus()).unwrap();
    ch.start().await.unwrap();
    ch.stop().await.unwrap();
    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

// ---- BUG-20261113-149（allow_from 死键） / BUG-20261113-150（首启回灌）回归 ----

fn bluesky_notif_json(
    uri: &str,
    reason: &str,
    did: &str,
    handle: &str,
    text: &str,
) -> serde_json::Value {
    serde_json::json!({
        "uri": uri,
        "cid": format!("cid-{uri}"),
        "reason": reason,
        "author": {"did": did, "handle": handle},
        "record": {"text": text}
    })
}

fn seen_map() -> std::sync::Arc<parking_lot::RwLock<SeenTable>> {
    std::sync::Arc::new(parking_lot::RwLock::new(SeenTable::default()))
}

const OWN_DID: &str = "did:plc:me";

/// BUG-20261113-149：allow_from 白名单闸（匹配 Bluesky handle）——白名单外
/// mention/reply 不发布；白名单内照常；空 = 全放行。
#[test]
fn test_bug149_ingest_notification_allow_from_gate() {
    let seen = seen_map();
    let bus = test_bus();
    let mut rx = bus.subscribe();

    let notif = bluesky_notif_json(
        "at://did:plc:x/app.bsky.feed.post/1",
        "mention",
        "did:plc:x",
        "intruder.bsky.social",
        "hello bot",
    );
    let allowed = vec!["alice.bsky.social".to_string()];

    // 白名单外：不发布
    assert!(!BlueskyChannel::ingest_notification(
        &notif, OWN_DID, &seen, &allowed, &bus
    ));
    assert!(rx.try_recv().is_err());
    // 白名单外不消耗去重表（闸在去重前）
    assert!(
        !seen
            .read()
            .map
            .contains_key("at://did:plc:x/app.bsky.feed.post/1")
    );

    // 白名单内：发布
    let notif_alice = bluesky_notif_json(
        "at://did:plc:a/app.bsky.feed.post/2",
        "reply",
        "did:plc:a",
        "alice.bsky.social",
        "replying to you",
    );
    assert!(BlueskyChannel::ingest_notification(
        &notif_alice,
        OWN_DID,
        &seen,
        &allowed,
        &bus
    ));
    let inbound = rx.try_recv().expect("allowed sender must publish");
    assert_eq!(inbound.channel, "bluesky");
    assert_eq!(inbound.sender_id, "alice.bsky.social");
    assert_eq!(inbound.content, "replying to you");
}

/// BUG-20261113-149：空 allow_from = 全放行。
#[test]
fn test_bug149_ingest_notification_empty_allow_from_allows_all() {
    let seen = seen_map();
    let bus = test_bus();
    let mut rx = bus.subscribe();

    let notif = bluesky_notif_json(
        "at://did:plc:y/app.bsky.feed.post/3",
        "mention",
        "did:plc:y",
        "anyone.bsky.social",
        "hello",
    );
    assert!(BlueskyChannel::ingest_notification(
        &notif,
        OWN_DID,
        &seen,
        &[],
        &bus
    ));
    assert!(rx.try_recv().is_ok());
}

/// 自发帖闸（既有行为钉死）：author.did == own_did 的 mention 不发布。
#[test]
fn test_bug149_ingest_notification_own_post_rejected() {
    let seen = seen_map();
    let bus = test_bus();
    let mut rx = bus.subscribe();

    let notif = bluesky_notif_json(
        "at://did:plc:me/app.bsky.feed.post/4",
        "mention",
        OWN_DID,
        "me.bsky.social",
        "my own post mentioning myself",
    );
    assert!(!BlueskyChannel::ingest_notification(
        &notif,
        OWN_DID,
        &seen,
        &[],
        &bus
    ));
    assert!(rx.try_recv().is_err());
}

/// BUG-20261113-150：mark_notifications_seen 首轮基线——窗口内
/// mention/reply uri 全标已见不发布（follow 不标）；后续同 uri 再
/// ingest 被去重。
#[test]
fn test_bug150_mark_notifications_seen_baseline_then_dedup() {
    let seen = seen_map();
    let bus = test_bus();
    let mut rx = bus.subscribe();

    let notifications = vec![
        bluesky_notif_json(
            "at://did:plc:x/app.bsky.feed.post/10",
            "mention",
            "did:plc:x",
            "alice.bsky.social",
            "old question",
        ),
        bluesky_notif_json(
            "at://did:plc:y/app.bsky.feed.post/11",
            "reply",
            "did:plc:y",
            "bob.bsky.social",
            "old reply",
        ),
        bluesky_notif_json(
            "at://did:plc:z/app.bsky.feed.post/12",
            "follow",
            "did:plc:z",
            "carol.bsky.social",
            "",
        ),
    ];

    // 首轮基线：mention/reply 标已见，零发布
    BlueskyChannel::mark_notifications_seen(&notifications, &seen);
    assert!(rx.try_recv().is_err(), "baseline must not publish");
    assert!(
        seen.read()
            .map
            .contains_key("at://did:plc:x/app.bsky.feed.post/10")
    );
    assert!(
        seen.read()
            .map
            .contains_key("at://did:plc:y/app.bsky.feed.post/11")
    );
    assert!(
        !seen
            .read()
            .map
            .contains_key("at://did:plc:z/app.bsky.feed.post/12")
    );

    // 同一 mention 再进来 → 去重不发布
    assert!(!BlueskyChannel::ingest_notification(
        &notifications[0],
        OWN_DID,
        &seen,
        &[],
        &bus
    ));
    assert!(rx.try_recv().is_err());
}

/// BUG-20261125-019 回归锁：start/stop 必须维护 base running 旗标 + 幂等双启
/// 守卫（BUG-20261121-050 同构家族横向扫漏网补齐——manager 的 start_all 守卫 /
/// any_channel_running / status 上报三消费点都读 trait is_running）。
/// 服务端点指 loopback 死端口（后台 receive loop 连接失败零外网，start 本体
/// 不阻塞）；二次 start 走幂等守卫诚实跳过（不 spawn 第二个 receive loop）。
#[tokio::test]
async fn b019_start_stop_maintain_base_running_flag_and_guard_duplicate_start() {
    let config = BlueskyConfig {
        server: "http://127.0.0.1:1".to_string(),
        handle: "h".to_string(),
        password: "p".to_string(),
        did: None,
        poll_interval: 3600,
        allow_from: Vec::new(),
    };
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let ch = BlueskyChannel::new(config, tx).unwrap();
    assert!(!ch.base.is_running());

    ch.start().await.unwrap();
    assert!(
        ch.base.is_running(),
        "start 后 trait is_running 必须为 true（BUG-20261125-019）"
    );
    ch.start().await.unwrap();
    assert!(ch.base.is_running());

    ch.stop().await.unwrap();
    assert!(
        !ch.base.is_running(),
        "stop 后 trait is_running 必须为 false"
    );
}

/// BUG-20261125-026 回归锁：seen 表溢出 FIFO 逐出最旧而非 clear 全遗忘。
/// 原形态 >500 时 clear() 只留当前 1 条——同批溢出点之后的窗口内旧通知
/// 立即重发布、下一轮窗口其余旧通知（~24 条）再重灌 = bot 对旧帖成批
/// 重复回复（重启丢内存有 first_poll 基线守，clear 制造同态状态却不触发
/// 基线）。修复后：容量帽仍生效，但轮询窗口内（≤25 条 << 500）条目
/// 任何时刻完整保留；重复插入不重复入队（FIFO 序不腐化）。
#[test]
fn b026_seen_table_overflow_fifo_evicts_oldest_keeps_recent() {
    let seen = seen_map();

    // 灌到容量帽并溢出 1 条（原形态此处触发 clear 全遗忘）
    for i in 0..501 {
        seen.write().insert(format!("at://x/{i}"));
    }
    {
        let table = seen.read();
        assert!(
            table.map.len() <= 500,
            "容量帽必须仍生效（防长驻进程无界增长）"
        );
        assert!(
            !table.map.contains_key("at://x/0"),
            "最旧条目必须被 FIFO 逐出"
        );
        // 窗口内新近条目全部保留（原 clear 形态只留最后 1 条，本断言红）
        for i in 400..501 {
            assert!(
                table.map.contains_key(&format!("at://x/{i}")),
                "新近条目 at://x/{i} 必须保留（clear 全遗忘会让窗口内旧通知重灌重复回复）"
            );
        }
    }

    // 重复插入不改变 FIFO 序：重插已有键后继续灌新键，逐出的仍按原插入序
    seen.write().insert("at://x/460".to_string());
    for i in 501..510 {
        seen.write().insert(format!("at://x/{i}"));
    }
    let table = seen.read();
    assert!(
        table.map.contains_key("at://x/460"),
        "重插已有键不得让它被当作最新（order 队列不得重复入队）"
    );
    assert!(
        !table.map.contains_key("at://x/0"),
        "继续溢出逐出的仍是最旧条目"
    );
    assert!(table.map.contains_key("at://x/509"), "最新条目必须保留");
}

/// BUG-20261125-026 端到端语义锁：真实触发时序下溢出后窗口旧通知不重发布。
/// 时序复刻：表近满（500 填充条）→ 本轮窗口 old-1/old-2 基线标已见 →
/// 新通知 X ingest 触发插入溢出（原形态此处 clear 全遗忘，只留 X）→
/// 下一轮窗口 old-1 再进来必须去重（原形态 contains_key false → 重灌
/// 重复回复）。X 本身恰好被原形态 clear 重插保留，单看 X 不分红——
/// 分红点是窗口内其余条目。
#[test]
fn b026_overflow_does_not_republish_window_notifications() {
    let seen = seen_map();
    let bus = test_bus();
    let mut rx = bus.subscribe();

    // 表灌到恰满容量（历史轮次积累）
    for i in 0..500 {
        seen.write().insert(format!("at://filler/{i}"));
    }

    // 本轮窗口 old-1/old-2 基线标已见（最近条目，排在队列尾部）
    let old1 = bluesky_notif_json(
        "at://did:plc:w/app.bsky.feed.post/old-1",
        "mention",
        "did:plc:w",
        "walter.bsky.social",
        "old mention",
    );
    let old2 = bluesky_notif_json(
        "at://did:plc:v/app.bsky.feed.post/old-2",
        "reply",
        "did:plc:v",
        "vera.bsky.social",
        "old reply",
    );
    BlueskyChannel::mark_notifications_seen(&[old1.clone(), old2.clone()], &seen);
    assert!(rx.try_recv().is_err(), "基线不发布");

    // 新通知 X（未见过）触发插入溢出
    let fresh = bluesky_notif_json(
        "at://did:plc:n/app.bsky.feed.post/new-1",
        "mention",
        "did:plc:n",
        "newcomer.bsky.social",
        "fresh mention",
    );
    assert!(
        BlueskyChannel::ingest_notification(&fresh, OWN_DID, &seen, &[], &bus),
        "新通知必须正常发布"
    );
    let first = rx.try_recv().expect("X 发布一次");
    assert_eq!(first.sender_id, "newcomer.bsky.social");

    // 下一轮窗口 old-1 再进来：必须去重零发布
    // （原形态 clear 后 contains_key false → 重灌重复回复，本断言红）
    assert!(
        !BlueskyChannel::ingest_notification(&old1, OWN_DID, &seen, &[], &bus),
        "溢出淘汰后窗口内旧通知不得重发布（BUG-20261125-026 核心）"
    );
    assert!(rx.try_recv().is_err(), "去重命中必须零发布");

    // old-2 同理
    assert!(
        !BlueskyChannel::ingest_notification(&old2, OWN_DID, &seen, &[], &bus),
        "窗口内第二个旧通知同样不得重发布"
    );
    assert!(rx.try_recv().is_err(), "全程只允许 X 一条发布");
}

// ---- BUG-20261130-084：post_reply root 解析（官方 get_reply_refs 语义）回归锁 ----

/// 最小 HTTP mock（裸 TcpListener，axum 在本 crate 是 wecom feature 依赖
/// 不进 bluesky 测试面，形态与 signal b083 同源）：循环 accept，每个连接
/// 读一个完整请求（headers + Content-Length body），按预置响应队列逐个
/// 回 200，把 (path, body) 经 mpsc 交还测试断言。
async fn spawn_wire_mock(
    responses: Vec<String>,
) -> (
    std::net::SocketAddr,
    tokio::sync::mpsc::Receiver<(String, String)>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let queue = std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::from(
        responses,
    )));
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let tx = tx.clone();
            let queue = queue.clone();
            tokio::spawn(async move {
                // 读 header 区到 \r\n\r\n
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                let header_end = loop {
                    let n = stream.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "连接 EOF 早于 header 完整");
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = find_sub(&buf, b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                // 解析 Content-Length（大小写不敏感）
                let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let cl: usize = headers
                    .lines()
                    .find(|l| {
                        l.split(':')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .eq_ignore_ascii_case("content-length")
                    })
                    .and_then(|l| l.split(':').nth(1))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                // 读 body 满 CL
                while buf.len() < header_end + cl {
                    let n = stream.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "连接 EOF 早于 body 完整");
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body = String::from_utf8_lossy(&buf[header_end..header_end + cl]).to_string();
                let path = headers
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split(' ')
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                // 按队列顺序回 200（getRecord 场景响应与 createRecord 响应
                // 由测试按调用序预置）
                let resp_body = queue
                    .lock()
                    .await
                    .pop_front()
                    .unwrap_or_else(|| "{}".to_string());
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = tx.send((path, body)).await;
            });
        }
    });
    (addr, rx)
}

fn find_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn wire_channel(addr: std::net::SocketAddr) -> BlueskyChannel {
    let config = BlueskyConfig {
        server: format!("http://{addr}"),
        handle: "test.bsky.social".into(),
        password: "pw".into(),
        did: None,
        poll_interval: 10,
        allow_from: Vec::new(),
    };
    let ch = BlueskyChannel::new(config, test_bus()).unwrap();
    *ch.access_token.write() = "test-token".to_string();
    *ch.did.write() = "did:plc:me".to_string();
    ch
}

/// BUG-20261130-084 回归锁（深层线程）：AT Protocol 官方 get_reply_refs
/// 参考实现（docs.bsky.app/docs/advanced-guides/posts）语义——父帖
/// value.reply 在场（父帖本身是回复帖）时必须取 reply.root.uri 再
/// getRecord 一次拿权威 root uri+cid，createRecord 的 reply.root 必须
/// 指线程根而非直接父帖。修复前恒 root=parent：深层线程回复把直接父帖
/// 填进 root 槽，线程被拦腰截断成碎片树（客户端按 root 分组渲染）。
#[tokio::test]
async fn b084_deep_thread_reply_resolves_thread_root() {
    let parent_uri = "at://did:plc:parent/app.bsky.feed.post/parent1";
    let root_uri = "at://did:plc:root/app.bsky.feed.post/root1";
    let get_record_json = |uri: &str, cid: &str, reply: Option<serde_json::Value>| {
        let mut value = serde_json::json!({ "$type": "app.bsky.feed.post", "text": "hi" });
        if let Some(r) = reply {
            value["reply"] = r;
        }
        serde_json::json!({ "uri": uri, "cid": cid, "value": value }).to_string()
    };
    let responses = vec![
        // 第 1 次 getRecord：父帖（带 reply.root → 深层线程）
        get_record_json(
            parent_uri,
            "cid-parent",
            Some(serde_json::json!({
                "root": { "uri": root_uri, "cid": "cid-root" },
                "parent": { "uri": root_uri, "cid": "cid-root" },
            })),
        ),
        // 第 2 次 getRecord：线程根本身（权威 uri/cid）
        get_record_json(root_uri, "cid-root", None),
        // createRecord 响应
        serde_json::json!({ "uri": "at://did:plc:me/app.bsky.feed.post/new1", "cid": "cid-new" })
            .to_string(),
    ];
    let (addr, mut rx) = spawn_wire_mock(responses).await;
    let ch = wire_channel(addr);

    ch.post_reply(parent_uri, "deep reply").await.unwrap();

    // 请求序：getRecord(父帖) → getRecord(线程根) → createRecord
    let mut reqs = Vec::new();
    for _ in 0..3 {
        let (path, body) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("5s 内必须收到请求")
            .expect("mock 服务端不得提前退出");
        reqs.push((path, body));
    }
    assert!(
        reqs[0].0.starts_with("/xrpc/com.atproto.repo.getRecord?"),
        "第 1 个请求必须是 getRecord（父帖）: {}",
        reqs[0].0
    );
    assert!(
        reqs[0].0.contains("repo=did:plc:parent") && reqs[0].0.contains("rkey=parent1"),
        "getRecord 必须解析父帖 AT URI: {}",
        reqs[0].0
    );
    assert!(
        reqs[1].0.starts_with("/xrpc/com.atproto.repo.getRecord?"),
        "第 2 个请求必须是 getRecord（reply.root.uri 二次解析）: {}",
        reqs[1].0
    );
    assert!(
        reqs[1].0.contains("rkey=root1"),
        "第二次 getRecord 必须打向 reply.root.uri（rkey=root1）: {}",
        reqs[1].0
    );
    assert_eq!(
        reqs[2].0, "/xrpc/com.atproto.repo.createRecord",
        "第 3 个请求必须是 createRecord"
    );
    let obj: serde_json::Value = serde_json::from_str(&reqs[2].1)
        .unwrap_or_else(|e| panic!("body 非合法 JSON: {e}: {}", reqs[2].1));
    // payload = CreateRecordRequest 信封，帖子 record 在 record 键下
    let record = &obj["record"];
    assert_eq!(
        obj["repo"], "did:plc:me",
        "createRecord repo 必须是本账号 DID"
    );
    assert_eq!(
        record["reply"]["root"]["uri"], root_uri,
        "reply.root.uri 必须是线程根（修复前 = 直接父帖 = 线程拦腰截断）: {}",
        reqs[2].1
    );
    assert_eq!(
        record["reply"]["root"]["cid"], "cid-root",
        "reply.root.cid 必须来自权威 getRecord 响应: {}",
        reqs[2].1
    );
    assert_eq!(
        record["reply"]["parent"]["uri"], parent_uri,
        "reply.parent.uri 必须是直接父帖: {}",
        reqs[2].1
    );
    assert_eq!(
        record["reply"]["parent"]["cid"], "cid-parent",
        "reply.parent.cid 必须来自父帖 getRecord 响应: {}",
        reqs[2].1
    );
}

/// BUG-20261130-084 回归锁（顶层帖）：父帖 value 无 reply 键 = 父帖即
/// 线程根——只一次 getRecord，reply.root == reply.parent == 父帖
/// （官方 get_reply_refs「The parent record is a top-level post, so it
/// is also the root」臂）。
#[tokio::test]
async fn b084_top_level_reply_root_equals_parent() {
    let parent_uri = "at://did:plc:parent/app.bsky.feed.post/top1";
    let responses = vec![
        serde_json::json!({
            "uri": parent_uri,
            "cid": "cid-top",
            "value": { "$type": "app.bsky.feed.post", "text": "top-level post" }
        })
        .to_string(),
        serde_json::json!({ "uri": "at://did:plc:me/app.bsky.feed.post/new2", "cid": "cid-new" })
            .to_string(),
    ];
    let (addr, mut rx) = spawn_wire_mock(responses).await;
    let ch = wire_channel(addr);

    ch.post_reply(parent_uri, "top reply").await.unwrap();

    let mut reqs = Vec::new();
    for _ in 0..2 {
        let (path, body) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("5s 内必须收到请求")
            .expect("mock 服务端不得提前退出");
        reqs.push((path, body));
    }
    assert!(
        reqs[0].0.starts_with("/xrpc/com.atproto.repo.getRecord?"),
        "顶层帖只需一次 getRecord: {}",
        reqs[0].0
    );
    assert_eq!(
        reqs[1].0, "/xrpc/com.atproto.repo.createRecord",
        "第 2 个请求必须是 createRecord"
    );
    let obj: serde_json::Value =
        serde_json::from_str(&reqs[1].1).unwrap_or_else(|e| panic!("body 非合法 JSON: {e}"));
    let record = &obj["record"];
    assert_eq!(
        record["reply"]["root"]["uri"], parent_uri,
        "顶层帖 root = 父帖（parent 即 root）"
    );
    assert_eq!(
        record["reply"]["parent"]["uri"], parent_uri,
        "顶层帖 parent = 父帖"
    );
    assert_eq!(
        record["reply"]["root"]["cid"], "cid-top",
        "顶层帖 root cid 来自父帖 getRecord 响应"
    );
}

// BUG-20261207-010 回归锁:Debug 输出脱敏会话凭据,非敏感字段保留。
#[test]
fn test_session_response_debug_redacts_jwt() {
    let resp = BlueskySessionResponse {
        did: "did:plc:abc".to_string(),
        handle: "alice.bsky.social".to_string(),
        access_jwt: "jwt_secret_material".to_string(),
        refresh_jwt: Some("refresh_secret_material".to_string()),
        active: Some(true),
    };
    let dbg = format!("{:?}", resp);
    assert!(!dbg.contains("jwt_secret_material"));
    assert!(!dbg.contains("refresh_secret_material"));
    assert!(dbg.contains("<redacted>"));
    assert!(dbg.contains("alice.bsky.social"));
    // 序列化路径不变(登录响应解析不受 Debug 脱敏影响)
    let json = serde_json::json!({
        "did": "did:plc:x", "handle": "h",
        "accessJwt": "aj", "refreshJwt": "rj"
    });
    let parsed: BlueskySessionResponse = serde_json::from_value(json).unwrap();
    assert_eq!(parsed.access_jwt, "aj");
}

// BUG-20261221-050：翻页判据纯函数——cursor+水位双闸；本页最老一条
// （newest-first 尾部 indexedAt）新于水位才翻页；indexedAt 缺失/解析
// 失败/无 cursor/无水位（首轮基线期）一律诚实停。
#[test]
fn bug050_keep_paging_watermark_predicate() {
    let watermark = chrono::DateTime::parse_from_rfc3339("2026-12-21T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);

    // 无 cursor：停
    assert!(!BlueskyChannel::keep_paging(
        None,
        Some("2026-12-21T10:00:00Z"),
        Some(watermark)
    ));
    // 无水位（首轮基线期）：停——家族语义，老积压不回灌
    assert!(!BlueskyChannel::keep_paging(
        Some("cur"),
        Some("2026-12-21T10:00:00Z"),
        None
    ));
    // 最老一条仍新于水位：翻页（窗口内条目可能在下一页）
    assert!(BlueskyChannel::keep_paging(
        Some("cur"),
        Some("2026-12-21T00:00:01Z"),
        Some(watermark)
    ));
    // 最老一条已落后水位：停
    assert!(!BlueskyChannel::keep_paging(
        Some("cur"),
        Some("2026-12-20T23:59:59Z"),
        Some(watermark)
    ));
    // indexedAt 缺失 / 解析失败：诚实停（不赌服务端排序）
    assert!(!BlueskyChannel::keep_paging(
        Some("cur"),
        None,
        Some(watermark)
    ));
    assert!(!BlueskyChannel::keep_paging(
        Some("cur"),
        Some("not-a-timestamp"),
        Some(watermark)
    ));
}
