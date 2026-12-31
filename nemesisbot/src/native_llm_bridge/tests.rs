//! native_llm_bridge 单测：纯函数（解析/校验/投影/臂序/墙钟/信封）+
//! 账本行形状（DataStore 实库）+ vtable 集成（estop 闸 -5 → 释放 → 校验
//! fail-fast -6 → 摘槽 -4）。模型链全路径（真实 provider 调用）归夹具
//! e2e（P0 验收④）——单测环境无网无模型，不触碰 resolve/create 之外
//! 的任何网络面。

use super::*;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;

#[test]
fn read_forge_judge_model_tolerates_bom_prefixed_config() {
    // BUG-20261221-028 回归锁：BOM 前缀 config.forge.json 的 judge_model
    // 必须被读到（裸读时代 → None → judge lane 静默落 small 链）。
    let dir = tempfile::TempDir::new().unwrap();
    let cfg_dir = dir.path().join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let path = cfg_dir.join("config.forge.json");
    std::fs::write(
        &path,
        format!("\u{feff}{}", r#"{"test":{"judge_model":"judge-alias"}}"#),
    )
    .unwrap();
    let m = read_forge_judge_model(dir.path());
    assert_eq!(
        m.as_deref(),
        Some("judge-alias"),
        "BOM 前缀文件的 judge_model 必须可读"
    );
}

// ---------------------------------------------------------------------------
// 纯函数
// ---------------------------------------------------------------------------

#[test]
fn parse_rejects_bad_json_empty_messages_and_nonpositive_max_tokens() {
    assert!(parse_llm_request("not json").is_err());
    assert!(parse_llm_request(r#"{"messages":[]}"#).is_err());
    assert!(
        parse_llm_request(r#"{"messages":[{"role":"user","content":"x"}],"max_tokens":0}"#)
            .is_err()
    );
    assert!(
        parse_llm_request(r#"{"messages":[{"role":"user","content":"x"}],"max_tokens":-5}"#)
            .is_err()
    );
}

#[test]
fn parse_defaults_lane_and_optional_fields() {
    let r = parse_llm_request(r#"{"messages":[{"role":"user","content":"hi"}]}"#).unwrap();
    assert_eq!(r.lane, "");
    assert_eq!(r.max_tokens, None);
    assert_eq!(r.timeout_ms, None);
}

#[test]
fn project_splits_system_and_rest_buckets() {
    let msgs = [
        PluginLlmMessage {
            role: "system".into(),
            content: "sys-1".into(),
        },
        PluginLlmMessage {
            role: "user".into(),
            content: "u-1".into(),
        },
        PluginLlmMessage {
            role: "SYSTEM".into(),
            content: "sys-2".into(),
        },
        PluginLlmMessage {
            role: "assistant".into(),
            content: "a-1".into(),
        },
    ];
    let (sys, user) = project_messages(&msgs);
    assert_eq!(sys, "sys-1\n\nsys-2");
    assert_eq!(user, "u-1\n\na-1");
}

#[test]
fn lane_arms_judge_chain_prefers_forge_then_small_then_default() {
    let arms = lane_arms("judge", Some(" small-alias "), Some(" forge-judge ")).unwrap();
    assert_eq!(arms, vec!["forge-judge", "small-alias", ""]);
}

#[test]
fn lane_arms_judge_ignores_placeholder_and_missing_values() {
    // judge_model="small_model" 是占位哨兵（forge resolve_judge_caller 同语义），
    // 不当首臂；两者皆缺 = 只有主模型臂。
    let arms = lane_arms("", None, Some("small_model")).unwrap();
    assert_eq!(arms, vec![""]);
    let arms = lane_arms("judge", Some("  "), None).unwrap();
    assert_eq!(arms, vec![""]);
}

#[test]
fn lane_arms_small_chain_skips_forge() {
    let arms = lane_arms("small", Some("sm"), Some("forge-judge")).unwrap();
    assert_eq!(arms, vec!["sm", ""]);
    assert!(lane_arms("small", None, Some("forge-judge")).unwrap() == vec![""]);
}

#[test]
fn lane_arms_unknown_lane_is_loud_error() {
    let e = lane_arms("bogus", None, None).unwrap_err();
    assert!(e.contains("bogus"));
    assert!(e.contains("judge"));
}

#[test]
fn call_timeout_defaults_and_clamps() {
    assert_eq!(call_timeout(None), DEFAULT_TIMEOUT);
    assert_eq!(call_timeout(Some(0)), DEFAULT_TIMEOUT);
    assert_eq!(call_timeout(Some(5_000)), Duration::from_secs(5));
    // 超硬上限钳到帽（provider 单请求 600s 口径），不拒。
    assert_eq!(call_timeout(Some(10_000_000)), MAX_TIMEOUT);
}

#[test]
fn success_envelope_usage_optional() {
    let usage = nemesis_providers::types::UsageInfo {
        prompt_tokens: 11,
        completion_tokens: 7,
        total_tokens: 18,
        cached_tokens: None,
        cache_creation_tokens: None,
        cache_read_tokens: None,
        reasoning_tokens: None,
    };
    let with = success_envelope("done", "testai-1.1", Some(&usage));
    let v: serde_json::Value = serde_json::from_str(&with).unwrap();
    assert_eq!(v["content"], "done");
    assert_eq!(v["model"], "testai-1.1");
    assert_eq!(v["usage"]["input_tokens"], 11);
    assert_eq!(v["usage"]["output_tokens"], 7);

    let without = success_envelope("done", "testai-1.1", None);
    let v: serde_json::Value = serde_json::from_str(&without).unwrap();
    assert!(v.get("usage").is_none());
}

// ---------------------------------------------------------------------------
// 账本行形状（DataStore 实库：键形态 + estimated 注记 + 成功专用）
// ---------------------------------------------------------------------------

#[test]
fn ledger_row_session_key_shape_and_estimated_note() {
    let dir = tempfile::TempDir::new().unwrap();
    let ds = Arc::new(nemesis_data::DataStore::open(&dir.path().join("usage.db")).unwrap());
    let usage = nemesis_providers::types::UsageInfo {
        prompt_tokens: 100,
        completion_tokens: 40,
        total_tokens: 140,
        cached_tokens: None,
        cache_creation_tokens: None,
        cache_read_tokens: None,
        reasoning_tokens: None,
    };
    // 实测 usage 行 + 无 usage 行（estimated 注记）各一条。
    write_plugin_llm_ledger(
        Some(&ds),
        "fixture",
        "testai-1.1",
        Some(&usage),
        "hello world",
        Duration::from_millis(12),
    );
    write_plugin_llm_ledger(
        Some(&ds),
        "fixture",
        "testai-1.1",
        None,
        "abcd",
        Duration::from_millis(8),
    );

    // 键形态裁决 d：session_key = plugin:<名>/llm，精确匹配聚合并账。
    let agg = ds.aggregate_session_usage("plugin:fixture/llm").unwrap();
    assert_eq!(agg.requests, 2);
    assert_eq!(agg.input_tokens, 100); // estimated 行 input/output 全 0
    assert_eq!(agg.output_tokens, 40);

    let now = chrono::Local::now().timestamp();
    let filter = nemesis_data::LogFilter {
        model: None,
        status: None,
        session_key: None,
    };
    let (rows, _) = ds.query_logs(0, now + 60, 1, 100, &filter).unwrap();
    assert_eq!(rows.len(), 2);
    let estimated = rows.iter().find(|r| r.error_message.is_some()).unwrap();
    assert_eq!(estimated.provider_type, "plugin_llm");
    assert_eq!(estimated.session_key, "plugin:fixture/llm");
    assert!(
        estimated
            .error_message
            .as_deref()
            .unwrap()
            .contains("[estimated]")
    );
    assert_eq!(estimated.total_cost_usd, 0.0);
    let measured = rows.iter().find(|r| r.error_message.is_none()).unwrap();
    assert_eq!(measured.provider_type, "plugin_llm");
    assert_eq!(measured.input_tokens, 100);
    assert_eq!(measured.output_tokens, 40);

    // 裁决 d 语义面：键只归本插件——别的名字查不到。
    let agg = ds.aggregate_session_usage("plugin:other/llm").unwrap();
    assert_eq!(agg.requests, 0);
}

// ---------------------------------------------------------------------------
// vtable 集成（真实 FFI 面：闸 → 校验 → 摘槽；零网络）
// ---------------------------------------------------------------------------

/// 经真实 `HostServices` vtable 调一次 `llm_complete`，返回 (码, 信封体)。
fn vtable_call(v: &nemesis_plugin::HostServices, req: &str) -> (i32, Option<String>) {
    let req_c = CString::new(req).unwrap();
    let name_c = CString::new("fixture").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();
    let code = (v.llm_complete.unwrap())(req_c.as_ptr(), name_c.as_ptr(), &mut out);
    let body = if out.is_null() {
        None
    } else {
        let s = unsafe { CStr::from_ptr(out) }
            .to_string_lossy()
            .into_owned();
        (v.free_string.unwrap())(out);
        Some(s)
    };
    (code, body)
}

#[tokio::test]
async fn vtable_estop_gate_then_validation_then_unwired() {
    // 全局槽互斥（装/换/摘同一对静态槽——夹具 e2e 同锁串行）。
    let _serial = LLM_SLOT_TEST_LOCK.lock();
    let home = tempfile::TempDir::new().unwrap();
    let ws = tempfile::TempDir::new().unwrap();
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    install(home.path(), ws.path(), estop.clone(), None);

    let vtable = nemesis_plugin::build_host_services(ws.path());

    // 触发急停 → 闸命中 -5（机器可读冻结码；调用器与解析均不被触达）。
    estop.trigger();
    let (code, body) = vtable_call(
        &vtable,
        r#"{"messages":[{"role":"user","content":"x"}],"max_tokens":16}"#,
    );
    assert_eq!(code, -5, "急停冻结必须 -5，实际 {code} body={body:?}");
    assert!(body.as_deref().unwrap_or_default().contains("estop"));

    // 释放 → 闸开；空 messages 校验在臂解析前 fail fast（无网络无模型）。
    estop.release();
    let (code, body) = vtable_call(&vtable, r#"{"messages":[]}"#);
    assert_eq!(code, -6);
    assert!(body.as_deref().unwrap_or_default().contains("messages"));

    // 摘槽（测试收尾——全局槽不泄漏给同二进制其他测试）→ 未接线 -4。
    nemesis_plugin::set_llm_complete_invoker(None);
    nemesis_plugin::set_llm_estop_gate(None);
    let (code, body) = vtable_call(&vtable, r#"{"messages":[{"role":"user","content":"x"}]}"#);
    assert_eq!(code, -4);
    assert!(body.is_none(), "未接线无细节可给，信封应留空");
}

// ---------------------------------------------------------------------------
// 并发守卫（信号量：上限拦截 + RAII 归还 + 等待超时结构化错误）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn concurrency_guard_caps_inflight_and_releases_on_drop() {
    let sem = Arc::new(tokio::sync::Semaphore::new(2));
    let p1 = acquire_concurrency_permit(&sem, 2, Duration::from_secs(1))
        .await
        .expect("槽 1 应立得");
    let p2 = acquire_concurrency_permit(&sem, 2, Duration::from_secs(1))
        .await
        .expect("槽 2 应立得");
    assert_eq!(sem.available_permits(), 0);

    // 满员时第 3 个带短超时诚实失败（含上限数字与超时语义）。
    let err = acquire_concurrency_permit(&sem, 2, Duration::from_millis(40))
        .await
        .expect_err("满员等待超窗应返回结构化超时错误");
    assert!(err.contains("并发已达上限（2）"), "实际错误: {err}");
    assert!(err.contains("超时"), "实际错误: {err}");

    // 释放一个许可后，新调用立即拿到并恢复计数。
    drop(p1);
    assert_eq!(sem.available_permits(), 1);
    let p3 = acquire_concurrency_permit(&sem, 2, Duration::from_secs(1))
        .await
        .expect("释放后应立得");
    drop(p2);
    drop(p3);
    assert_eq!(sem.available_permits(), 2);
}

#[tokio::test]
async fn concurrency_guard_unblocks_waiter_when_permit_released() {
    let sem = Arc::new(tokio::sync::Semaphore::new(1));
    let held = acquire_concurrency_permit(&sem, 1, Duration::from_secs(1))
        .await
        .unwrap();

    let sem_waiter = Arc::clone(&sem);
    let waiter = tokio::spawn(async move {
        let p = acquire_concurrency_permit(&sem_waiter, 1, Duration::from_secs(2))
            .await
            .expect("前任释放后排队调用应成功拿槽");
        drop(p);
    });

    // 短暂让出确保 waiter 已进入等待态，再释放前任。
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!waiter.is_finished(), "前任未释放前 waiter 不应提前越闸");
    drop(held);

    waiter.await.expect("waiter 任务应正常结束");
    assert_eq!(sem.available_permits(), 1);
}
