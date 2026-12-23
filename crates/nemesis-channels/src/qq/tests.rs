use super::*;

#[tokio::test]
async fn test_qq_channel_new_validates() {
    let config = QQConfig {
        app_id: String::new(),
        app_secret: String::new(),
        ..Default::default()
    };
    let (tx, _rx) = broadcast::channel(256);
    assert!(QQChannel::new(config, tx).is_err());
}

#[tokio::test]
async fn test_qq_channel_lifecycle() {
    let config = QQConfig {
        app_id: "app-123".to_string(),
        app_secret: "secret".to_string(),
        ..Default::default()
    };
    let (tx, _rx) = broadcast::channel(256);
    let ch = QQChannel::new(config, tx).unwrap();
    assert_eq!(ch.name(), "qq");

    ch.start().await.unwrap();
    assert!(*ch.running.read());

    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[test]
fn test_is_duplicate() {
    let config = QQConfig {
        app_id: "app-123".to_string(),
        app_secret: "secret".to_string(),
        ..Default::default()
    };
    let (tx, _rx) = broadcast::channel(256);
    let ch = QQChannel::new(config, tx).unwrap();

    assert!(!ch.is_duplicate("msg-1"));
    assert!(ch.is_duplicate("msg-1")); // second time is duplicate
    assert!(!ch.is_duplicate("msg-2"));
}

// ---------------------------------------------------------------------------
// 回归锁（BUG-20261125-032）：去重表接线——QQ 网关 at-least-once +
// RESUMED 重放会重复投递同一 msg_id；此前去重表存在但生产分派路径
// 零调用（死代码），重放消息重复喂 agent。

#[test]
fn b032_should_dispatch_first_seen_then_duplicate() {
    let map = Arc::new(parking_lot::RwLock::new(HashMap::new()));
    let seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
    assert!(QQChannel::should_dispatch(&map, &seq, "msg-a"), "首见放行");
    assert!(!QQChannel::should_dispatch(&map, &seq, "msg-a"), "重复丢弃");
    assert!(
        QQChannel::should_dispatch(&map, &seq, "msg-b"),
        "另一条放行"
    );
    // c2c / group 共表：同 ID 跨事件形态同样去重（同一消息不会合法地
    // 以两种事件类型重复投递）
    assert!(!QQChannel::should_dispatch(&map, &seq, "msg-a"));
    // 表内容：两条登记
    assert_eq!(map.read().len(), 2);
}

#[test]
fn b032_should_dispatch_empty_id_always_passes() {
    let map = Arc::new(parking_lot::RwLock::new(HashMap::new()));
    let seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
    // 空 ID 恒放行：无键可查；若登记空键，全部无 ID 消息折叠成一条
    assert!(QQChannel::should_dispatch(&map, &seq, ""));
    assert!(QQChannel::should_dispatch(&map, &seq, ""));
    assert!(QQChannel::should_dispatch(&map, &seq, ""));
    // 空键不得污染表
    assert_eq!(map.read().len(), 0, "空 ID 不登记");
}

#[test]
fn b032_is_duplicate_delegates_to_shared_table() {
    // 实例方法与静态 helper 必须共享同一张表（Arc 槽位接线语义）
    let config = QQConfig {
        app_id: "app-123".to_string(),
        app_secret: "secret".to_string(),
        ..Default::default()
    };
    let (tx, _rx) = broadcast::channel(256);
    let ch = QQChannel::new(config, tx).unwrap();
    assert!(QQChannel::should_dispatch(
        &ch.processed_ids,
        &ch.processed_seq,
        "msg-x"
    ));
    assert!(
        ch.is_duplicate("msg-x"),
        "静态 helper 登记后实例方法必须可见"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261211-016 回归锁：去重表超限按插入序号淘汰（最旧出局、最新保留）。
// 修复前 HashMap 迭代序随进程随机种子漂移，裸 keys().take(5000) 淘汰的是
// 随机的一半——RESUMED 重放窗口内事件时新近记录可能被错杀（重复投递）。

#[test]
fn b016_overflow_evicts_oldest() {
    let map = Arc::new(parking_lot::RwLock::new(HashMap::new()));
    let seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
    for i in 0..10001 {
        let id = format!("m{i}");
        assert!(
            QQChannel::should_dispatch(&map, &seq, &id),
            "首见 {id} 放行"
        );
    }
    assert!(!map.read().contains_key("m0"), "最旧必须淘汰");
    assert!(
        !map.read().contains_key("m4999"),
        "淘汰边界：第 5000 条出局"
    );
    assert!(
        map.read().contains_key("m5000"),
        "保留边界：第 5001 条起保留"
    );
    assert!(map.read().contains_key("m10000"), "最新必须保留");
    assert_eq!(map.read().len(), 5001);
    // 被淘汰的旧 msg_id（RESUMED 重放场景）重新登记放行
    assert!(
        QQChannel::should_dispatch(&map, &seq, "m0"),
        "淘汰后首见再放行"
    );
}

#[test]
fn test_default_config() {
    let config = QQConfig::default();
    assert_eq!(config.api_base, "https://api.sgroup.qq.com");
    assert!(config.app_id.is_empty());
}

#[test]
fn test_handle_c2c_message() {
    let (tx, mut rx) = broadcast::channel(256);

    let data = serde_json::json!({
        "content": "Hello from C2C",
        "author": {
            "user_openid": "user_open_123"
        },
        "id": "msg-c2c-1"
    });

    QQChannel::handle_c2c_message(&data, &tx, &[], &empty_passive());

    let inbound = rx.try_recv().unwrap();
    assert_eq!(inbound.channel, "qq");
    assert_eq!(inbound.sender_id, "user_open_123");
    assert_eq!(inbound.chat_id, "c2c:user_open_123");
    assert_eq!(inbound.content, "Hello from C2C");
    assert_eq!(inbound.metadata.get("message_id").unwrap(), "msg-c2c-1");
    assert_eq!(inbound.metadata.get("chat_type").unwrap(), "c2c");
}

#[test]
fn test_handle_group_message() {
    let (tx, mut rx) = broadcast::channel(256);

    let data = serde_json::json!({
        "content": "Hello from group",
        "author": {
            "member_openid": "member_456"
        },
        "group_openid": "group_789",
        "id": "msg-group-1"
    });

    QQChannel::handle_group_message(&data, &tx, &[], &empty_passive());

    let inbound = rx.try_recv().unwrap();
    assert_eq!(inbound.channel, "qq");
    assert_eq!(inbound.sender_id, "member_456");
    assert_eq!(inbound.chat_id, "group:group_789");
    assert_eq!(inbound.content, "Hello from group");
    assert_eq!(inbound.metadata.get("group_openid").unwrap(), "group_789");
    assert_eq!(inbound.metadata.get("chat_type").unwrap(), "group");
}

#[test]
fn test_handle_c2c_message_filtered() {
    let (tx, mut rx) = broadcast::channel(256);

    let data = serde_json::json!({
        "content": "Blocked message",
        "author": {
            "user_openid": "blocked_user"
        },
        "id": "msg-blocked"
    });

    QQChannel::handle_c2c_message(&data, &tx, &["allowed_user".to_string()], &empty_passive());
    assert!(rx.try_recv().is_err());
}

// ---------------------------------------------------------------------------
// 回归锁（BUG-20261108-018）：循环尾退避等待必须真的睡满时长，且可被取消
// 打断。旧形态 `select! { sleep => {}, async {} => {} }` 空 async 臂立即
// Ready，sleep 被完全短路（断连后零间隔重连锤击 QQ 网关）。

#[tokio::test]
async fn b018_backoff_wait_sleeps_full_duration_without_cancel() {
    let (_tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    let start = std::time::Instant::now();
    let slept = QQChannel::backoff_wait(std::time::Duration::from_millis(50), &mut rx).await;
    assert!(slept, "无取消时必须返回 true（睡满）");
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(45),
        "退避等待被短路，实际只等了 {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn b018_backoff_wait_returns_false_on_cancel() {
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    let start = std::time::Instant::now();
    drop(tx); // sender 侧 drop → oneshot 立即完成（取消语义含 drop）
    let slept = QQChannel::backoff_wait(std::time::Duration::from_secs(3600), &mut rx).await;
    assert!(!slept, "取消触发时必须返回 false（打断退避）");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "取消未能打断退避等待，实际耗时 {:?}",
        start.elapsed()
    );
}

// 回归锁（BUG-20261108-018）：出站 token 自愈骨架的被拒判定——只有
// HTTP 非 2xx（token 过期 wire 形态）触发刷新重试；传输层错误与空槽
// 错误前缀不同，不得触发（防无限刷新循环）。

#[test]
fn b018_is_send_rejected_matches_http_rejection_only() {
    assert!(QQChannel::is_send_rejected(&NemesisError::Channel(
        "QQ C2C send error: {\"code\":11253,\"message\":\"access_token has expired\"}".to_string()
    )));
    assert!(QQChannel::is_send_rejected(&NemesisError::Channel(
        "QQ group send error: unauthorized".to_string()
    )));
    assert!(
        !QQChannel::is_send_rejected(&NemesisError::Channel(
            "QQ C2C send failed: connection refused".to_string()
        )),
        "传输层错误不触发 token 刷新重试"
    );
    assert!(
        !QQChannel::is_send_rejected(&NemesisError::Channel(
            "QQ access token not available".to_string()
        )),
        "空槽错误不触发重试（空槽由发送前惰性补种兜底）"
    );
    assert!(!QQChannel::is_send_rejected(&NemesisError::Timeout(
        "x".to_string()
    )));
}

// BUG-20261109-012 回归锁：api_base 尾斜杠归一（构造期写回 = 5 个消费点
// 含 spawn 闭包捕获的单一漏斗）——双斜杠路径会让 accessToken/消息/gateway
// 全部 404 断链。
#[tokio::test]
async fn qq_api_base_trailing_slash_normalized() {
    let config = QQConfig {
        app_id: "app".to_string(),
        app_secret: "sec".to_string(),
        api_base: "https://api.sgroup.qq.com/".to_string(),
        ..Default::default()
    };
    let (tx, _rx) = broadcast::channel(256);
    let ch = QQChannel::new(config, tx).unwrap();
    assert_eq!(
        ch.config.api_base, "https://api.sgroup.qq.com",
        "api_base 尾斜杠必须在构造期归一"
    );
}

/// BUG-20261121-050 回归锁：stop 必须对称清 base running 旗标（trait
/// is_running 契约面——manager 运行中守卫读它，stop 后残留 true 会让
/// 通道再也无法被 start_all 启动）；手动置位模拟 start 家族模板的置位
/// 效果（修复前 stop 不清 base，本测试红）。start 幂等守卫与
/// set_running(true) 接线无法零外网锁住（start 全路径含 QQ API 调用、
/// 无 api 注入能力）——诚实边界：代码与 feishu b046 完整锁定的家族
/// 模板逐字同构。
#[tokio::test]
async fn b050_stop_clears_base_running_flag() {
    let config = QQConfig {
        app_id: "app-123".to_string(),
        app_secret: "secret".to_string(),
        ..Default::default()
    };
    let (tx, _rx) = broadcast::channel(16);
    let ch = QQChannel::new(config, tx).unwrap();

    ch.base.set_running(true);
    *ch.running.write() = true;
    ch.stop().await.unwrap();
    assert!(
        !ch.base.is_running(),
        "stop 必须清 base 旗标（BUG-20261121-050）"
    );
    assert!(!*ch.running.read());
}

// ---------------------------------------------------------------------------
// 回归锁（BUG-20261201-157）：QQ 官方 WS 网关握手整链——此前连接后无
// HELLO 等待、无 IDENTIFY/RESUME 鉴权、无 seq 跟踪，服务端零事件投递
// （通道永久聋：无限 connect→服务端超时关闭→退避→重连死循环）。协议
// 形态对齐官方 botgo SDK（opcode 表/intents 值/wire 字段逐字锁定）。

#[test]
fn b157_identify_payload_wire_shape() {
    let p = build_identify_payload("QQBot tok123", INTENT_GROUP_MESSAGES);
    assert_eq!(p["op"], OP_IDENTIFY, "IDENTIFY op=2");
    assert_eq!(
        p["d"]["token"], "QQBot tok123",
        "token 形态 = QQBot <access_token>"
    );
    assert_eq!(p["d"]["intents"], INTENT_GROUP_MESSAGES);
    assert_eq!(p["d"]["shard"], serde_json::json!([0, 1]));
}

#[test]
fn b157_resume_payload_wire_shape() {
    let p = build_resume_payload("QQBot tok123", "sess-1", 42);
    assert_eq!(p["op"], OP_RESUME, "RESUME op=6");
    assert_eq!(p["d"]["token"], "QQBot tok123");
    assert_eq!(p["d"]["session_id"], "sess-1");
    assert_eq!(p["d"]["seq"], 42);
}

#[test]
fn b157_heartbeat_payload_carries_last_seq() {
    // botgo：Data = session.LastSeq（首 dispatch 前为 0 非 null）
    assert_eq!(build_heartbeat_payload(Some(7))["op"], OP_HEARTBEAT);
    assert_eq!(build_heartbeat_payload(Some(7))["d"], 7);
    assert_eq!(
        build_heartbeat_payload(None)["d"],
        0,
        "无 seq 时 d=0 非 null"
    );
}

#[test]
fn b157_track_seq_monotonic() {
    let mut seq: Option<i64> = None;
    assert!(track_seq(&mut seq, Some(5)), "None→5 首帧接收");
    assert_eq!(seq, Some(5));
    assert!(
        !track_seq(&mut seq, Some(3)),
        "回退 seq 拒绝（乱序/重放帧不倒退）"
    );
    assert_eq!(seq, Some(5));
    assert!(track_seq(&mut seq, Some(6)), "前进正常接收");
    assert_eq!(seq, Some(6));
    assert!(!track_seq(&mut seq, Some(0)), "s≤0 非法值忽略");
    assert!(!track_seq(&mut seq, None), "无 s 帧（ack 等）不推进");
    assert_eq!(seq, Some(6));
}

#[test]
fn b157_parse_hello_interval() {
    assert_eq!(
        parse_hello_interval(Some(&serde_json::json!({"heartbeat_interval": 30000}))),
        Some(30000)
    );
    assert_eq!(
        parse_hello_interval(Some(&serde_json::json!({}))),
        None,
        "缺字段回退固定节奏"
    );
    assert_eq!(
        parse_hello_interval(Some(&serde_json::json!({"heartbeat_interval": 0}))),
        None,
        "零值非法回退"
    );
    assert_eq!(
        parse_hello_interval(Some(&serde_json::json!("garbage"))),
        None,
        "d 非对象诚实 None"
    );
    assert_eq!(parse_hello_interval(None), None);
}

#[test]
fn b157_parse_invalid_session_resumable() {
    assert!(
        parse_invalid_session_resumable(Some(&serde_json::json!(true))),
        "d=true 立即可 RESUME"
    );
    assert!(
        !parse_invalid_session_resumable(Some(&serde_json::json!(false))),
        "d=false 会话作废"
    );
    assert!(
        parse_invalid_session_resumable(Some(&serde_json::json!("true"))),
        "字符串宽容形态"
    );
    assert!(!parse_invalid_session_resumable(Some(&serde_json::json!(
        "false"
    ))));
    assert!(!parse_invalid_session_resumable(None), "缺失从严=不可续");
    assert!(
        !parse_invalid_session_resumable(Some(&serde_json::json!("garbage"))),
        "未知值从严=不可续"
    );
}

#[test]
fn b157_dispatch_event_parses_op_and_t() {
    // HELLO 帧：op 层控制帧（无 t）
    let hello: QqDispatchEvent =
        serde_json::from_str(r#"{"op":10,"d":{"heartbeat_interval":30000}}"#).unwrap();
    assert_eq!(hello.op, Some(OP_HELLO));
    assert!(hello.t.is_none());
    // dispatch 帧：带 t 带 s
    let ev: QqDispatchEvent =
        serde_json::from_str(r#"{"op":0,"s":12,"t":"C2C_MESSAGE_CREATE","d":{"id":"m1"}}"#)
            .unwrap();
    assert_eq!(ev.op, Some(OP_DISPATCH));
    assert_eq!(ev.s, Some(12));
    assert_eq!(ev.t.as_deref(), Some("C2C_MESSAGE_CREATE"));
}

#[test]
fn b157_intent_group_messages_anchors_botgo_value() {
    // botgo websocket_intent.go：IntentGroupMessages = 1 << 25
    // （同时覆盖 GROUP_AT_MESSAGE_CREATE 与 C2C_MESSAGE_CREATE）
    assert_eq!(INTENT_GROUP_MESSAGES, 1 << 25);
    assert_eq!(INTENT_GROUP_MESSAGES, 33554432);
}

#[test]
fn b157_opcode_table_anchors_botgo_values() {
    // botgo websocket_opcode.go iota 序列逐值锚定
    assert_eq!(OP_DISPATCH, 0);
    assert_eq!(OP_HEARTBEAT, 1);
    assert_eq!(OP_IDENTIFY, 2);
    assert_eq!(OP_RESUME, 6);
    assert_eq!(OP_RECONNECT, 7);
    assert_eq!(OP_INVALID_SESSION, 9);
    assert_eq!(OP_HELLO, 10);
    assert_eq!(OP_HEARTBEAT_ACK, 11);
}
// ---------------------------------------------------------------------------
// D4-A 批次一（R6110 立案，2026-12-14 用户裁决 A）：peer_kind/peer_id 路由
// 元数据契约履约回归——群聊恒 per-peer（session_key 含 peerID），私聊
// direct（dm_scope Main 设计不动）。
// ---------------------------------------------------------------------------

#[test]
fn test_peer_metadata_c2c_and_group() {
    // C2C 私聊：peer=direct+sender。
    let (tx, mut rx) = broadcast::channel(256);
    QQChannel::handle_c2c_message(
        &serde_json::json!({
            "content": "hello",
            "id": "m-1",
            "author": {"user_openid": "u-c2c"}
        }),
        &tx,
        &[],
        &empty_passive(),
    );
    let inbound = rx.try_recv().unwrap();
    assert_eq!(inbound.metadata.get("peer_kind").unwrap(), "direct");
    assert_eq!(inbound.metadata.get("peer_id").unwrap(), "u-c2c");

    // 群聊：peer=group+group_openid。
    let (tx2, mut rx2) = broadcast::channel(256);
    QQChannel::handle_group_message(
        &serde_json::json!({
            "content": "hi",
            "id": "m-2",
            "author": {"member_openid": "u-member"},
            "group_openid": "g-openid-1"
        }),
        &tx2,
        &[],
        &empty_passive(),
    );
    let inbound2 = rx2.try_recv().unwrap();
    assert_eq!(inbound2.metadata.get("peer_kind").unwrap(), "group");
    assert_eq!(inbound2.metadata.get("peer_id").unwrap(), "g-openid-1");
}

// ---------------------------------------------------------------------------
// BUG-20261221-052：被动回复登记/解析——此前出站 msg_id 硬编码 None，
// 全部按主动消息发（平台 5 分钟回复窗口外拒收）。record/resolve 纯逻辑
// 单测（Instant 可回拨构造过期项）。
// ---------------------------------------------------------------------------

/// 空被动回复表（既有 handler 测试同款签名适配）。
fn empty_passive()
-> std::sync::Arc<parking_lot::Mutex<HashMap<String, (String, std::time::Instant, u32)>>> {
    std::sync::Arc::new(parking_lot::Mutex::new(HashMap::new()))
}

#[test]
fn bug052_passive_reply_record_and_resolve() {
    let map = parking_lot::Mutex::new(HashMap::new());

    // 登记：空 msg_id / 空 chat_id 是 no-op（不炸不登记）
    QQChannel::record_passive_reply(&map, "c2c:u1", "");
    QQChannel::record_passive_reply(&map, "", "m-1");
    assert!(map.lock().is_empty());

    // 正常登记 → 首次解析 Some((msg_id, seq=1))，计数递增
    QQChannel::record_passive_reply(&map, "c2c:u1", "rawid-1");
    let (id, seq) = QQChannel::resolve_passive_reply(&map, "c2c:u1").unwrap();
    assert_eq!(id, "rawid-1");
    assert_eq!(seq, 1);
    // 第 2 条起递增 msg_seq（平台契约）
    let (_, seq2) = QQChannel::resolve_passive_reply(&map, "c2c:u1").unwrap();
    assert_eq!(seq2, 2);

    // 未登记的 chat：None（主动消息旧行为）
    assert!(QQChannel::resolve_passive_reply(&map, "c2c:ghost").is_none());
}

#[test]
fn bug052_passive_reply_use_cap_and_expiry() {
    let map = parking_lot::Mutex::new(HashMap::new());

    // 用尽上限（5 次）→ 第 6 次解析 None 并清项
    QQChannel::record_passive_reply(&map, "group:g1", "mid-cap");
    for i in 1..=5 {
        let (_, seq) = QQChannel::resolve_passive_reply(&map, "group:g1")
            .unwrap_or_else(|| panic!("第 {i} 次应在窗口内"));
        assert_eq!(seq, i);
    }
    assert!(
        QQChannel::resolve_passive_reply(&map, "group:g1").is_none(),
        "超 5 次必须耗尽"
    );

    // 过期项（回拨 Instant）→ None 并清项
    map.lock().insert(
        "group:g2".to_string(),
        (
            "mid-old".to_string(),
            std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(
                    PASSIVE_REPLY_WINDOW_SECS + 30,
                ))
                .expect("回拨 330s 不溢出"),
            0,
        ),
    );
    assert!(
        QQChannel::resolve_passive_reply(&map, "group:g2").is_none(),
        "超窗 msg_id 必须回落主动消息（旧行为）"
    );
    assert!(!map.lock().contains_key("group:g2"), "过期项必须被清掉");

    // 登记时顺手清理：插入过期项后再登记新键，旧键消失
    map.lock().insert(
        "group:g3".to_string(),
        (
            "stale".to_string(),
            std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(
                    PASSIVE_REPLY_WINDOW_SECS + 30,
                ))
                .expect("回拨不溢出"),
            0,
        ),
    );
    QQChannel::record_passive_reply(&map, "group:g4", "fresh");
    assert!(!map.lock().contains_key("group:g3"), "登记触发过期清扫");
    assert!(map.lock().contains_key("group:g4"));
}
