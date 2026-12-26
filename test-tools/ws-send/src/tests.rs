// BUG-20261226-019 回归锁：终结帧分类契约 + 退码映射（0=回复/1=错误/2=无回复）
use crate::{ReplyKind::*, classify_reply};

#[test]
fn reply_classification_contract() {
    // assistant 回复 → Assistant（退 0）
    let assistant =
        serde_json::json!({"type":"message","data":{"role":"assistant","content":"ok"}});
    assert_eq!(classify_reply(&assistant), Assistant);
    // 用户回显 → UserEcho（继续等，BUG-20261101-287 契约保持）
    let echo = serde_json::json!({"type":"message","data":{"role":"user","content":"hi"}});
    assert_eq!(classify_reply(&echo), UserEcho);
    // 错误帧 → Error（退 1）
    let err = serde_json::json!({"type":"error","data":{"content":"boom"}});
    assert_eq!(classify_reply(&err), Error);
    // system error notify → Error（退 1）
    let sys_err = serde_json::json!(
        {"type":"system","module":"error","cmd":"notify","data":{"content":"x"}}
    );
    assert_eq!(classify_reply(&sys_err), Error);
    // system 其它 → Continue
    let sys_other = serde_json::json!({"type":"system","module":"other","cmd":"x","data":{}});
    assert_eq!(classify_reply(&sys_other), Continue);
    // 未知帧 → Continue
    let push = serde_json::json!({"type":"push","cmd":"tool_event"});
    assert_eq!(classify_reply(&push), Continue);
    // 非 JSON 文本帧（解析降级为 Value::String）→ Continue
    let plain = serde_json::Value::String("plain".into());
    assert_eq!(classify_reply(&plain), Continue);
}

#[test]
fn reply_kind_shape() {
    // 四态互斥（退码映射的完备性前提：Assistant=0/Error=1/其余初值 2）
    assert_ne!(Assistant, Error);
    assert_ne!(Assistant, UserEcho);
    assert_ne!(Assistant, Continue);
    assert_ne!(Error, UserEcho);
    assert_ne!(Error, Continue);
    assert_ne!(UserEcho, Continue);
}
