//! 总监结论契约测试（技术总监机制计划批 4）。

use super::*;

// ---- parse_director_verdict ----

#[test]
fn director_verdict_plain_parse() {
    let raw = r#"{"attribution": "architecture", "feasible": true, "remedy": "改用自定义 UIA provider", "directives": ["修订架构文档", "重规划 AC-01"], "evidence": "档案 NB-12：IAccPropServices 动态注解在真实 UIA 客户端不可见"}"#;
    let v = parse_director_verdict(raw).unwrap();
    assert_eq!(v.attribution, "architecture");
    assert!(v.feasible);
    assert!(v.remedy.contains("UIA"));
    assert_eq!(v.directives.len(), 2);
    assert!(v.evidence.contains("NB-12"));
}

#[test]
fn director_verdict_fenced_and_infeasible() {
    let raw = "```json\n{\"attribution\": \"product\", \"feasible\": false, \"remedy\": \"需求自相矛盾\", \"directives\": [], \"evidence\": \"AC-01 与非目标互斥\"}\n```";
    let v = parse_director_verdict(raw).unwrap();
    assert_eq!(v.attribution, "product");
    assert!(!v.feasible);
    assert!(v.directives.is_empty());
}

#[test]
fn director_verdict_value_domain_loud() {
    let raw = r#"{"attribution": "worker", "feasible": true, "remedy": "x", "directives": [], "evidence": ""}"#;
    assert!(parse_director_verdict(raw).is_err());
    let raw2 =
        r#"{"attribution": "plan", "remedy": "缺 feasible", "directives": [], "evidence": ""}"#;
    assert!(parse_director_verdict(raw2).is_err());
    let raw3 = r#"{"attribution": "plan", "feasible": true, "remedy": "  ", "directives": [], "evidence": ""}"#;
    assert!(parse_director_verdict(raw3).is_err());
}

#[test]
fn director_verdict_prose_wrapped() {
    let raw = "结论：{\"attribution\": \"review\", \"feasible\": true, \"remedy\": \"评审判据错误\", \"directives\": [\"修正 AC 判定\"], \"evidence\": \"差距与锚点结果矛盾\"}。";
    let v = parse_director_verdict(raw).unwrap();
    assert_eq!(v.attribution, "review");
}

// ---- 方案去重 hash ----

#[test]
fn remedy_hash_distinguishes_remedies() {
    let a = nemesis_board::fnv1a64_of("改架构");
    let b = nemesis_board::fnv1a64_of("改 PRD");
    assert_ne!(a, b);
    assert_eq!(
        nemesis_board::fnv1a64_of("改架构"),
        nemesis_board::fnv1a64_of("改架构")
    );
}

// ---- 预算常量（方案批 4 拍板冻结）----

#[test]
fn director_max_rounds_frozen() {
    assert_eq!(DIRECTOR_MAX_ROUNDS, 2);
}
