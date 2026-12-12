use super::*;

fn test_bus() -> broadcast::Sender<InboundMessage> {
    let (tx, _) = broadcast::channel(256);
    tx
}

#[test]
fn test_strip_html_tags() {
    assert_eq!(strip_html_tags("<p>Hello</p>"), "Hello");
    assert_eq!(strip_html_tags("<b>bold</b> text"), "bold text");
    assert_eq!(strip_html_tags("<a href=\"url\">link</a>"), "link");
}

#[test]
fn test_strip_html_entities() {
    assert_eq!(strip_html_tags("a &amp; b"), "a & b");
    assert_eq!(strip_html_tags("&lt;tag&gt;"), "<tag>");
}

#[tokio::test]
async fn test_mastodon_channel_new_validates() {
    let config = MastodonConfig {
        server: String::new(),
        access_token: String::new(),
        allow_from: Vec::new(),
    };
    assert!(MastodonChannel::new(config, test_bus()).is_err());
}

#[tokio::test]
async fn test_mastodon_channel_lifecycle() {
    let config = MastodonConfig {
        server: "https://mastodon.social".to_string(),
        access_token: "token".to_string(),
        allow_from: Vec::new(),
    };
    let ch = MastodonChannel::new(config, test_bus()).unwrap();
    assert_eq!(ch.name(), "mastodon");

    ch.start().await.unwrap();
    assert!(*ch.running.read());

    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[test]
fn test_seen_notification_tracking() {
    let config = MastodonConfig {
        server: "https://mastodon.social".to_string(),
        access_token: "token".to_string(),
        allow_from: Vec::new(),
    };
    let ch = MastodonChannel::new(config, test_bus()).unwrap();

    assert!(!ch.is_seen("notif-1"));
    ch.mark_seen("notif-1");
    assert!(ch.is_seen("notif-1"));
}

#[test]
fn test_notifications_url() {
    let config = MastodonConfig {
        server: "https://mastodon.social".to_string(),
        access_token: "token".to_string(),
        allow_from: Vec::new(),
    };
    let ch = MastodonChannel::new(config, test_bus()).unwrap();
    assert_eq!(
        ch.notifications_url(),
        "https://mastodon.social/api/v1/notifications"
    );
}

// ---- New tests ----

#[test]
fn test_strip_html_complex() {
    assert_eq!(
        strip_html_tags("<div><p>para1</p><p>para2</p></div>"),
        "para1para2"
    );
    assert_eq!(strip_html_tags("no html here"), "no html here");
    assert_eq!(strip_html_tags(""), "");
    // &nbsp; is an HTML entity, not a tag; strip_html_tags leaves entities as-is
    // (it only decodes the 5 common formatting entities, and &nbsp; isn't among them).
    assert_eq!(strip_html_tags("&nbsp;"), "&nbsp;");
}

#[test]
fn test_mastodon_config_with_allow_from() {
    let config = MastodonConfig {
        server: "https://m.social".into(),
        access_token: "tok".into(),
        allow_from: vec!["@user@m.social".into()],
    };
    assert_eq!(config.allow_from.len(), 1);
}

#[test]
fn test_seen_notification_multiple() {
    let config = MastodonConfig {
        server: "https://mastodon.social".into(),
        access_token: "token".into(),
        allow_from: Vec::new(),
    };
    let ch = MastodonChannel::new(config, test_bus()).unwrap();
    for i in 0..20 {
        assert!(!ch.is_seen(&format!("n-{}", i)));
        ch.mark_seen(&format!("n-{}", i));
        assert!(ch.is_seen(&format!("n-{}", i)));
    }
}

#[tokio::test]
async fn test_mastodon_double_stop() {
    let config = MastodonConfig {
        server: "https://mastodon.social".into(),
        access_token: "token".into(),
        allow_from: Vec::new(),
    };
    let ch = MastodonChannel::new(config, test_bus()).unwrap();
    ch.start().await.unwrap();
    ch.stop().await.unwrap();
    ch.stop().await.unwrap();
}

// ---- BUG-20261113-149（allow_from 死键） / BUG-20261113-150（首启回灌）回归 ----

fn mastodon_mention_json(id: &str, username: &str, content: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "type": "mention",
        "account": {"id": "a1", "username": username, "display_name": null},
        "status": {"id": format!("s-{id}"), "content": content, "in_reply_to_id": null}
    })
}

