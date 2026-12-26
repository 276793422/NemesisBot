//! 对话框模块的测试。
//!
//! B3 起行协议 TCP 服务退役：广播类用例直接经 `server::subscribe_events`
//! 拿接收端观测 `{"event":..}` 帧（不再起 TCP 客户端）。事件广播是进程级的：
//! 广播类用例与 managed/tests.rs 共享同一把串行锁（`EVENT_BROADCAST_LOCK`）
//! ——managed 的 event() 无过滤，跨文件不互斥=并行交错互相吃帧假红。
//! 共享态 `CORE` 也是进程级的，动它的用例自带归零（`reset_core`）。

use std::time::Duration;

use super::*;
use crate::server;

/// 接收广播帧的墙钟上限（recv_timeout）
const DEADLINE: Duration = Duration::from_secs(5);

/// 广播类/进程级计数用例的串行锁（与 managed/tests.rs 共享，见文件头注释）
use crate::server::EVENT_BROADCAST_LOCK as CHAT_LOCK;

/// 收一帧广播并解析成 JSON（帧文本带尾 `\n`，serde_json 容忍）
fn recv_json(rx: &std::sync::mpsc::Receiver<String>) -> serde_json::Value {
    let line = rx.recv_timeout(DEADLINE).expect("广播帧超时");
    serde_json::from_str(line.trim()).expect("json frame")
}

// ---------------- 纯函数 ----------------

#[test]
fn bubble_first_line_truncates_at_char_boundary() {
    // 40 个中文字符：不截断
    let s = "中".repeat(BUBBLE_MAX_CHARS);
    assert_eq!(bubble_preview(&s, BUBBLE_MAX_CHARS), s);
    // 41 个：截到 40 + 省略号（字符级，不是字节级——中文安全）
    let long = "中".repeat(BUBBLE_MAX_CHARS + 1);
    assert_eq!(bubble_preview(&long, BUBBLE_MAX_CHARS), format!("{s}…"));
    assert_eq!(
        bubble_preview(&long, BUBBLE_MAX_CHARS).chars().count(),
        BUBBLE_MAX_CHARS + 1
    );
}

#[test]
fn bubble_multi_line_takes_first_line_only() {
    let multi = "第一行回复\n第二行不应出现\n第三行";
    assert_eq!(
        bubble_preview(multi, BUBBLE_MAX_CHARS),
        "第一行回复…",
        "多行回复丢弃后续行应补省略号"
    );
    assert!(!bubble_preview(multi, BUBBLE_MAX_CHARS).contains('\n'));
}

#[test]
fn bubble_short_line_untouched() {
    assert_eq!(bubble_preview("你好", BUBBLE_MAX_CHARS), "你好");
    assert_eq!(bubble_preview("", BUBBLE_MAX_CHARS), "");
}

#[test]
fn trim_history_keeps_newest_within_cap() {
    let mut hist: Vec<Entry> = (0..(HISTORY_CAP + 30))
        .map(|i| Entry {
            role: Role::User,
            text: format!("m{i}"),
        })
        .collect();
    trim_history(&mut hist, HISTORY_CAP);
    assert_eq!(hist.len(), HISTORY_CAP);
    // 头部（最旧）被裁掉，尾部（最新）保留
    assert_eq!(hist[0].text, "m30");
    assert_eq!(hist.last().unwrap().text, format!("m{}", HISTORY_CAP + 29));
}

