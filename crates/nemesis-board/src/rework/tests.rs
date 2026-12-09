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
            assert!(p.blocked_acs.is_empty());
        }
        other => panic!("期望 Present，实际 {other:?}"),
    }
}

#[test]
fn test_verdict_blocked_with_ac_list() {
    // 标准有效性闸批 5 三值化：BLOCKED + 受阻清单行（分隔符容错与 FAIL
    // 清单同族）。
    let text = "<TEST_VERDICT>BLOCKED</TEST_VERDICT>\n<TEST_BLOCKED_AC>AC-19 AC-22，AC-23</TEST_BLOCKED_AC>\n正文：netsh 添加规则 ACCESS DENIED（ADMIN=NO）";
    match parse_test_verdict(text) {
        TestVerdictIntake::Present(p) => {
            assert_eq!(p.verdict, TestVerdict::Blocked);
            assert_eq!(TestVerdict::Blocked.as_str(), "BLOCKED");
            assert_eq!(p.blocked_acs, vec!["AC-19", "AC-22", "AC-23"]);
            assert!(p.failed_acs.is_empty());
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
    assert!(contract.contains("<TEST_VERDICT>BLOCKED</TEST_VERDICT>"));
    assert!(contract.contains("<TEST_FAILED_AC>"));
    assert!(contract.contains("<TEST_BLOCKED_AC>"));
    // 值域双向哨（批 5 三值）。
    for v in [TestVerdict::Pass, TestVerdict::Fail, TestVerdict::Blocked] {
        assert_eq!(TestVerdict::parse(v.as_str()), Some(v));
    }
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

// ---------------------------------------------------------------------------
// 标准有效性闸批 4：classify_test_verdict_outcome 三臂 + 回流上限常量
// ---------------------------------------------------------------------------

#[test]
fn classify_routes_blackbox_fail_to_dev_fix() {
    // 评审 PASS + 黑盒单 + 结论 FAIL = 回流开发修码（不翻 FAIL 不甩人，
    // 携带未通过 AC 编号）。改码权与职能双轨：源单禁改码的白盒单同样回流。
    let intake = parse_test_verdict(
        "<TEST_VERDICT>FAIL</TEST_VERDICT>\n<TEST_FAILED_AC>AC-19,AC-21</TEST_FAILED_AC>",
    );
    match classify_test_verdict_outcome(true, false, true, &intake) {
        TestVerdictDisposition::RouteToDevFix { failed_acs } => {
            assert_eq!(failed_acs, vec!["AC-19".to_string(), "AC-21".to_string()]);
        }
        other => panic!("期望 RouteToDevFix，实际 {other:?}"),
    }
    let plain = parse_test_verdict("<TEST_VERDICT>FAIL</TEST_VERDICT>");
    assert!(matches!(
        classify_test_verdict_outcome(true, false, true, &plain),
        TestVerdictDisposition::RouteToDevFix { .. }
    ));
}

#[test]
fn classify_downgrades_whitebox_fail_with_code_rights() {
    // 评审 PASS + 有改产品源码权 + 结论 FAIL = 沿用降级返工语义。
    let intake = parse_test_verdict(
        "<TEST_VERDICT>FAIL</TEST_VERDICT>\n<TEST_FAILED_AC>AC-03</TEST_FAILED_AC>",
    );
    match classify_test_verdict_outcome(true, false, false, &intake) {
        TestVerdictDisposition::DowngradeToFail { reason } => {
            assert!(reason.contains("AC-03"), "降级理由应携带未通过项: {reason}");
        }
        other => panic!("期望 DowngradeToFail，实际 {other:?}"),
    }
}

#[test]
fn classify_proceeds_on_review_fail_ticket_or_clean_verdict() {
    let fail = parse_test_verdict("<TEST_VERDICT>FAIL</TEST_VERDICT>");
    // 评审本身判 FAIL → Proceed（评审已否，无需分类）。
    assert_eq!(
        classify_test_verdict_outcome(false, false, true, &fail),
        TestVerdictDisposition::Proceed
    );
    // 评审单（[REVIEW] 声明）→ Proceed（结论对象 = 被评审文档，BUG
    // 2026-12-08 主语判定不变）。
    assert_eq!(
        classify_test_verdict_outcome(true, true, false, &fail),
        TestVerdictDisposition::Proceed
    );
    // 结论 PASS / Absent / Malformed → Proceed。
    let pass = parse_test_verdict("<TEST_VERDICT>PASS</TEST_VERDICT>");
    assert_eq!(
        classify_test_verdict_outcome(true, false, true, &pass),
        TestVerdictDisposition::Proceed
    );
    assert_eq!(
        classify_test_verdict_outcome(true, false, true, &TestVerdictIntake::Absent),
        TestVerdictDisposition::Proceed
    );
    assert_eq!(
        classify_test_verdict_outcome(
            true,
            false,
            true,
            &parse_test_verdict("<TEST_VERDICT>ok</TEST_VERDICT>")
        ),
        TestVerdictDisposition::Proceed
    );
}

#[test]
fn classify_routes_blocked_to_env_branch_regardless_of_code_rights() {
    // 批 5 第四臂：BLOCKED = 环境受阻（非产品缺陷），改码权与本臂无关
    //（黑盒/白盒/禁改码同走情况 A/B 分流——分流在评审端 IO 面）。
    let blocked = parse_test_verdict(
        "<TEST_VERDICT>BLOCKED</TEST_VERDICT>\n<TEST_BLOCKED_AC>AC-19,AC-22</TEST_BLOCKED_AC>",
    );
    for forbids in [true, false] {
        match classify_test_verdict_outcome(true, false, forbids, &blocked) {
            TestVerdictDisposition::HandleEnvBlocked { blocked_acs } => {
                assert_eq!(blocked_acs, vec!["AC-19".to_string(), "AC-22".to_string()]);
            }
            other => panic!("期望 HandleEnvBlocked，实际 {other:?}"),
        }
    }
    // 主语判定不变：评审单 / 评审已否 → Proceed（BLOCKED 不越主语闸）。
    assert_eq!(
        classify_test_verdict_outcome(true, true, false, &blocked),
        TestVerdictDisposition::Proceed
    );
    assert_eq!(
        classify_test_verdict_outcome(false, false, false, &blocked),
        TestVerdictDisposition::Proceed
    );
}

#[test]
fn dev_fix_round_cap_is_three_per_problem() {
    // 已拍板 2026-12-09：同一问题（未通过 AC 集合）3 轮修码不收敛才停车
    // 交人；不同问题独立计数。常量与全局补救子单总闸并存不冲突。
    assert_eq!(TEST_VERDICT_DEV_FIX_MAX_ROUNDS_PER_PROBLEM, 3);
}
