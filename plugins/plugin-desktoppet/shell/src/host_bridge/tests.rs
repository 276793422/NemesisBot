//! host_bridge 单测：FFI 封装的应答分类与错误映射（真宿主面由 nemesis-web
//! handler 测试与活体验收覆盖）。
//!
//! 路由名回归锁（2026-12-26 B2 活体验收缺陷）：工具面曾把裸身份名
//! `desktoppet` 当路由键传给宿主 `request_consumer`，被宿主以
//! `no consumer hub` 拒绝——三层假桥（本模块桩 / testutil 的 FakePet 桥 / 壳
//! live 用例的假枢纽）都不校验路由名，所以单测全绿而真链路 query/act
//! 全挂。现由 [`request_pet`] 固定注册名（底层 `request` 私有 = 编译器锁）
//! + [`request_pet_routes_by_registered_name`] 行为锁。
//!
//! 装槽的用例持 [`crate::testutil::global_lock`]：槽是进程全局，工具面测试
//! 并行装自己的假桥——两边必须互斥（纯函数用例不碰槽，不持锁）。

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::protocol::Reply;

fn fake_request_for(reply: &str) -> RequestFn {
    // 闭包转函数指针不成立——用 reply 静态串的二次包装：所有用例共用一个
    // 回显式假宿主（按载荷决定应答），带信封的用例走专用 fake。
    match reply {
        "ECHO" => echo_request,
        "TIMEOUT_ENVELOPE" => timeout_envelope_request,
        "UNREACHABLE_ENVELOPE" => unreachable_envelope_request,
        _ => unreachable!(),
    }
}

extern "C" fn echo_request(
    _name: *const c_char,
    payload: *const c_char,
    _timeout_ms: u32,
    out: *mut *mut c_char,
) -> i32 {
    let line = unsafe { CStr::from_ptr(payload) }
        .to_string_lossy()
        .into_owned();
    let reply = if line.contains("bogus_action") {
        r#"{"ok":false,"err":"unknown action"}"#
    } else {
        r#"{"ok":true}"#
    };
    let c = CString::new(reply).unwrap();
    unsafe { *out = c.into_raw() };
    0
}

extern "C" fn timeout_envelope_request(
    _name: *const c_char,
    _payload: *const c_char,
    _timeout_ms: u32,
    out: *mut *mut c_char,
) -> i32 {
    let c =
        CString::new(json!({"error": "consumer request timeout after 3s"}).to_string()).unwrap();
    unsafe { *out = c.into_raw() };
    -6
}

extern "C" fn unreachable_envelope_request(
    _name: *const c_char,
    _payload: *const c_char,
    _timeout_ms: u32,
    out: *mut *mut c_char,
) -> i32 {
    let c = CString::new(json!({"error": "no active consumer connection"}).to_string()).unwrap();
    unsafe { *out = c.into_raw() };
    -6
}

extern "C" fn noop_free(_ptr: *mut c_char) {}

/// 记账型 free（配平断言用）
static FREED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

