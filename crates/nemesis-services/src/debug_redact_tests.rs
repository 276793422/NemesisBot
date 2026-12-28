//! SEC-002 Debug 脱敏回归锁（BUG-20261228-100：BUG-20261207-034 挂账
//! provider 配置族追单）：ModelEntry api_key 不落 Debug 面、序列化面
//! （config 落盘语义）不变。

use crate::bot_service::ModelEntry;

const SECRET: &str = "sk-live-abc123SECRET";

#[test]
fn model_entry_debug_redacts_api_key() {
    let e = ModelEntry {
        model: "zhipu/glm-4.7".into(),
        api_key: SECRET.into(),
        base_url: "https://open.bigmodel.cn".into(),
        is_default: true,
    };
    let s = format!("{e:?}");
    assert!(!s.contains(SECRET), "明文 api_key 泄漏进 Debug 面: {s}");
    assert!(s.contains("<redacted>"), "脱敏形态缺失: {s}");
    // plain 字段诊断价值保留
    assert!(s.contains("zhipu/glm-4.7"));
    assert!(s.contains("https://open.bigmodel.cn"));
}

#[test]
fn model_entry_debug_empty_key_marker() {
    let e = ModelEntry {
        model: "m".into(),
        api_key: String::new(),
        base_url: String::new(),
        is_default: false,
    };
    let s = format!("{e:?}");
    assert!(s.contains("<empty>"), "空 api_key 应为 <empty>: {s}");
    assert!(!s.contains("<redacted>"));
}

#[test]
fn model_entry_serde_roundtrip_unchanged() {
    // 手写 Debug 不得影响序列化面（config.json 落盘/回读语义）
    let e = ModelEntry {
        model: "zhipu/glm-4.7".into(),
        api_key: SECRET.into(),
        base_url: "https://open.bigmodel.cn".into(),
        is_default: true,
    };
    let json = serde_json::to_string(&e).unwrap();
    assert!(json.contains(SECRET), "序列化面应保留明文 api_key: {json}");
    let back: ModelEntry = serde_json::from_str(&json).unwrap();
    assert_eq!(back.api_key, SECRET);
    assert_eq!(back.model, "zhipu/glm-4.7");
    assert!(back.is_default);

    // alias api_base 兼容保持
    let legacy = r#"{"model":"m","api_base":"http://x"}"#;
    let parsed: ModelEntry = serde_json::from_str(legacy).unwrap();
    assert_eq!(parsed.base_url, "http://x");
}
