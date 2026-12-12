//! [`HistoryFilter`] 行为测试：Pass/拦截/应答内容/坏请求兜底。
//!
//! chat_log 走全局 path manager（既有测试同款约定：唯一键 + 测试后清理）。
//! BUG-20261210-016 分离派发后应答帧异步到达——断言位统一走 `wait_frame`
//! 限时轮询；分离语义本身由
//! `inspect_returns_before_serve_completes_decoupled_from_pump`
//! 以 current-thread 运行时确定性钉死（spawn 任务未 poll ⇒ 帧必不在场）。

use std::sync::Arc;

use nemesis_bus::{Filter, FilterChain, FilterDecision};
use nemesis_types::channel::InboundMessage;

use crate::history_filter::HistoryFilter;

struct BusFixture {
    bus: Arc<nemesis_bus::MessageBus>,
}

impl BusFixture {
    fn new() -> Self {
        Self {
            bus: Arc::new(nemesis_bus::MessageBus::new()),
        }
    }

    fn filter(&self) -> HistoryFilter {
        HistoryFilter::new(self.bus.clone())
    }
}

fn unique_session_key() -> String {
    format!(
        "agent:main:session:hf-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// 分离派发（BUG-20261210-016）后应答帧异步到达——限时轮询出站帧。
async fn wait_frame(
    rx: &mut tokio::sync::broadcast::Receiver<nemesis_types::channel::OutboundMessage>,
) -> nemesis_types::channel::OutboundMessage {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match rx.try_recv() {
            Ok(out) => return out,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(e)) => {
                panic!("broadcast lagged, missed the history frame: {e}");
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                panic!("broadcast closed before the history frame arrived");
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {}
        }
        assert!(
            std::time::Instant::now() < deadline,
            "5s 内未收到 history 应答帧"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

fn history_msg(session_key: &str, content: String) -> InboundMessage {
    let mut metadata = std::collections::HashMap::new();
    metadata.insert("request_type".to_string(), "history".to_string());
    metadata.insert("session_id".to_string(), "hf-sid-x".to_string());
    InboundMessage::user_ingress(
        "web".to_string(),
        "tester".to_string(),
        "conn-7".to_string(),
        content,
    )
    .with_session_key(session_key.to_string())
    .with_metadata_map(metadata)
}

#[tokio::test]
async fn non_history_message_passes_without_outbound() {
    let fx = BusFixture::new();
    let mut out_rx = fx.bus.subscribe_outbound();
    let chain: FilterChain<InboundMessage> = FilterChain::new();
    chain.attach(Arc::new(fx.filter()));

    let mut msg = history_msg("agent:main:session:whatever", r#"{"text":1}"#.to_string());
    msg.metadata.remove("request_type"); // 普通 chat.send 形态
    assert_eq!(chain.run(&msg).await, FilterDecision::Pass);
    assert!(out_rx.try_recv().is_err(), "Pass 不得产生任何出站");
}

#[tokio::test]
async fn history_request_intercepted_and_served_from_chat_log() {
    let _home = crate::test_home::lock_home();
    let fx = BusFixture::new();
    let mut out_rx = fx.bus.subscribe_outbound();

    let session_key = unique_session_key();
    // 预置主 workspace chat_log（与生产同一条落盘路径）。
    nemesis_agent::chat_log::append_chat_log(&session_key, "user", "历史问题甲");
    nemesis_agent::chat_log::append_chat_log(&session_key, "assistant", "历史回答乙");
    nemesis_agent::chat_log::append_chat_log(&session_key, "user", "历史问题丙");

    let chain: FilterChain<InboundMessage> = FilterChain::new();
    chain.attach(Arc::new(fx.filter()));

    let payload = serde_json::json!({"request_id": "rq-1", "limit": 20});
    let msg = history_msg(&session_key, payload.to_string());
    assert_eq!(chain.run(&msg).await, FilterDecision::Intercepted);

    // 分离派发后应答帧异步到达（BUG-20261210-016）——限时轮询。
    let out = wait_frame(&mut out_rx).await;
    assert_eq!(out.channel, "web");
    assert_eq!(out.chat_id, "conn-7");
    assert_eq!(out.message_type, "history");

    let v: serde_json::Value = serde_json::from_str(&out.content).expect("合法 JSON");
    assert_eq!(v["request_id"], "rq-1");
    // HD：会话归属回显。
    assert_eq!(v["session_id"], "hf-sid-x");
    // 三条预置行全部可见（含项目会话场景下「loop 不存在也能读」的核心断言）。
    assert_eq!(v["total_count"], 3);
    let msgs = v["messages"].as_array().expect("messages array");
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0]["content"], "历史问题甲");
    assert_eq!(msgs[2]["content"], "历史问题丙");
    // 测试环境环空 → last_seq 省略。
    assert!(v.get("last_seq").is_none());

    nemesis_agent::chat_log::delete_chat_log(&session_key);
}

#[tokio::test]
async fn garbage_payload_gets_empty_page_response_not_silence() {
    let _home = crate::test_home::lock_home();
    let fx = BusFixture::new();
    let mut out_rx = fx.bus.subscribe_outbound();
    let filter = fx.filter();

    let msg = history_msg("agent:main:session:whatever", "not json".to_string());
    assert_eq!(filter.inspect(&msg).await, FilterDecision::Intercepted);

    // 解析失败也必须诚实应答（异步到达，限时轮询）。
    let out = wait_frame(&mut out_rx).await;
    assert_eq!(out.message_type, "history");
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("合法 JSON");
    // 与 loop 内失败路径同形态：request_id=""、空页、无归属。
    assert_eq!(v["request_id"], "");
    assert_eq!(v["messages"], serde_json::json!([]));
    assert_eq!(v["total_count"], 0);
    assert_eq!(v["session_id"], "");
}

#[tokio::test]
async fn empty_session_key_falls_back_to_metadata_derivation() {
    let _home = crate::test_home::lock_home();
    let fx = BusFixture::new();
    let mut out_rx = fx.bus.subscribe_outbound();

    // 非 web 假想发布方：session_key 空，仅带 metadata.session_id——
    // 回落 loop 同款推导（agent:main:session:{sid}）。
    let session_key = unique_session_key();
    let sid = session_key
        .strip_prefix("agent:main:session:")
        .unwrap()
        .to_string();
    nemesis_agent::chat_log::append_chat_log(&session_key, "user", "回落推导可见");

    let filter = fx.filter();
    let mut msg = history_msg("", serde_json::json!({"request_id": "rq-2"}).to_string());
    msg.metadata.insert("session_id".to_string(), sid.clone());
    assert_eq!(filter.inspect(&msg).await, FilterDecision::Intercepted);

    let out = wait_frame(&mut out_rx).await;
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("合法 JSON");
    assert_eq!(v["total_count"], 1);
    assert_eq!(v["messages"][0]["content"], "回落推导可见");

    nemesis_agent::chat_log::delete_chat_log(&session_key);
}

/// BUG-20261210-016 回归钉：inspect 返回时 serve 尚未执行——web 入站泵
/// 串行循环不被大日志读扣队。current-thread 运行时下 spawn 的任务在测试
/// 任务让出前不被 poll，此断言确定性成立；inline await 旧形态此刻帧已在
/// 场（serve 已同步跑完），断言即红。
#[tokio::test]
async fn inspect_returns_before_serve_completes_decoupled_from_pump() {
    let _home = crate::test_home::lock_home();
    let fx = BusFixture::new();
    let mut out_rx = fx.bus.subscribe_outbound();

    let session_key = unique_session_key();
    nemesis_agent::chat_log::append_chat_log(&session_key, "user", "分离派发回归");

    let filter = fx.filter();
    let msg = history_msg(
        &session_key,
        serde_json::json!({"request_id": "rq-detach"}).to_string(),
    );
    assert_eq!(filter.inspect(&msg).await, FilterDecision::Intercepted);

    // inspect 返回瞬间（无 await 让出点）：spawn 的 serve 未被 poll，
    // 出站帧必须尚未产生。
    assert!(
        out_rx.try_recv().is_err(),
        "inspect 返回时帧不得已在场——泵内内联 await 旧形态会在此刻已出帧"
    );

    // 让出运行时 → serve 跑完 → 帧到达（功能性正确性同场钉住）。
    let out = wait_frame(&mut out_rx).await;
    let v: serde_json::Value = serde_json::from_str(&out.content).expect("合法 JSON");
    assert_eq!(v["request_id"], "rq-detach");
    assert_eq!(v["total_count"], 1);
    assert_eq!(v["messages"][0]["content"], "分离派发回归");

    nemesis_agent::chat_log::delete_chat_log(&session_key);
}
