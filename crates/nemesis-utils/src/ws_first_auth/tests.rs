//! WS 首帧认证协议核心（S26）回归：auth 帧解析 + 态机三态。

use crate::ws_first_auth::{AUTH_MAX_FAILURES, AuthGate, AuthVerdict, parse_auth_frame};

#[test]
fn parse_accepts_dashboard_shape() {
    let f = parse_auth_frame(r#"{"type":"auth","token":"t-123"}"#).expect("合法 dashboard auth 帧");
    assert_eq!(f.token.as_deref(), Some("t-123"));
    assert!(f.workflow_chat.is_none());
    assert!(f.pwd.is_none());
}

#[test]
fn parse_accepts_workflow_chat_shape() {
    let f = parse_auth_frame(r#"{"type":"auth","workflow_chat":"1","pwd":"p"}"#)
        .expect("合法 workflow-chat auth 帧");
    assert_eq!(f.workflow_chat.as_deref(), Some("1"));
    assert_eq!(f.pwd.as_deref(), Some("p"));
}

#[test]
fn parse_accepts_consumer_role_shape() {
    // 消费方形态（统一通道反连）：role 声明 + 消费方 token。
    let f = parse_auth_frame(r#"{"type":"auth","role":"desktoppet","token":"one-shot"}"#)
        .expect("合法 consumer role auth 帧");
    assert_eq!(f.role.as_deref(), Some("desktoppet"));
    assert_eq!(f.token.as_deref(), Some("one-shot"));
    assert!(f.workflow_chat.is_none());
    assert!(f.pwd.is_none());
}

#[test]
fn parse_role_absent_defaults_to_none_dashboard_semantics() {
    // role 缺省 = dashboard 既有语义（旧客户端零迁移）。
    let f = parse_auth_frame(r#"{"type":"auth","token":"t-123"}"#).expect("dashboard 帧");
    assert!(f.role.is_none());
    // role 显式空串也合法载荷（裁决由 nemesis-web 臂过滤空串）。
    let f = parse_auth_frame(r#"{"type":"auth","role":""}"#).expect("空 role 合法载荷");
    assert_eq!(f.role.as_deref(), Some(""));
}

#[test]
fn parse_accepts_bootstrap_shape_all_fields_absent() {
    // 引导态：客户端发 `{"type":"auth"}`（token 缺省）——合法（服务端
    // 引导凭据态下空 token 放行）。
    let f = parse_auth_frame(r#"{"type":"auth"}"#).expect("引导态 auth 帧");
    assert!(f.token.is_none());
}

#[test]
fn parse_accepts_unknown_extra_fields_stripped() {
    // 未知字段忽略（对齐 args_validator 宽容口径）。
    let f = parse_auth_frame(r#"{"type":"auth","token":"t","extra":42}"#).expect("带未知字段");
    assert_eq!(f.token.as_deref(), Some("t"));
}

#[test]
fn parse_rejects_non_auth_type() {
    assert!(parse_auth_frame(r#"{"type":"message","module":"chat"}"#).is_none());
}

#[test]
fn parse_rejects_malformed_json_and_bare_text() {
    assert!(parse_auth_frame("not json at all").is_none());
    assert!(parse_auth_frame(r#"{"type":123}"#).is_none());
}

#[test]
fn gate_accepts_first_valid_offer() {
    let mut gate = AuthGate::new();
    assert!(matches!(gate.offer(true), AuthVerdict::Accepted));
}

#[test]
fn gate_pends_then_rejects_after_max_failures() {
    let mut gate = AuthGate::new();
    for _ in 0..AUTH_MAX_FAILURES - 1 {
        assert!(
            matches!(gate.offer(false), AuthVerdict::Pending),
            "未耗尽次数前应 Pending（客户端可重试）"
        );
    }
    assert!(
        matches!(gate.offer(false), AuthVerdict::Rejected),
        "第 {AUTH_MAX_FAILURES} 次失败必须 Rejected（断开）"
    );
}

#[test]
fn gate_success_after_failure_accepts_immediately() {
    // 失败后紧接着成功 = Accepted（成功臂不需要重置语义——连接即刻
    // 进入业务会话，gate 生命周期结束）。
    let mut gate = AuthGate::new();
    assert!(matches!(gate.offer(false), AuthVerdict::Pending));
    assert!(matches!(gate.offer(true), AuthVerdict::Accepted));
}
