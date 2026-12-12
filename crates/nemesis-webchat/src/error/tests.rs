//! 错误面测试（独立文件；生产文件只留 `#[cfg(test)] mod tests;`）。

use crate::error::{ErrorKind, WebChatError};

// ---------------------------------------------------------------------
// 状态码 / type 惯例映射（lane 消费语义锚点，漂移即破坏 failover 行为）
// ---------------------------------------------------------------------

#[test]
fn kind_status_and_type_slug_matrix() {
    let cases = [
        (ErrorKind::BadRequest, 400u16, "invalid_request_error"),
        (ErrorKind::ActionRequired, 403, "permission_error"),
        (ErrorKind::Upstream, 502, "upstream_error"),
        (ErrorKind::Busy, 503, "service_unavailable"),
        (ErrorKind::HandlerTimeout, 504, "timeout_error"),
        (ErrorKind::Internal, 500, "api_error"),
        (ErrorKind::Cancelled, 499, "cancelled"),
    ];
    for (kind, status, slug) in cases {
        assert_eq!(kind.status(), status);
        assert_eq!(kind.type_slug(), slug);
    }
}

// ---------------------------------------------------------------------
// 构造器 ↔ 类别
// ---------------------------------------------------------------------

#[test]
fn ctors_map_to_expected_kinds() {
    assert_eq!(WebChatError::bad_request("a").kind, ErrorKind::BadRequest);
    assert_eq!(
        WebChatError::action_required("a").kind,
        ErrorKind::ActionRequired
    );
    assert_eq!(WebChatError::upstream("a").kind, ErrorKind::Upstream);
    assert_eq!(WebChatError::busy("a").kind, ErrorKind::Busy);
    assert_eq!(
        WebChatError::handler_timeout("a").kind,
        ErrorKind::HandlerTimeout
    );
    assert_eq!(WebChatError::internal("a").kind, ErrorKind::Internal);
    assert_eq!(WebChatError::cancelled().kind, ErrorKind::Cancelled);
}

#[test]
fn openai_body_shape() {
    let e = WebChatError::action_required("需要人工登录");
    let v = e.openai_body();
    assert_eq!(v["error"]["message"], "需要人工登录");
    assert_eq!(v["error"]["type"], "permission_error");
    assert_eq!(v["error"]["code"], 403);
}

#[test]
fn upstream_message_has_no_synthetic_prefix() {
    // 上游消息原样透传（历史版本曾加 "site error: " 前缀——已废；lane 与
    // 用户看到的应是站点真实失败原因）。
    let e = WebChatError::upstream("导航失败");
    assert_eq!(e.message, "导航失败");
    assert_eq!(e.openai_body()["error"]["message"], "导航失败");
}

#[test]
fn display_carries_status_type_and_message() {
    let e = WebChatError::handler_timeout("等待超预算");
    let s = e.to_string();
    assert!(s.starts_with("[504 timeout_error]"), "实际：{s}");
    assert!(s.ends_with("等待超预算"));
}

#[test]
fn cancelled_message_mentions_disconnection() {
    let e = WebChatError::cancelled();
    assert!(e.message.contains("取消"));
}