fn seen_map() -> std::sync::Arc<parking_lot::RwLock<HashMap<String, u64>>> {
    std::sync::Arc::new(parking_lot::RwLock::new(HashMap::new()))
}

/// 插入序号源（BUG-20261211-016）：去重表 value 存登记序号，超限按序号升序淘汰。
fn seen_seq() -> std::sync::Arc<std::sync::atomic::AtomicU64> {
    std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0))
}

/// BUG-20261113-149：allow_from 白名单闸——白名单外 mention 不发布；
/// 白名单内照常；空 = 全放行。
#[test]
fn test_bug149_ingest_notification_allow_from_gate() {
    let seen = seen_map();
    let seq = seen_seq();
    let bus = test_bus();
    let mut rx = bus.subscribe();

    let notif = mastodon_mention_json("n1", "intruder", "<p>hello</p>");
    let allowed = vec!["alice".to_string()];

    // 白名单外：不发布
    assert!(!MastodonChannel::ingest_notification(
        &notif, &seen, &seq, &allowed, &bus
    ));
    assert!(rx.try_recv().is_err());
    // 白名单外 mention 不应消耗去重表（闸在去重前）
    assert!(!seen.read().contains_key("n1"));

    // 白名单内：发布
    let notif_alice = mastodon_mention_json("n2", "alice", "<p>hi bot</p>");
    assert!(MastodonChannel::ingest_notification(
        &notif_alice,
        &seen,
        &seq,
        &allowed,
        &bus
    ));
    let inbound = rx.try_recv().expect("allowed sender must publish");
    assert_eq!(inbound.channel, "mastodon");
    assert_eq!(inbound.sender_id, "alice");
    assert_eq!(inbound.chat_id, "s-n2");
    assert_eq!(inbound.content, "hi bot");
}

/// BUG-20261113-149：空 allow_from = 全放行（家族惯例）。
#[test]
fn test_bug149_ingest_notification_empty_allow_from_allows_all() {
    let seen = seen_map();
    let seq = seen_seq();
    let bus = test_bus();
    let mut rx = bus.subscribe();

    let notif = mastodon_mention_json("n1", "anyone", "<p>hello</p>");
    assert!(MastodonChannel::ingest_notification(
        &notif,
        &seen,
        &seq,
        &[],
        &bus
    ));
    assert!(rx.try_recv().is_ok());
}

