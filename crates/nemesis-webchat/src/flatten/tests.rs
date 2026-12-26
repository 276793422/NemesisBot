//! flatten 拍平纯函数测试（独立文件；生产文件只留 `#[cfg(test)] mod tests;`）。

use crate::flatten::{FlatMessage, content_to_text, flatten_messages};

fn msg(role: &str, text: &str) -> FlatMessage {
    FlatMessage {
        role: role.to_string(),
        text: text.to_string(),
    }
}

// ---------------------------------------------------------------------
// 规则面
// ---------------------------------------------------------------------

#[test]
fn empty_messages_is_error() {
    let err = flatten_messages(&[], 1000).unwrap_err();
    assert!(err.reason.contains("messages 为空"));
}

#[test]
fn single_user_fast_path_verbatim() {
    let out = flatten_messages(&[msg("user", "  你好  ")], 1000).unwrap();
    assert_eq!(out, "你好");
}

#[test]
fn single_user_empty_is_error() {
    let err = flatten_messages(&[msg("user", "   ")], 1000).unwrap_err();
    assert_eq!(err.reason, "user 消息为空");
}

#[test]
fn system_goes_first_in_block() {
    let out = flatten_messages(&[msg("system", "be terse"), msg("user", "hi")], 1000).unwrap();
    assert!(out.starts_with("<system>\nbe terse\n</system>\n\n"));
    assert!(out.contains("User: hi"));
}

#[test]
fn multi_turn_dialogue_has_header_and_pairs() {
    let out = flatten_messages(
        &[msg("user", "q1"), msg("assistant", "a1"), msg("user", "q2")],
        10_000,
    )
    .unwrap();
    assert!(out.contains("以下是此前的对话记录"));
    assert!(out.contains("User: q1"));
    assert!(out.contains("Assistant: a1"));
    assert!(out.ends_with("User: q2"));
}

#[test]
fn multiple_systems_merged() {
    let out = flatten_messages(
        &[msg("system", "s1"), msg("system", "s2"), msg("user", "hi")],
        10_000,
    )
    .unwrap();
    assert!(out.contains("s1\n\ns2"));
}

#[test]
fn unknown_role_rendered_as_user_with_note() {
    let out = flatten_messages(&[msg("tool", "result data"), msg("user", "go")], 10_000).unwrap();
    assert!(out.contains("[role:tool] User: result data"));
}

// ---------------------------------------------------------------------
// 超限
// ---------------------------------------------------------------------

#[test]
fn overflow_is_honest_error_not_truncation() {
    let long = "x".repeat(500);
    let err = flatten_messages(&[msg("user", &long)], 100).unwrap_err();
    assert!(err.reason.contains("超过站点输入上限 100"));
    assert!(err.reason.contains("501") || err.reason.contains("500"));
}

#[test]
fn exactly_at_limit_passes() {
    let text = "x".repeat(100);
    assert_eq!(flatten_messages(&[msg("user", &text)], 100).unwrap(), text);
}

// ---------------------------------------------------------------------
// content_to_text
// ---------------------------------------------------------------------

#[test]
fn content_string_passthrough() {
    assert_eq!(content_to_text(&serde_json::json!("hello")), "hello");
}

#[test]
fn content_parts_join_text_and_note_images() {
    let v = serde_json::json!([
        {"type": "text", "text": "a"},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,x"}},
        {"type": "text", "text": "b"},
    ]);
    let out = content_to_text(&v);
    assert!(out.contains("a\n"));
    assert!(out.contains("\n[图片已忽略：webchat 通道不支持图像输入]"));
    assert!(out.ends_with("b"));
    assert!(!out.contains("data:image"));
}

#[test]
fn content_null_is_empty() {
    assert_eq!(content_to_text(&serde_json::Value::Null), "");
}

/// BUG-20261226-036：未知类型段 / 缺 type 段 / 文本段缺 text 字段一律注记
/// 可见，不静默丢（载荷本体不得进入 prompt）。
#[test]
fn content_unknown_or_malformed_parts_annotated_not_silent() {
    let v = serde_json::json!([
        {"type": "audio", "audio": {"data": "XXPAYLOADXX"}},
        {"type": "text", "text": "keep"},
        {"no_type": true},
        {"type": "text"},
    ]);
    let out = content_to_text(&v);
    assert!(out.contains("[未支持的内容段 audio 已忽略"), "{out}");
    assert!(out.contains("[内容段缺 type 字段已忽略]"), "{out}");
    assert!(out.contains("[文本段缺 text 字段已忽略]"), "{out}");
    assert!(out.contains("keep"));
    assert!(!out.contains("XXPAYLOADXX"), "载荷不得进入 prompt: {out}");
}
