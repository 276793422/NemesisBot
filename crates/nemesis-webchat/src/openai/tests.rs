//! OpenAI 兼容面合成测试（独立文件；生产文件只留 `#[cfg(test)] mod tests;`）。

use crate::error::WebChatError;
use crate::openai::{
    ChatCompletionRequest, INTERRUPT_NOTE, REWRITE_NOTE, chunk_payload, completion_response,
    content_chunk_payload, finish_chunk_payload, model_id, normalize_model, role_chunk_payload,
    split_model_id, stream_error_payload, variant_of_model,
};

fn parse(s: &str) -> serde_json::Value {
    serde_json::from_str(s).expect("裸载荷必须是合法 JSON")
}

// ---------------------------------------------------------------------
// 模型名解析
// ---------------------------------------------------------------------

#[test]
fn variant_of_model_strips_prefix_and_trims() {
    assert_eq!(variant_of_model("webchat/deepseek-chat"), "deepseek-chat");
    assert_eq!(variant_of_model("webchat/deepseek"), "deepseek");
    assert_eq!(variant_of_model("deepseek-chat"), "deepseek-chat");
    assert_eq!(variant_of_model(" webchat/deepseek "), "deepseek");
    assert_eq!(variant_of_model(" deepseek "), "deepseek");
    assert_eq!(variant_of_model(""), "");
}

#[test]
fn normalize_model_produces_canonical_route_key() {
    assert_eq!(normalize_model("deepseek-chat"), "webchat/deepseek-chat");
    assert_eq!(
        normalize_model("webchat/deepseek-chat"),
        "webchat/deepseek-chat"
    );
    assert_eq!(normalize_model(" deepseek "), "webchat/deepseek");
}

#[test]
fn model_id_roundtrip_with_split() {
    assert_eq!(model_id("deepseek", "chat"), "webchat/deepseek-chat");
    // 首个 '-' 后全部归变体（变体可含连字符，site id 由 slug 校验保证不含）。
    assert_eq!(
        split_model_id("webchat/deepseek-chat"),
        Some(("deepseek".into(), "chat".into()))
    );
    assert_eq!(
        split_model_id("webchat/deepseek-reasoner-x"),
        Some(("deepseek".into(), "reasoner-x".into()))
    );
    assert_eq!(split_model_id("other/deepseek-chat"), None);
    assert_eq!(split_model_id("webchat/nodash"), None);
}

// ---------------------------------------------------------------------
// 请求解析
// ---------------------------------------------------------------------

#[test]
fn request_parses_with_extra_params_ignored() {
    let req: ChatCompletionRequest = serde_json::from_value(serde_json::json!({
        "model": "webchat/deepseek-chat",
        "messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": "hi"},
        ],
        "stream": true,
        "temperature": 0.7,
        "max_tokens": 1024,
    }))
    .expect("extra 字段收下忽略");
    assert!(req.stream);
    assert_eq!(req.messages.len(), 2);
    let flat = req.to_flat();
    assert_eq!(flat[0].role, "system");
    assert_eq!(flat[1].text, "hi");
}

#[test]
fn request_defaults_stream_false() {
    let req: ChatCompletionRequest = serde_json::from_value(serde_json::json!({
        "model": "webchat/deepseek",
        "messages": [{"role": "user", "content": "q"}],
    }))
    .unwrap();
    assert!(!req.stream);
}

// ---------------------------------------------------------------------
// 响应体
// ---------------------------------------------------------------------

#[test]
fn completion_response_shape_no_usage() {
    let v = completion_response("webchat/deepseek-chat", "答案", false);
    assert_eq!(v["object"], "chat.completion");
    assert_eq!(v["model"], "webchat/deepseek-chat");
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    assert_eq!(v["choices"][0]["message"]["content"], "答案");
    assert!(v.get("usage").is_none(), "无 usage（诚实缺省）");
    let id = v["id"].as_str().unwrap();
    assert!(id.starts_with("chatcmpl-webchat-"));
}

#[test]
fn completion_response_interrupted_uses_note_not_length() {
    let v = completion_response("m", "部分输出", true);
    let text = v["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(text, format!("部分输出{INTERRUPT_NOTE}"));
    // finish_reason 恒 stop：length 会触发 loop 侧续写（每轮续写都开新
    // 网页会话烧配额），中断语义走注记不走 finish_reason。
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
}

// ---------------------------------------------------------------------
// chunk 裸载荷
// ---------------------------------------------------------------------

#[test]
fn chunk_payload_is_bare_json_not_sse_frame() {
    let s = chunk_payload(
        "m",
        serde_json::json!({"content": "x"}),
        serde_json::Value::Null,
    );
    let v = parse(&s);
    assert_eq!(v["object"], "chat.completion.chunk");
    assert_eq!(v["choices"][0]["delta"]["content"], "x");
    assert!(v["choices"][0]["finish_reason"].is_null());
    // 不带 data: 前缀、不带尾随换行（帧封装归 gateway 单点）。
    assert!(!s.starts_with("data:"));
    assert!(!s.ends_with('\n'));
}

#[test]
fn role_and_content_and_finish_payloads() {
    let role = parse(&role_chunk_payload("m"));
    assert_eq!(role["choices"][0]["delta"]["role"], "assistant");
    assert_eq!(role["choices"][0]["delta"]["content"], "");

    let content = parse(&content_chunk_payload("m", "delta文本"));
    assert_eq!(content["choices"][0]["delta"]["content"], "delta文本");
    assert!(content["choices"][0]["finish_reason"].is_null());

    let fin = parse(&finish_chunk_payload("m", false));
    assert_eq!(fin["choices"][0]["finish_reason"], "stop");
    assert_eq!(fin["choices"][0]["delta"]["content"], "");

    let fin_int = parse(&finish_chunk_payload("m", true));
    assert_eq!(fin_int["choices"][0]["delta"]["content"], INTERRUPT_NOTE);
    assert_eq!(fin_int["choices"][0]["finish_reason"], "stop");
}

#[test]
fn stream_error_payload_is_openai_error_body() {
    let e = WebChatError::action_required("需要人工登录");
    let v = parse(&stream_error_payload(&e));
    assert_eq!(v["error"]["type"], "permission_error");
    assert_eq!(v["error"]["code"], 403);
    assert_eq!(v["error"]["message"], "需要人工登录");
}

#[test]
fn rewrite_note_shape() {
    // 续接注记以换行开头（与前文分隔）且非空——emitter 改写对账内嵌。
    assert!(REWRITE_NOTE.starts_with('\n'));
    assert!(REWRITE_NOTE.contains("续接"));
}