/// BUG-20261113-150：mark_mentions_seen 首轮基线——窗口内 mention 全标
/// 已见不发布；后续对同 id 再 ingest 被去重（不重复回复旧帖）。
#[test]
fn test_bug150_mark_mentions_seen_baseline_then_dedup() {
    let seen = seen_map();
    let seq = seen_seq();
    let bus = test_bus();
    let mut rx = bus.subscribe();

    let notifications = vec![
        mastodon_mention_json("old-1", "alice", "<p>old question</p>"),
        mastodon_mention_json("old-2", "bob", "<p>old other</p>"),
        serde_json::json!({
            "id": "f-1",
            "type": "follow",
            "account": {"id": "a3", "username": "carol", "display_name": null}
        }),
    ];

    // 首轮基线：全标已见（follow 类型不标），零发布
    MastodonChannel::mark_mentions_seen(&notifications, &seen, &seq);
    assert!(rx.try_recv().is_err(), "baseline must not publish");
    assert!(seen.read().contains_key("old-1"));
    assert!(seen.read().contains_key("old-2"));
    assert!(!seen.read().contains_key("f-1"));

    // 同一 mention 再进来（重启场景下 seen 表存活时的重复投递）→ 去重不发布
    assert!(!MastodonChannel::ingest_notification(
        &notifications[0],
        &seen,
        &seq,
        &[],
        &bus
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn strip_html_tags_no_double_decode_of_escaped_entities() {
    // R2318：`&amp;` 必须最后解——原文转义形态 `&amp;lt;`（用户发的字面
    // "&lt;"）只解一跳回 "&lt;"，不得塌陷成 "<"（旧链 &amp; 先行 = 双解码）。
    assert_eq!(strip_html_tags("&amp;lt;"), "&lt;");
    assert_eq!(strip_html_tags("&amp;amp;"), "&amp;");
    // 用户发字面文本 "&quot;X&quot;"，服务端只转义 `&` 一层 → 单跳解回字面。
    assert_eq!(strip_html_tags("&amp;quot;X&amp;quot;"), "&quot;X&quot;");
    // 正常单层转义照常解码。
    assert_eq!(
        strip_html_tags("&lt;a&gt; &amp; &quot;b&quot;"),
        "<a> & \"b\""
    );
}

#[test]
fn strip_html_tags_decodes_apos_entity() {
    // &apos; 是 HTML5 命名实体（部分 Mastodon 前端产物），与 &#39; 等义。
    assert_eq!(strip_html_tags("it&apos;s"), "it's");
    assert_eq!(strip_html_tags("it&#39;s"), "it's");
}

/// BUG-20261125-019 回归锁：start/stop 必须维护 base running 旗标 + 幂等双启
/// 守卫（BUG-20261121-050 同构家族横向扫漏网补齐——manager 的 start_all 守卫 /
/// any_channel_running / status 上报三消费点都读 trait is_running）。
/// 服务端点指 loopback 死端口（后台 receive loop 连接失败零外网，start 本体
/// 不阻塞）；二次 start 走幂等守卫诚实跳过（不 spawn 第二个 receive loop）。
#[tokio::test]
async fn b019_start_stop_maintain_base_running_flag_and_guard_duplicate_start() {
    let config = MastodonConfig {
        server: "http://127.0.0.1:1".to_string(),
        access_token: "t".to_string(),
        allow_from: Vec::new(),
    };
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let ch = MastodonChannel::new(config, tx).unwrap();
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

// ---------------------------------------------------------------------------
// BUG-20261211-016 回归锁：去重缓存超限淘汰按插入序（最旧出局、最新保留）。
// 修复前 HashMap 迭代序随进程随机种子漂移，裸 keys().take(5000) 淘汰的是
// 随机的一半——新近通知的去重记录可能被错杀（重复回复）、最旧反而保留。

#[test]
fn b016_overflow_evicts_oldest_via_mark_seen() {
    let config = MastodonConfig {
        server: "http://127.0.0.1:1".to_string(),
        access_token: "t".to_string(),
        allow_from: Vec::new(),
    };
    let ch = MastodonChannel::new(config, test_bus()).unwrap();
    for i in 0..10001 {
        ch.mark_seen(&format!("n{i}"));
    }
    // 前 5000 条（最旧）淘汰、其余保留
    assert!(!ch.is_seen("n0"), "最旧必须淘汰");
    assert!(!ch.is_seen("n4999"), "淘汰边界：第 5000 条出局");
    assert!(ch.is_seen("n5000"), "保留边界：第 5001 条起保留");
    assert!(ch.is_seen("n10000"), "最新必须保留");
}

#[test]
fn b016_overflow_evicts_oldest_via_ingest_notification() {
    let seen = seen_map();
    let seq = seen_seq();
    let bus = test_bus();
    // 空正文 mention：去重登记后走「内容为空」诚实丢弃，不进总线（聚焦去重面）
    for i in 0..10001 {
        let notif = mastodon_mention_json(&format!("n{i}"), "alice", "");
        assert!(
            !MastodonChannel::ingest_notification(&notif, &seen, &seq, &[], &bus),
            "空正文不发布"
        );
    }
    assert!(!seen.read().contains_key("n0"), "最旧必须淘汰");
    assert!(seen.read().contains_key("n5000"), "保留边界");
    assert!(seen.read().contains_key("n10000"), "最新必须保留");
    assert_eq!(seen.read().len(), 5001);
}

#[test]
fn b016_mark_mentions_seen_registers_seq_order() {
    // 基线登记同样带序号（与 ingest 同表，超限时同淘汰语义）
    let seen = seen_map();
    let seq = seen_seq();
    let notifications = vec![
        mastodon_mention_json("old-1", "alice", "<p>a</p>"),
        mastodon_mention_json("old-2", "bob", "<p>b</p>"),
    ];
    MastodonChannel::mark_mentions_seen(&notifications, &seen, &seq);
    let map = seen.read();
    assert_eq!(map.len(), 2);
    assert!(
        map["old-1"] < map["old-2"],
        "登记序号必须反映窗口顺序（old-1 先于 old-2）"
    );
}
