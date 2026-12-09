//! 协商器契约测试（技术总监机制计划批 2）。

use super::*;

// ---- NegotiationVerdict 值域 ----

#[test]
fn verdict_roundtrip() {
    for v in [
        NegotiationVerdict::DesignFlaw,
        NegotiationVerdict::ImplementationClarified,
        NegotiationVerdict::OriginalInfeasible,
    ] {
        assert_eq!(NegotiationVerdict::parse(v.as_str()), Some(v));
    }
    assert_eq!(NegotiationVerdict::parse("no_idea"), None);
}

// ---- parse_architect_verdict ----

#[test]
fn architect_json_plain_parse() {
    let raw = r#"{"verdict": "design_flaw", "rationale": "UIA 方案物理不可行", "revision_directives": ["改用自定义 UIA provider", "重规划 AC-01"]}"#;
    let (v, r, d) = parse_architect_verdict(raw).unwrap();
    assert_eq!(v, NegotiationVerdict::DesignFlaw);
    assert!(r.contains("UIA"));
    assert_eq!(d.len(), 2);
}

#[test]
fn architect_json_fenced_parse() {
    // 模型常见形态：markdown 围栏包裹 JSON。
    let raw = "```json\n{\"verdict\": \"original_infeasible\", \"rationale\": \"需求矛盾\", \"revision_directives\": []}\n```";
    let (v, _, d) = parse_architect_verdict(raw).unwrap();
    assert_eq!(v, NegotiationVerdict::OriginalInfeasible);
    assert!(d.is_empty());
}

#[test]
fn architect_json_bad_value_loud() {
    let raw = r#"{"verdict": "worker_is_wrong", "rationale": "x", "revision_directives": []}"#;
    assert!(parse_architect_verdict(raw).is_err());
}

#[test]
fn architect_json_missing_field_loud() {
    let raw = r#"{"rationale": "没有 verdict"}"#;
    assert!(parse_architect_verdict(raw).is_err());
}

#[test]
fn architect_json_prose_wrapped_parse() {
    // 前后有散文时取首 { 到末 }。
    let raw = "裁决如下：{\"verdict\": \"implementation_clarified\", \"rationale\": \"方法不对\", \"revision_directives\": [\"用 UIA wrapper\"]} 以上。";
    let (v, _, d) = parse_architect_verdict(raw).unwrap();
    assert_eq!(v, NegotiationVerdict::ImplementationClarified);
    assert_eq!(d.len(), 1);
}