extern "C" fn counting_free(_ptr: *mut c_char) {
    FREED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// 未知状态码但照常交出应答缓冲的假宿主（真实宿主只回契约码，交出的
/// 缓冲仍必须归还——谁分配谁释放对状态码不设条件）
extern "C" fn unknown_code_hands_buffer_request(
    _name: *const c_char,
    _payload: *const c_char,
    _timeout_ms: u32,
    out: *mut *mut c_char,
) -> i32 {
    let c = CString::new(r#"{"error":"x"}"#).unwrap();
    unsafe { *out = c.into_raw() };
    -3
}

/// hub send_bounded 失败信封（帧从未入队；文案自带 "timeout" 字样）
extern "C" fn backlog_envelope_request(
    _name: *const c_char,
    _payload: *const c_char,
    _timeout_ms: u32,
    out: *mut *mut c_char,
) -> i32 {
    let c = CString::new(
        json!({"error": "consumer send failed: send queue backlog timeout after 3s (slow/dead client isolation)"}).to_string(),
    )
    .unwrap();
    unsafe { *out = c.into_raw() };
    -6
}

/// 记录型假宿主收到的路由名（[`name_recording_request`] 写入）。
static SEEN_NAMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

extern "C" fn name_recording_request(
    name: *const c_char,
    _payload: *const c_char,
    _timeout_ms: u32,
    out: *mut *mut c_char,
) -> i32 {
    let seen = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    SEEN_NAMES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(seen);
    let c = CString::new(r#"{"ok":true}"#).unwrap();
    unsafe { *out = c.into_raw() };
    0
}

/// 通用 [`request`] 用例的路由名——纯测试值（`request` 不解释名字，名字
/// 的正确性由 [`request_pet_routes_by_registered_name`] 钉）。
const ANY_NAME: &str = "plugin_test";

struct Guard;
impl Guard {
    fn with(request: RequestFn) -> Self {
        install_raw(Some(request), Some(noop_free));
        Guard
    }

    fn with_free(request: RequestFn, free: FreeFn) -> Self {
        install_raw(Some(request), Some(free));
        Guard
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        cleanup();
    }
}

#[test]
fn request_without_install_is_err() {
    let _serial = crate::testutil::global_lock();
    cleanup();
    let r = request(ANY_NAME, "{\"action\":\"state\"}", Duration::from_secs(1));
    assert!(r.is_err(), "未接线应报 Err");
    assert!(r.unwrap_err().contains("未接线"));
}

#[test]
fn request_ok_frame_passes_through() {
    let _serial = crate::testutil::global_lock();
    let _g = Guard::with(fake_request_for("ECHO"));
    let ok = request(ANY_NAME, "{\"action\":\"state\"}", Duration::from_secs(1)).unwrap();
    assert!(matches!(ok, Reply::Ok(_)));
    let err = request(
        ANY_NAME,
        "{\"action\":\"bogus_action\"}",
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(err, Reply::Err(_)));
}

#[test]
fn request_minus6_timeout_envelope_maps_to_timeout() {
    let _serial = crate::testutil::global_lock();
    let _g = Guard::with(fake_request_for("TIMEOUT_ENVELOPE"));
    let r = request(ANY_NAME, "{\"action\":\"quit\"}", Duration::from_secs(1)).unwrap();
    assert!(matches!(r, Reply::Timeout), "-6 timeout 信封应映射 Timeout");
}

#[test]
fn request_minus6_other_envelope_maps_to_unreachable() {
    let _serial = crate::testutil::global_lock();
    let _g = Guard::with(fake_request_for("UNREACHABLE_ENVELOPE"));
    let r = request(ANY_NAME, "{\"action\":\"state\"}", Duration::from_secs(1)).unwrap();
    assert!(
        matches!(r, Reply::Unreachable(ref e) if e.contains("no active consumer connection")),
        "-6 其他信封应映射 Unreachable 带原文"
    );
}

#[test]
fn request_minus6_backlog_envelope_is_unreachable_not_timeout() {
    // BUG-20261230-005：send_bounded 失败 = 帧从未入队，其积压文案自带
    // "timeout" 字样——曾被子串匹配误判成 Timeout，把「没送到」谎报成
    // 「已入队在等」（挂起语义造假）。必须 Unreachable。
    let _serial = crate::testutil::global_lock();
    let _g = Guard::with(backlog_envelope_request);
    let r = request(ANY_NAME, "{\"action\":\"say\"}", Duration::from_secs(1)).unwrap();
    assert!(
        matches!(r, Reply::Unreachable(ref e) if e.contains("consumer send failed")),
        "投递失败信封应映射 Unreachable，实际 {r:?}"
    );
}

#[test]
fn unknown_status_code_still_frees_the_handed_buffer() {
    // BUG-20261230-005：早退臂（-1/-2/-4/未知码）曾跳过归还——宿主交出的
    // 应答缓冲按状态码无条件归还（谁分配谁释放不设条件）。
    let _serial = crate::testutil::global_lock();
    FREED.store(0, std::sync::atomic::Ordering::SeqCst);
    let _g = Guard::with_free(unknown_code_hands_buffer_request, counting_free);
    let r = request(ANY_NAME, "{\"action\":\"state\"}", Duration::from_secs(1));
    assert!(r.is_err(), "未知状态码应 Err");
    assert_eq!(
        FREED.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "宿主交出的缓冲必须被归还"
    );
}

/// 回显「不是 JSON」的应答（状态码 0 + 坏载荷）
extern "C" fn garbage_reply_request(
    _name: *const c_char,
    _payload: *const c_char,
    _timeout_ms: u32,
    out: *mut *mut c_char,
) -> i32 {
    let c = CString::new("bogus").unwrap();
    unsafe { *out = c.into_raw() };
    0
}

#[test]
fn request_non_json_reply_maps_to_unreachable() {
    let _serial = crate::testutil::global_lock();
    let _g = Guard::with(garbage_reply_request);
    let r = request(ANY_NAME, "{\"action\":\"state\"}", Duration::from_secs(1)).unwrap();
    // 状态码 0 但载荷不是 JSON：不是桌宠的拒绝（Err），也不是指令没送到
    // （Timeout）——按链路不可达呈现。监督线程据此转「链路观察」而不判
    // 桌宠崩溃（runtime 测试 `a_garbage_state_reply_is_a_link_loss_not_a_crash`）
    assert!(
        matches!(r, Reply::Unreachable(ref e) if e.contains("应答不是 JSON")),
        "非 JSON 应答应映射 Unreachable，实际 {r:?}"
    );
}

#[test]
fn classify_host_error_by_substring() {
    assert!(matches!(
        classify_host_error("consumer request timeout after 3s"),
        Reply::Timeout
    ));
    assert!(matches!(
        classify_host_error("no active consumer connection"),
        Reply::Unreachable(_)
    ));
    assert!(matches!(
        classify_host_error("consumer link lost while awaiting response"),
        Reply::Unreachable(_)
    ));
    // 投递失败族（帧从未入队）永不映射 Timeout——积压文案自带 timeout 字样
    assert!(matches!(
        classify_host_error(
            "consumer send failed: send queue backlog timeout after 3s (slow/dead client isolation)"
        ),
        Reply::Unreachable(_)
    ));
    assert!(matches!(
        classify_host_error("consumer send failed: send queue stopped"),
        Reply::Unreachable(_)
    ));
    // 中文「超时」不含英文 timeout 字样——不误判（桌面侧超时帧走 -6 才来这）
    assert!(matches!(
        classify_host_error("连接桌宠失败：等待应答超时"),
        Reply::Unreachable(_)
    ));
}

#[test]
fn request_pet_routes_by_registered_name() {
    let _serial = crate::testutil::global_lock();
    SEEN_NAMES.lock().unwrap_or_else(|p| p.into_inner()).clear();
    {
        let _g = Guard::with(name_recording_request);
        let r = request_pet("{\"action\":\"state\"}", Duration::from_secs(1)).unwrap();
        assert!(matches!(r, Reply::Ok(_)));
    }
    let seen = SEEN_NAMES.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(seen.len(), 1, "恰好一次投递");
    assert_eq!(
        seen[0],
        crate::PLUGIN_FILE_STEM,
        "投递路由名必须是注册名——宿主按注册名校验路由"
    );
    assert_eq!(
        seen[0], "plugin_desktoppet",
        "注册名字面量：与 gateway 装配消费方枢纽（pet_hub::PET_PLUGIN_NAME）\
         同一字面量——两侧各有测试钉住，任一侧改动即红（跨 workspace 接缝）"
    );
    assert_ne!(
        seen[0],
        crate::PLUGIN_NAME,
        "裸身份名是工具前缀，不得当路由键（传它宿主回 no consumer hub）"
    );
}

#[test]
fn registered_name_is_plugin_prefixed_identity() {
    // lib.rs 注释声明的关系钉死：注册名 = plugin_<裸身份名>
    assert_eq!(
        crate::PLUGIN_FILE_STEM,
        format!("plugin_{}", crate::PLUGIN_NAME)
    );
}

#[test]
fn timeout_frame_maps_to_reply_timeout() {
    // ok:false + err:"timeout"（桌宠引擎侧挂起形态）经 from_frame → Timeout
    let frame: serde_json::Value = serde_json::from_str(r#"{"ok":false,"err":"timeout"}"#).unwrap();
    assert!(matches!(Reply::from_frame(frame), Reply::Timeout));
    let frame: serde_json::Value =
        serde_json::from_str(r#"{"ok":false,"err":"unknown action"}"#).unwrap();
    assert!(matches!(Reply::from_frame(frame), Reply::Err(_)));
    let frame: serde_json::Value = serde_json::from_str(r#"{"ok":true}"#).unwrap();
    assert!(matches!(Reply::from_frame(frame), Reply::Ok(_)));
}
