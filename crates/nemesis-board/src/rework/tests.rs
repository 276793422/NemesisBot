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

// ---- parse_review_target / is_review_ticket（BUG 2026-12-08）----

#[test]
fn review_target_hit_and_miss() {
    assert_eq!(
        parse_review_target("[REVIEW] code/docs/prd.md\n[CHECK] file:code/docs/review.md exists"),
        Some("code/docs/prd.md".to_string())
    );
    // 列表横杠形态不命中——与 [TOUCH]/[READ] 家族口径一致（trim 后严格
    // 行首前缀，见 planner::parse_touch_paths）。
    assert_eq!(parse_review_target("- [REVIEW] code/docs/prd.md"), None);
    // 无声明行 = None。
    assert_eq!(parse_review_target("[TOUCH] code/docs/review.md"), None);
    assert_eq!(parse_review_target(""), None);
    // 声明了但没写路径 = Some("")（校验臂回灌，分类不猜）。
    assert_eq!(parse_review_target("[REVIEW]"), Some(String::new()));
    // 非行首嵌写不误伤（正文中途提到 [REVIEW] 不是声明行——家族口径）。
    assert_eq!(parse_review_target("正文里提到 [REVIEW] 某文件"), None);
}

#[test]
fn review_ticket_classification_quadrants() {
    // test-* 职能 + [REVIEW] = 评审单。
    assert!(is_review_ticket(
        Some("test-whitebox"),
        Some("[REVIEW] code/docs/prd.md")
    ));
    // test-* 职能无标记 = 测试单（fail-safe：忘写标记按测试单，收口不漏）。
    assert!(!is_review_ticket(
        Some("test-whitebox"),
        Some("[TOUCH] a.md")
    ));
    assert!(!is_review_ticket(Some("test-blackbox"), None));
    // 非 test-* 职能有标记 = 不是评审单（标记只在测试职能上有语义）。
    assert!(!is_review_ticket(
        Some("dev"),
        Some("[REVIEW] code/docs/prd.md")
    ));
    assert!(!is_review_ticket(None, Some("[REVIEW] code/docs/prd.md")));
    // 职能空白容忍（trim 后判定）。
    assert!(is_review_ticket(
        Some(" test-whitebox "),
        Some("[REVIEW] code/docs/prd.md")
    ));
}

// ---- test_verdict_downgrade_reason（BUG 2026-12-08 主语判定）----

fn fail_intake(acs: &[&str]) -> TestVerdictIntake {
    let text = format!(
        "<TEST_VERDICT>FAIL</TEST_VERDICT>\n<TEST_FAILED_AC>{}</TEST_FAILED_AC>",
        acs.join(",")
    );
    parse_test_verdict(&text)
}

#[test]
fn downgrade_fires_for_test_ticket_fail() {
    // 测试单 + 评审判 PASS + 结论 FAIL = 降级（质量闸语义）。
    let reason = test_verdict_downgrade_reason(true, false, &fail_intake(&["AC-02", "AC-20"]))
        .expect("测试单 FAIL 必须降级");
    assert!(reason.contains("AC-02"));
    assert!(reason.contains("AC-20"));
    // 无清单 = 占位文案，不 panic。
    let reason =
        test_verdict_downgrade_reason(true, false, &fail_intake(&[])).expect("缺清单也是降级");
    assert!(reason.contains("未列清单"));
}

#[test]
fn downgrade_spared_for_review_ticket() {
    // 评审单 + 评审判 PASS + 结论 FAIL = 不降级（BUG 2026-12-08 核心回归锁：
    // NB-6 实录——评审七项全 PASS 被旧规则机械覆盖 → 同因 3 轮熔断死锁）。
    assert_eq!(
        test_verdict_downgrade_reason(true, true, &fail_intake(&["AC-02", "AC-07", "AC-12"])),
        None
    );
}

#[test]
fn downgrade_not_fired_without_fail_or_pass_review() {
    // 评审本身判 FAIL = 无需降级（评审已否）。
    assert_eq!(
        test_verdict_downgrade_reason(false, false, &fail_intake(&["AC-02"])),
        None
    );
    // 评审判 FAIL 的评审单同样不降级。
    assert_eq!(
        test_verdict_downgrade_reason(false, true, &fail_intake(&["AC-02"])),
        None
    );
    // 无结论 / 结论值坏 / 结论 PASS = 不降级。
    assert_eq!(
        test_verdict_downgrade_reason(true, false, &TestVerdictIntake::Absent),
        None
    );
    assert_eq!(
        test_verdict_downgrade_reason(
            true,
            false,
            &parse_test_verdict("<TEST_VERDICT>ok</TEST_VERDICT>")
        ),
        None
    );
    let pass = parse_test_verdict("<TEST_VERDICT>PASS</TEST_VERDICT>");
    assert_eq!(test_verdict_downgrade_reason(true, false, &pass), None);
}
