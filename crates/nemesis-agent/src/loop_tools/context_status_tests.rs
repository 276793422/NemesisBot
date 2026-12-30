// session_context_status 工具（B77）测试——注册门控（槽 Some 才注册）/
// 槽未接线诚实报错 / 闭包读数回灌与 session_key 透传 / 只读平行安全面 /
// schema 形态（零参数）。

use super::*;
use crate::context::RequestContext;
use std::sync::Mutex;

fn ctx_with_session(session_key: &str) -> RequestContext {
    RequestContext::new("web", "chat1", "user1", session_key)
}

fn empty_status_slot() -> Arc<std::sync::OnceLock<ContextStatusFn>> {
    Arc::new(std::sync::OnceLock::new())
}

// ---------------------------------------------------------------------------
// 注册门控（条件注册家族纪律：槽缺席=工具缺席）
// ---------------------------------------------------------------------------

#[test]
fn registration_absent_without_slot() {
    let config = SharedToolConfig::default();
    let tools = register_shared_tools(&config);
    assert!(
        !tools.contains_key("session_context_status"),
        "槽缺席（Default 全 None）= 工具不注册"
    );
}

#[test]
fn registration_present_with_slot() {
    let mut config = SharedToolConfig::default();
    config.context_status_slot = Some(empty_status_slot());
    let tools = register_shared_tools(&config);
    assert!(
        tools.contains_key("session_context_status"),
        "槽 Some = 工具注册（闭包由 factory 延迟注入）"
    );
}

// ---------------------------------------------------------------------------
// execute 形态
// ---------------------------------------------------------------------------

/// 槽接线但闭包未填（loop 重建窗口 / factory 漏注）= 诚实报错，不 panic
/// 不静默空串。
#[tokio::test]
async fn execute_unwired_slot_errors_honestly() {
    let tool = ContextStatusTool::new(empty_status_slot());
    let err = tool
        .execute("{}", &ctx_with_session("sess-1"))
        .await
        .expect_err("未注闭包必须 Err");
    assert!(err.contains("not available"), "报错文案要可诊断：{err}");
}

/// 闭包已注入：回灌闭包产出的 JSON 文本；session_key 原样透传给闭包
/// （取数单一真相源在 loop 侧，工具只做搬运）。
#[tokio::test]
async fn execute_returns_closure_json_and_passes_session_key() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_for_closure = Arc::clone(&seen);
    let slot = empty_status_slot();
    slot.get_or_init(|| {
        Arc::new(move |session_key: &str| {
            seen_for_closure
                .lock()
                .unwrap()
                .push(session_key.to_string());
            serde_json::json!({
                "session_key": session_key,
                "used_tokens": 1234,
                "window_tokens": 200000,
                "compressed": false,
            })
        })
    });
    let tool = ContextStatusTool::new(slot);

    let out = tool
        .execute("{}", &ctx_with_session("agent:main:session:t1"))
        .await
        .expect("已接线必须 Ok");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("回灌必须是合法 JSON 文本");
    assert_eq!(parsed["session_key"], "agent:main:session:t1");
    assert_eq!(parsed["used_tokens"], 1234);
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["agent:main:session:t1".to_string()]
    );
}

/// 空 session_key（基线桶）同样原样透传——语义由 loop 方法自决。
#[tokio::test]
async fn execute_empty_session_key_passthrough() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_for_closure = Arc::clone(&seen);
    let slot = empty_status_slot();
    slot.get_or_init(|| {
        Arc::new(move |session_key: &str| {
            seen_for_closure
                .lock()
                .unwrap()
                .push(session_key.to_string());
            serde_json::json!({"ok": true})
        })
    });
    let tool = ContextStatusTool::new(slot);
    let out = tool
        .execute("{}", &ctx_with_session(""))
        .await
        .expect("空键透传必须 Ok");
    assert!(out.contains("\"ok\""));
    assert_eq!(*seen.lock().unwrap(), vec![String::new()]);
}

// ---------------------------------------------------------------------------
// 面形态契约
// ---------------------------------------------------------------------------

#[test]
fn read_only_and_parallel_safe_and_schema_shape() {
    let tool = ContextStatusTool::new(empty_status_slot());
    assert!(
        tool.is_read_only(),
        "纯进程内读必须声明只读（连带平行安全）"
    );
    assert!(
        tool.is_parallel_safe(),
        "is_parallel_safe 默认=is_read_only，不得覆写放大"
    );
    assert!(
        tool.min_tier().is_none(),
        "内置工具走 tier_allowed_tools 白名单"
    );
    let params = tool.parameters();
    assert_eq!(params["type"], "object");
    assert!(
        params["properties"]
            .as_object()
            .is_some_and(|o| o.is_empty()),
        "零参数工具：properties 必须是空对象"
    );
    assert!(tool.preview("{}").is_none(), "只读工具 preview=None");
}