#[test]
fn classify_routes_chat_show_reply() {
    assert_eq!(
        classify(r#"{"action":"chat_show","text":"你好呀"}"#),
        Some(ChatLine::ShowReply("你好呀".into()))
    );
    // 其他动作不拦（say 归引擎）
    assert_eq!(classify(r#"{"action":"say","text":"嘿"}"#), None);
    // 非 JSON 不拦
    assert_eq!(classify("hello"), None);
    // 缺 text 不拦
    assert_eq!(classify(r#"{"action":"chat_show"}"#), None);
}

#[test]
fn classify_routes_chat_upstream() {
    assert_eq!(
        classify(r#"{"event":"chat","text":"在吗","seq":3}"#),
        Some(ChatLine::UpstreamChat("在吗".into()))
    );
    // chat_show 是下行回复形态，归 ShowReply（不归 UpstreamChat）
    assert_eq!(
        classify(r#"{"action":"chat_show","text":"x"}"#),
        Some(ChatLine::ShowReply("x".into()))
    );
    // 其他事件不拦（quit/show/action 归各自处理）
    assert_eq!(classify(r#"{"event":"quit"}"#), None);
    assert_eq!(classify("junk"), None);
}

#[test]
fn classify_routes_status_query() {
    assert_eq!(
        classify(r#"{"action":"chat_status"}"#),
        Some(ChatLine::StatusQuery)
    );
    assert_eq!(classify(r#"{"action":"state"}"#), None);
    assert_eq!(classify("junk"), None);
}

#[test]
fn classify_ignores_retired_subprocess_era_lines() {
    // 子进程形态时代的两类行已随进程内窗口退役：显隐不再是跨进程回报
    // （期望位直写 CORE），chat_toggle 广播不存在——都归引擎/忽略
    assert_eq!(classify(r#"{"action":"chat_vis","value":true}"#), None);
    assert_eq!(classify(r#"{"event":"chat_toggle"}"#), None);
}

// ---------------- 共享态（进程级 CORE；广播类用例串行） ----------------

/// 共享态归零（CORE 是进程级的，用例开头结尾都归，不把状态漏给别的用例）
fn reset_core() {
    let mut c = lock_core();
    c.history.clear();
    c.awaiting = false;
    c.want_open = false;
}

fn history_texts() -> Vec<(Role, String)> {
    lock_core()
        .history
        .iter()
        .map(|e| (e.role, e.text.clone()))
        .collect()
}

#[test]
fn user_line_trims_and_rejects_blank() {
    assert_eq!(user_line("  你好  "), Some("你好"));
    assert_eq!(user_line(""), None);
    assert_eq!(user_line(" \n\t"), None);
}

#[test]
fn push_entry_trims_to_cap_keeping_newest() {
    let mut hist: Vec<Entry> = Vec::new();
    for i in 0..(HISTORY_CAP + 5) {
        push_entry(&mut hist, Role::Bot, &format!("r{i}"), HISTORY_CAP);
    }
    assert_eq!(hist.len(), HISTORY_CAP);
    assert_eq!(hist[0].text, "r5");
    assert_eq!(hist.last().unwrap().text, format!("r{}", HISTORY_CAP + 4));
}

#[test]
fn send_msg_appends_user_entry_sets_awaiting_and_broadcasts() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    server::event_clients_reset_for_tests();
    reset_core();
    let (id, rx) = server::subscribe_events();

    // 空白输入：不发、不入史、不置待回复
    assert!(!send_msg("   "));
    assert!(history_texts().is_empty());
    assert!(!lock_core().awaiting);

    assert!(send_msg("  在吗 "));
    assert_eq!(
        history_texts(),
        vec![(Role::User, "在吗".to_string())],
        "入史的是归一后的文本"
    );
    assert!(lock_core().awaiting);
    // 广播帧到达订阅方（统一通道反连靠这条转发进总线）
    let m = recv_json(&rx);
    assert_eq!(m.get("event"), Some(&serde_json::json!("chat")));
    assert_eq!(m.get("text"), Some(&serde_json::json!("在吗")));
    assert!(m.get("seq").is_some());
    server::unsubscribe_events(id);
    reset_core();
}

#[test]
fn push_reply_appends_bot_entry_and_clears_awaiting() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_core();
    assert!(send_msg("在吗"));
    push_reply("在的");
    assert_eq!(
        history_texts(),
        vec![
            (Role::User, "在吗".to_string()),
            (Role::Bot, "在的".to_string())
        ]
    );
    assert!(!lock_core().awaiting);
    // 无待回复位时的主动下行（桌宠自己冒话）照常入史
    push_reply("再补一句");
    assert_eq!(lock_core().history.len(), 3);
    assert!(!lock_core().awaiting);
    reset_core();
}

#[test]
fn toggle_and_close_drive_want_open() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_core();
    assert!(!want_open());
    assert!(!is_visible(), "诊断读数与期望位同源");
    toggle();
    assert!(want_open());
    assert!(is_visible());
    toggle();
    assert!(!want_open());
    // 关闭钮：期望位落 false，重复关闭幂等
    toggle();
    close();
    assert!(!want_open());
    close();
    assert!(!want_open());
}

// ---------------- 广播帧（串行） ----------------

#[test]
fn chat_broadcast_frames_shape_and_seq_monotonic() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    server::event_clients_reset_for_tests();
    let (id, rx) = server::subscribe_events();

    server::notify_chat_message("你好");
    let m = recv_json(&rx);
    assert_eq!(m.get("event"), Some(&serde_json::json!("chat")));
    assert_eq!(m.get("text"), Some(&serde_json::json!("你好")));
    let seq1 = m.get("seq").and_then(|v| v.as_u64()).expect("seq");

    server::notify_chat_reply("这是回复");
    let r = recv_json(&rx);
    assert_eq!(r.get("event"), Some(&serde_json::json!("chat_reply")));
    assert_eq!(r.get("text"), Some(&serde_json::json!("这是回复")));
    let seq2 = r.get("seq").and_then(|v| v.as_u64()).expect("seq");
    assert!(seq2 > seq1, "seq 必须单调递增：{seq1} -> {seq2}");

    // 再发一条：seq 继续递增（订阅内/进程级皆可观测）
    server::notify_chat_message("第二条");
    let m2 = recv_json(&rx);
    let seq3 = m2.get("seq").and_then(|v| v.as_u64()).expect("seq");
    assert!(seq3 > seq2);

    server::unsubscribe_events(id);
}

// ---------------- 状态应答 ----------------

#[test]
fn chat_status_response_reflects_link_online() {
    // B2：chat_status_response 读统一通道反连在线态（ws_link::LINK_ONLINE
    // 进程级镜像），与行协议通道握手计数脱钩（CHANNELS 不再供数 UI）。
    // 本用例锁应答形状；值面（auth 置位/终态复位）由 ws_link/tests.rs
    // 活体组的 link_online 断言覆盖——测试进程与 ws_link 活体用例并行，
    // LINK_ONLINE 可能瞬时为 true，不锁固定值。
    let resp = serde_json::from_str::<serde_json::Value>(&chat_status_response()).expect("json");
    assert_eq!(resp.get("ok"), Some(&serde_json::json!(true)));
    let online = resp.get("channel_online").expect("缺 channel_online 键");
    assert!(online.is_boolean(), "channel_online 应为布尔: {online}");
}
