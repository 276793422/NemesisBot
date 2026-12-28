//! SEC-002 Debug 脱敏回归断言（BUG-20261228-100：BUG-20261207-034 挂账
//! 「api_key 观察链族」追单）。
//!
//! 断言口径与 channels 域 debug_redact_tests 同族：明文凭据不在场 +
//! `<redacted>` 在场 + plain 字段诊断价值保留。五结构覆盖：
//! request_logger 三结构 + request_logger_observer 一结构 +
//! loop_executor::ObserverEvent 枚举。

use crate::loop_executor::ObserverEvent;
use crate::request_logger::{FallbackAttemptInfo, LLMRequestInfo, ProviderMetadata};
use crate::request_logger_observer::LLMRequestEventData;

const SECRET: &str = "sk-live-abc123SECRET";

#[test]
fn provider_metadata_debug_redacts_api_key() {
    let m = ProviderMetadata {
        name: "zhipu".into(),
        api_key: SECRET.into(),
        api_base: "https://open.bigmodel.cn".into(),
    };
    let s = format!("{m:?}");
    assert!(!s.contains(SECRET), "明文 api_key 泄漏进 Debug 面: {s}");
    assert!(s.contains("<redacted>"));
    // plain 字段诊断价值保留
    assert!(s.contains("zhipu"));
    assert!(s.contains("https://open.bigmodel.cn"));
}

#[test]
fn provider_metadata_debug_empty_key_marker() {
    let m = ProviderMetadata {
        name: "zhipu".into(),
        api_key: String::new(),
        api_base: String::new(),
    };
    let s = format!("{m:?}");
    assert!(s.contains("<empty>"), "空值形态应为 <empty>: {s}");
    assert!(!s.contains("<redacted>"));
}

#[test]
fn llm_request_info_debug_redacts_api_key_headers_config() {
    let mut info = LLMRequestInfo::default();
    info.model = "glm-4.7".into();
    info.api_key = SECRET.into();
    info.http_headers = vec![("authorization".into(), format!("Bearer {SECRET}"))];
    info.config = [("api_key".to_string(), SECRET.to_string())]
        .into_iter()
        .collect();
    let s = format!("{info:?}");
    assert!(
        !s.contains(SECRET),
        "明文凭据经 api_key/headers/config 泄漏: {s}"
    );
    assert!(s.contains("<redacted>"), "api_key 形态缺失: {s}");
    assert!(
        s.contains("<redacted 1 headers>"),
        "非空 headers 整体脱敏缺失: {s}"
    );
    assert!(
        s.contains("<redacted 1 entries>"),
        "非空 config 整体脱敏缺失: {s}"
    );
    // plain 字段诊断价值保留
    assert!(s.contains("glm-4.7"));
    assert!(s.contains("messages_count"));
}

#[test]
fn llm_request_info_debug_empty_collections_stay_plain() {
    let info = LLMRequestInfo::default();
    let s = format!("{info:?}");
    assert!(s.contains("<empty>"));
    // 空集合保持原容器形态（无引号包装，不伪装成已脱敏的假象）
    assert!(s.contains("http_headers: []"), "空 headers 应原样 []: {s}");
    assert!(s.contains("config: {}"), "空 config 应原样 {{}}: {s}");
}

#[test]
fn fallback_attempt_info_debug_redacts_api_key() {
    let f = FallbackAttemptInfo {
        provider: "zhipu".into(),
        model: "glm-4.7".into(),
        api_key: SECRET.into(),
        api_base: "https://open.bigmodel.cn".into(),
        error: "timeout".into(),
        duration_ms: 1200,
    };
    let s = format!("{f:?}");
    assert!(!s.contains(SECRET), "明文 api_key 泄漏进 Debug 面: {s}");
    assert!(s.contains("<redacted>"));
    assert!(s.contains("timeout"));
}

#[test]
fn llm_request_event_data_debug_redacts_api_key() {
    let d = LLMRequestEventData {
        round: 3,
        model: "glm-4.7".into(),
        provider_name: "zhipu".into(),
        api_key: SECRET.into(),
        api_base: "https://open.bigmodel.cn".into(),
        messages_count: 2,
        tools_count: 1,
        messages: Vec::new(),
        tools: Vec::new(),
    };
    let s = format!("{d:?}");
    assert!(!s.contains(SECRET), "明文 api_key 泄漏进 Debug 面: {s}");
    assert!(s.contains("<redacted>"));
    assert!(s.contains("glm-4.7"));
}

#[test]
fn observer_event_llm_request_debug_redacts_api_key() {
    let ev = ObserverEvent::LlmRequest {
        trace_id: "t-1".into(),
        round: 1,
        model: "glm-4.7".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        messages_count: 0,
        tools_count: 0,
        provider_name: "zhipu".into(),
        api_key: SECRET.into(),
        api_base: "https://open.bigmodel.cn".into(),
    };
    let s = format!("{ev:?}");
    assert!(!s.contains(SECRET), "明文 api_key 泄漏进 Debug 面: {s}");
    assert!(s.contains("<redacted>"));
    // 其余字段原样（与 derive(Debug) 形态一致的诊断价值）
    assert!(s.contains("LlmRequest"));
    assert!(s.contains("t-1"));
}

#[test]
fn observer_event_other_variants_debug_unchanged() {
    let ev = ObserverEvent::ConversationStart {
        trace_id: "t-2".into(),
        session_key: "sess".into(),
        channel: "web".into(),
        chat_id: "c-1".into(),
        sender_id: "u-1".into(),
        content: "hello".into(),
    };
    let s = format!("{ev:?}");
    // 非 LlmRequest 变体无凭据面字段，Debug 形态与 derive 语义等价
    assert!(s.contains("ConversationStart"));
    assert!(s.contains("hello"));
    let tc = ObserverEvent::ToolCall {
        trace_id: "t-3".into(),
        tool_name: "exec".into(),
        success: true,
        duration_ms: 5,
        round: 1,
        arguments: "{}".into(),
        result: "ok".into(),
    };
    let s2 = format!("{tc:?}");
    assert!(s2.contains("ToolCall"));
    assert!(s2.contains("ok"));
}
