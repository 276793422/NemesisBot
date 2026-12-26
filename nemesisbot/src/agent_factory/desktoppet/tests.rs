// 桌宠专属 loop 装配测试（批 3 角色层）。纯函数面 + 分支裁决面——
// 完整 loop 构建归 e2e/活体验收（需要真实 provider），本文件只锁：
// 路由前缀纯函数 / persona 四件套清单 / L0 静默 / 缺件降级 None。

use super::{
    DESKTOPPET_SESSION_PREFIX, PERSONA_REQUIRED_FILES, is_desktoppet_session,
    maybe_build_desktoppet_loop,
};
use crate::agent_factory::SharedResources;
use std::sync::Arc;

// --- is_desktoppet_session（路由单一裁决点）---

#[test]
fn test_desktoppet_session_prefix_matches_channel_session_key() {
    // 通道侧固定会话键 desktoppet:main 命中
    assert!(is_desktoppet_session("desktoppet:main"));
    // 未来多会话扩展（desktoppet:<chat_id>）同前缀命中
    assert!(is_desktoppet_session("desktoppet:win-1"));
    assert_eq!(DESKTOPPET_SESSION_PREFIX, "desktoppet:");
}

#[test]
fn test_desktoppet_session_prefix_rejects_others() {
    // 主会话 / 项目会话 / agent 会话不误伤
    assert!(!is_desktoppet_session("agent:main:session:abc"));
    assert!(!is_desktoppet_session("project:1:session:x"));
    assert!(!is_desktoppet_session(""));
    // 前缀必须是整段：desktoppetx / my-desktoppet:1 不是桌宠会话
    assert!(!is_desktoppet_session("desktoppetx"));
    assert!(!is_desktoppet_session("my-desktoppet:1"));
    // 无冒号裸前缀不命中（前缀常量含冒号）
    assert!(!is_desktoppet_session("desktoppet"));
}

// --- persona 四件套校验（缺一降级 L0）---

#[test]
fn test_persona_required_files_list_matches_plan() {
    // 计划 §5.2 口径：IDENTITY/SOUL/USER/AGENT
    assert_eq!(
        PERSONA_REQUIRED_FILES,
        ["IDENTITY.md", "SOUL.md", "USER.md", "AGENT.md"]
    );
}

#[test]
fn test_maybe_build_returns_none_for_empty_persona_dir() {
    // L0 静默：通道开但 persona_dir 空 = None，不碰文件系统；
    // 通道关恒 None（双闸——配置了角色但没开通道不建空转 loop）。
    let tmp = unique_home("l0_empty");
    let shared = test_shared(&tmp);
    let store = test_session_store(&tmp);
    let bus = Arc::new(nemesis_bus::MessageBus::new());
    assert!(maybe_build_desktoppet_loop(&shared, "", store.clone(), &bus, true).is_none());
    assert!(maybe_build_desktoppet_loop(&shared, "   ", store.clone(), &bus, true).is_none());
    // 通道关：persona_dir 非空也不装配（目录甚至不用存在）
    assert!(
        maybe_build_desktoppet_loop(&shared, "C:\\no-such-persona", store, &bus, false).is_none()
    );
}

#[test]
fn test_maybe_build_degrades_when_persona_dir_missing() {
    let tmp = unique_home("l1_missing");
    let shared = test_shared(&tmp);
    let store = test_session_store(&tmp);
    let bus = Arc::new(nemesis_bus::MessageBus::new());
    // 目录不存在
    let missing = tmp.join("no-such-persona");
    assert!(
        maybe_build_desktoppet_loop(&shared, &missing.to_string_lossy(), store, &bus, true)
            .is_none()
    );
}

#[test]
fn test_maybe_build_degrades_when_persona_dir_incomplete() {
    let tmp = unique_home("l1_half");
    let shared = test_shared(&tmp);
    let store = test_session_store(&tmp);
    let bus = Arc::new(nemesis_bus::MessageBus::new());
    // 只有 IDENTITY（缺 SOUL/USER/AGENT）
    let dir = tmp.join("half-persona");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("IDENTITY.md"), "# 半套人格").unwrap();
    assert!(
        maybe_build_desktoppet_loop(&shared, &dir.to_string_lossy(), store, &bus, true).is_none()
    );
}

// --- 测试夹具 ---

/// 唯一临时目录（Windows SystemTime tick 粒度粗——键加 AtomicU64 序号 +
/// pid；projects_factory_tests 同款纪律）。
fn unique_home(tag: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "nb_dpet_factory_{tag}_{}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        seq
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn test_shared(home: &std::path::Path) -> Arc<SharedResources> {
    Arc::new(SharedResources {
        home: home.to_path_buf(),
        ..Default::default()
    })
}

fn test_session_store(_tmp: &std::path::Path) -> Arc<nemesis_agent::session::SessionStore> {
    Arc::new(nemesis_agent::session::SessionStore::new_in_memory())
}

// --- BUG-20261226-023：路由任务 Lagged 必须入账（076 同族全订阅端纪律）---

#[tokio::test]
async fn test_route_task_records_lagged_survives_and_filters() {
    use nemesis_types::channel::InboundMessage;
    use std::time::Duration;

    // 容量 1 专用总线：订阅在先 + 同步洪灌（broadcast send 是同步调用，
    // current-thread runtime 下路由任务要到首个 await 才被 poll）→
    // 路由任务首个 recv 必报 Lagged，环里只剩最后一条噪声 + marker。
    let bus = Arc::new(nemesis_bus::MessageBus::with_capacity(1));
    let rx = bus.subscribe_inbound();
    let (tx, mut mrx) = tokio::sync::mpsc::channel::<InboundMessage>(8);
    tokio::spawn(super::route_desktoppet_inbound(rx, tx, Arc::clone(&bus)));

    for i in 0..5 {
        let msg = InboundMessage::user_ingress(
            "web".to_string(),
            "u".to_string(),
            format!("chat-{i}"),
            format!("noise {i}"),
        )
        .with_session_key("web:web-abc".to_string());
        assert!(bus.publish_inbound(msg), "有订阅者在，publish 必成功");
    }
    // marker：桌宠会话消息——洪灌后首个被转发到 mpsc 的必须是它。
    let marker = InboundMessage::user_ingress(
        "desktoppet".to_string(),
        "u".to_string(),
        "main".to_string(),
        "marker".to_string(),
    )
    .with_session_key("desktoppet:main".to_string());
    assert!(bus.publish_inbound(marker));

    let got = tokio::time::timeout(Duration::from_secs(5), mrx.recv())
        .await
        .expect("路由任务存活且转发 marker")
        .expect("mpsc 未关闭");
    assert_eq!(got.session_key, "desktoppet:main");
    assert_eq!(got.content, "marker");

    // 会计断言：Lagged 丢帧必须入 bus 账本（BUG-20261226-023 契约）。
    assert!(
        bus.lagged_inbound() >= 1,
        "路由任务 Lagged 丢帧必须 record_inbound_lagged 入账（BUG-20261226-023）"
    );
}
