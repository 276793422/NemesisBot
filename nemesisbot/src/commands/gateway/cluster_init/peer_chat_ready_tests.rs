//! peer_chat 就绪闸回归锁（BUG-20261224-015）。
//!
//! 背景：网关节点重启时 RPC 端口开放（`rpc_server_ref.start()`，默认
//! `peer_chat` 桩回假 ACK `accepted`）早于真 `PeerChatHandler` 注册 ~1.6s；
//! 对端探针翻 Online 触发的 D0b 转派落进该间隙即被吞（账本停在
//! `[cancelled, dispatched]`）。就绪闸在端口开放前抢占注册 gated handler：
//! 未就绪=有界保持，就绪=交真身，超时=Err（fail-closed，不回假 ACK）。
//! 独立测试文件（仓库纪律：生产文件只留声明行）。

use super::{
    PEER_CHAT_READY_POLL, PEER_CHAT_READY_WAIT, peer_chat_wait_ready, register_peer_chat_gated,
};
use nemesis_cluster::rpc::server::{RpcServer, RpcServerConfig};
use serde_json::json;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// 就绪后到达：零等待直取真身（budget=0 也成立）。
#[test]
fn ready_slot_returns_immediately() {
    let slot: OnceLock<u32> = OnceLock::new();
    let _ = slot.set(42);
    let got = peer_chat_wait_ready(&slot, Duration::ZERO).expect("ready slot must resolve");
    assert_eq!(got, 42);
}

/// 未就绪 + 零预算：拒绝（Err）而不是放行——fail-closed 契约本体。
#[test]
fn empty_slot_is_rejected_not_acked() {
    let slot: OnceLock<u32> = OnceLock::new();
    let start = Instant::now();
    let err = peer_chat_wait_ready(&slot, Duration::ZERO)
        .expect_err("empty slot with zero budget must be Err");
    assert!(err.contains("not ready"), "unexpected error text: {err}");
    // 只探一次：不得落入轮询睡眠。
    assert!(start.elapsed() < Duration::from_secs(1));
}

/// T47 竞态本体：请求在装配间隙到达 → 保持到真 handler 就绪 → 交真身。
#[test]
fn request_during_gap_is_held_until_ready() {
    let slot: Arc<OnceLock<u32>> = Arc::new(OnceLock::new());
    let filler = Arc::clone(&slot);
    let fill_after = Duration::from_millis(40);
    std::thread::spawn(move || {
        std::thread::sleep(fill_after);
        let _ = filler.set(7);
    });
    let start = Instant::now();
    let got = peer_chat_wait_ready(&slot, Duration::from_secs(10))
        .expect("slot must be filled by the filler thread");
    let waited = start.elapsed();
    assert_eq!(got, 7);
    // 保持时长 ≥ 填充延迟 − 一个轮询步长的调度松弛（Windows 计时器
    // 粒度 ~15ms）：证明请求确实被保持，而不是提前放行/拒绝。
    let slack = PEER_CHAT_READY_POLL + Duration::from_millis(15);
    assert!(
        waited + slack >= fill_after,
        "request was not held until ready: waited {waited:?}"
    );
}

/// 永不就绪：预算耗尽 → Err（不无限等，不假放行）。
#[test]
fn budget_expiry_rejects_when_never_ready() {
    let slot: OnceLock<u32> = OnceLock::new();
    let budget = Duration::from_millis(60);
    let start = Instant::now();
    let err = peer_chat_wait_ready(&slot, budget)
        .expect_err("never-ready slot must exhaust budget with Err");
    assert!(err.contains("not ready"), "unexpected error text: {err}");
    let waited = start.elapsed();
    assert!(waited >= budget, "gave up before budget: {waited:?}");
    assert!(
        waited < Duration::from_secs(5),
        "overslept budget: {waited:?}"
    );
}

/// T47 竞态回归锁（经真 RpcServer handler 表，与生产同一注册形态）：
/// gated handler 覆盖默认桩后，装配间隙到达的 peer_chat 被保持，真身
/// 就绪后拿到**真身应答**——而不是默认桩的假 ACK `accepted`。
#[test]
fn request_in_gap_is_held_then_served_by_real_handler() {
    let server = Arc::new(RpcServer::new(RpcServerConfig::default()));
    let slot: Arc<OnceLock<&'static str>> = Arc::new(OnceLock::new());
    register_peer_chat_gated(
        |action, handler| {
            server.register_handler(action, handler);
            Ok(())
        },
        &slot,
        Duration::from_secs(30),
        |real, _payload| Ok(json!({ "status": real })),
    )
    .expect("gated handler registration must succeed");

    let srv = Arc::clone(&server);
    let request = std::thread::spawn(move || {
        srv.handle_request_sync("peer_chat", json!({ "task_id": "gap-1" }))
    });
    // 间隙内：请求必须仍被保持（未被默认桩假 ACK、未被拒绝）。
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        !request.is_finished(),
        "peer_chat in assembly gap must be held, not answered"
    );

    // 真身就绪 = 装配尾段回填槽。
    let _ = slot.set("real");
    let resp = request
        .join()
        .expect("request thread")
        .expect("real handler must answer once ready");
    assert_eq!(resp["status"], "real");
}

/// 装配始终没走完：超时回 Err（error 帧），不是默认桩的 `accepted`。
#[test]
fn request_when_never_ready_is_rejected_not_fake_acked() {
    let server = RpcServer::new(RpcServerConfig::default());
    let slot: Arc<OnceLock<&'static str>> = Arc::new(OnceLock::new());
    register_peer_chat_gated(
        |action, handler| {
            server.register_handler(action, handler);
            Ok(())
        },
        &slot,
        Duration::from_millis(50),
        |real, _payload| Ok(json!({ "status": real })),
    )
    .expect("gated handler registration must succeed");
    let err = server
        .handle_request_sync("peer_chat", json!({ "task_id": "never" }))
        .expect_err("never-ready gate must reject with Err (no fake ACK)");
    assert!(err.contains("not ready"), "unexpected error text: {err}");
}

/// 生产预算漂移锁：必须显著小于 board 派发侧 RPC 超时 30s
/// （`nemesis-web` handlers/board/cluster_backend.rs `dispatch` 内联
/// `Duration::from_secs(30)`）——否则超时兜底晚于对端超时，
/// fail-closed 退化为悬等。
#[test]
fn production_wait_stays_under_dispatch_rpc_timeout() {
    assert!(PEER_CHAT_READY_WAIT < Duration::from_secs(30));
    assert!(PEER_CHAT_READY_WAIT > Duration::from_secs(5));
}
