//! 测试结论契约注入回归锁（BUG 2026-12-08 结论主语）：test-\* 职能测试单
//! 注入 `<TEST_VERDICT>` 契约；评审单（[REVIEW] 声明）豁免不注入——结论
//! 对象是被评审文档，评审结论写报告正文即可，机器数据面不消费本契约
//!（注入了反而诱导 worker 把对文档的 FAIL 判定落进会被 bot 机械降级的
//! 通道）；非测试职能不注入（prompt 字节与历史一致）。

use nemesis_board::models::NewIssue;
use nemesis_board::store::BoardStore;

use super::build_dispatch_prompt;

fn issue_with(title: &str, prof: Option<&str>, ac: Option<&str>) -> nemesis_board::models::Issue {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-tvcontract-{}-{title}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    store
        .create_issue(NewIssue {
            title: title.into(),
            required_profession: prof.map(str::to_string),
            acceptance_criteria: ac.map(str::to_string),
            ..Default::default()
        })
        .expect("create issue")
}

#[test]
fn test_profession_ticket_gets_verdict_contract() {
    let issue = issue_with(
        "tv-test-ticket",
        Some("test-whitebox"),
        Some("[TOUCH] code/docs/coverage.md"),
    );
    let p = build_dispatch_prompt(&issue, None, None, None, None, None);
    assert!(p.contains("## 测试结论（必答）"), "{p}");
    assert!(p.contains("<TEST_VERDICT>PASS</TEST_VERDICT>"), "{p}");
    assert!(p.contains("<TEST_VERDICT>FAIL</TEST_VERDICT>"), "{p}");
}

#[test]
fn review_ticket_exempt_from_verdict_contract() {
    let issue = issue_with(
        "tv-review-ticket",
        Some("test-whitebox"),
        Some("[REVIEW] code/docs/prd.md\n[TOUCH] code/docs/testability-review.md"),
    );
    let p = build_dispatch_prompt(&issue, None, None, None, None, None);
    assert!(
        !p.contains("<TEST_VERDICT>"),
        "评审单不注入测试结论契约：{p}"
    );
    assert!(!p.contains("## 测试结论"), "{p}");
    // [REVIEW] 声明行留在 AC 里（worker 能看到评审对象）。
    assert!(p.contains("[REVIEW] code/docs/prd.md"), "{p}");
}

#[test]
fn non_test_profession_and_plain_ticket_untouched() {
    // 非测试职能：不注入（历史行为）。
    let issue = issue_with(
        "tv-dev-ticket",
        Some("dev"),
        Some("[TOUCH] code/src/main.rs"),
    );
    let p = build_dispatch_prompt(&issue, None, None, None, None, None);
    assert!(!p.contains("<TEST_VERDICT>"), "{p}");
    // 无职能普通单：同样不注入（对照）。
    let issue = issue_with("tv-plain-ticket", None, None);
    let p = build_dispatch_prompt(&issue, None, None, None, None, None);
    assert!(!p.contains("<TEST_VERDICT>"), "{p}");
}
