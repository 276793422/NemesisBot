//! rework marker 契约测试（技术总监机制计划批 1）。

use super::*;

// ---- parse_rework_assessment ----

#[test]
fn assessment_three_values_parse() {
    assert_eq!(
        parse_rework_assessment("正文...\n<REWORK_ASSESSMENT>feasible</REWORK_ASSESSMENT>\n尾巴"),
        ReworkIntake::Present(ReworkAssessment::Feasible)
    );
    assert_eq!(
        parse_rework_assessment("<REWORK_ASSESSMENT>dev_blocked</REWORK_ASSESSMENT>"),
        ReworkIntake::Present(ReworkAssessment::DevBlocked)
    );
    assert_eq!(
        parse_rework_assessment("  <REWORK_ASSESSMENT>design_flawed</REWORK_ASSESSMENT>  "),
        ReworkIntake::Present(ReworkAssessment::DesignFlawed)
    );
}

#[test]
fn assessment_absent_when_no_marker() {
    assert_eq!(
        parse_rework_assessment("普通交付正文，无任何标记"),
        ReworkIntake::Absent
    );
    assert_eq!(parse_rework_assessment(""), ReworkIntake::Absent);
}

#[test]
fn assessment_malformed_value_loud() {
    match parse_rework_assessment("<REWORK_ASSESSMENT>cannot_do</REWORK_ASSESSMENT>") {
        ReworkIntake::Malformed(m) => assert!(m.contains("cannot_do")),
        other => panic!("期望 Malformed，实际 {other:?}"),
    }
}

#[test]
fn assessment_embedded_in_prose_not_matched() {
    // 行中嵌写（非整行标记）不误伤：必须 trim 后整行精确形态。
    assert_eq!(
        parse_rework_assessment("我认为 <REWORK_ASSESSMENT>feasible</REWORK_ASSESSMENT> 是对的"),
        ReworkIntake::Absent
    );
}

// ---- parse_test_verdict ----

#[test]
fn test_verdict_pass_no_ac_list() {
    match parse_test_verdict("<TEST_VERDICT>PASS</TEST_VERDICT>") {
        TestVerdictIntake::Present(p) => {
            assert_eq!(p.verdict, TestVerdict::Pass);
            assert!(p.failed_acs.is_empty());
        }
        other => panic!("期望 Present，实际 {other:?}"),
    }
}

#[test]
fn test_verdict_fail_with_ac_list() {
    let text = "<TEST_VERDICT>FAIL</TEST_VERDICT>\n<TEST_FAILED_AC>AC-01, AC-20，AC-34;AC-35</TEST_FAILED_AC>";
    match parse_test_verdict(text) {
        TestVerdictIntake::Present(p) => {
            assert_eq!(p.verdict, TestVerdict::Fail);
            assert_eq!(p.failed_acs, vec!["AC-01", "AC-20", "AC-34", "AC-35"]);
        }
        other => panic!("期望 Present，实际 {other:?}"),
    }
}

#[test]
fn test_verdict_fail_without_ac_list_is_empty_not_error() {
    // FAIL 缺清单 = 结构性差距（调用方按差距处理），解析器不硬造错误。
    match parse_test_verdict("<TEST_VERDICT>FAIL</TEST_VERDICT>") {
        TestVerdictIntake::Present(p) => {
            assert_eq!(p.verdict, TestVerdict::Fail);
            assert!(p.failed_acs.is_empty());
        }
        other => panic!("期望 Present，实际 {other:?}"),
    }
}

#[test]
fn test_verdict_absent_and_malformed() {
    assert_eq!(parse_test_verdict("无标记"), TestVerdictIntake::Absent);
    match parse_test_verdict("<TEST_VERDICT>ok</TEST_VERDICT>") {
        TestVerdictIntake::Malformed(m) => assert!(m.contains("ok")),
        other => panic!("期望 Malformed，实际 {other:?}"),
    }
}

// ---- 值域漂移哨 ----

#[test]
fn rework_assessment_value_domain_frozen() {
    // 契约值域冻结：B 端提示词（render_rework_assessment_contract）与
    // 解析器必须同值域。改值域 = 两处同步 + 本测试同步。
    for a in [
        ReworkAssessment::Feasible,
        ReworkAssessment::DevBlocked,
        ReworkAssessment::DesignFlawed,
    ] {
        assert_eq!(ReworkAssessment::parse(a.as_str()), Some(a));
    }
    let contract = render_rework_assessment_contract(2);
    for a in [
        ReworkAssessment::Feasible,
        ReworkAssessment::DevBlocked,
        ReworkAssessment::DesignFlawed,
    ] {
        assert!(
            contract.contains(&format!(
                "<REWORK_ASSESSMENT>{}</REWORK_ASSESSMENT>",
                a.as_str()
            )),
            "提示词契约缺值 {}",
            a.as_str()
        );
    }
}

#[test]
fn test_verdict_contract_domain_frozen() {
    let contract = render_test_verdict_contract();
    assert!(contract.contains("<TEST_VERDICT>PASS</TEST_VERDICT>"));
    assert!(contract.contains("<TEST_VERDICT>FAIL</TEST_VERDICT>"));
    assert!(contract.contains("<TEST_FAILED_AC>"));
}
