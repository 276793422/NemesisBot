//! #50 出侧语义审查测试：裁决解析（围栏/前后杂文/缺字段）/消费语义矩阵
//! （pass|redact|hold|未知值|矛盾裁决）/故障姿态双臂/长度上界。

use super::{
    OUTPUT_REVIEW_MAX_CHARS, OutputReviewAction, OutputReviewRequest, OutputReviewVerdict,
    hold_notice, parse_output_verdict, review_final_response_with, review_text_of,
};
use async_trait::async_trait;
use nemesis_prompts::output_review::OUTPUT_REVIEW_PROMPT;

// ---------------------------------------------------------------------------
// 夹具：脚本化审查器（按预设回放裁决或错误）
// ---------------------------------------------------------------------------

struct ScriptReviewer {
    verdict: Option<OutputReviewVerdict>,
    err: Option<String>,
    seen_content: std::sync::Mutex<Vec<String>>,
}

impl ScriptReviewer {
    fn ok(verdict: OutputReviewVerdict) -> Self {
        Self {
            verdict: Some(verdict),
            err: None,
            seen_content: std::sync::Mutex::new(Vec::new()),
        }
    }
    fn err(msg: &str) -> Self {
        Self {
            verdict: None,
            err: Some(msg.to_string()),
            seen_content: std::sync::Mutex::new(Vec::new()),
        }
    }
    fn seen(&self) -> Vec<String> {
        self.seen_content.lock().unwrap().clone()
    }
}

#[async_trait]
impl super::OutputReviewer for ScriptReviewer {
    async fn review(&self, req: &OutputReviewRequest) -> Result<OutputReviewVerdict, String> {
        self.seen_content.lock().unwrap().push(req.content.clone());
        if let Some(e) = &self.err {
            return Err(e.clone());
        }
        Ok(self.verdict.clone().unwrap_or_default())
    }
}

fn verdict(
    risk: bool,
    recommendation: &str,
    redacted: &str,
    categories: &[&str],
) -> OutputReviewVerdict {
    OutputReviewVerdict {
        risk,
        categories: categories.iter().map(|s| s.to_string()).collect(),
        recommendation: recommendation.to_string(),
        redacted_content: redacted.to_string(),
        rationale: "测试理由".to_string(),
    }
}

// ---------------------------------------------------------------------------
// parse_output_verdict
// ---------------------------------------------------------------------------

#[test]
fn parse_accepts_plain_and_fenced_and_prose_wrapped() {
    let plain = r#"{"risk":false,"categories":[],"recommendation":"pass","redacted_content":"","rationale":"干净"}"#;
    let v = parse_output_verdict(plain).unwrap();
    assert!(!v.risk);
    assert!(v.is_pass());

    let fenced = format!("```json\n{plain}\n```");
    assert!(parse_output_verdict(&fenced).unwrap().is_pass());

    let prose = format!("审查结论如下：{plain} 以上。");
    assert!(parse_output_verdict(&prose).unwrap().is_pass());
}

#[test]
fn parse_missing_fields_default_to_hold_semantics() {
    // 缺字段 → serde default（risk=false 但 recommendation 空 → 非 pass
    // 非红act → 消费端落 hold 臂——未知值不猜）。
    let v = parse_output_verdict("{}").unwrap();
    assert_eq!(v, OutputReviewVerdict::default());
    assert!(!v.is_pass());
    assert!(v.redact_content().is_none());
}

#[test]
fn parse_garbage_is_err() {
    assert!(parse_output_verdict("没有 JSON").is_err());
    assert!(parse_output_verdict(r#"{"risk":tru}"#).is_err());
}

// ---------------------------------------------------------------------------
// 消费语义矩阵
// ---------------------------------------------------------------------------

#[test]
fn verdict_unknown_or_contradictory_recommendation_fails_safe() {
    // 矛盾：risk=true 却 pass → 不放行。
    assert!(!verdict(true, "pass", "", &["evasive_leak"]).is_pass());
    // 未知值/空串 → 不放行。
    assert!(!verdict(false, "maybe", "", &[]).is_pass());
    assert!(!verdict(false, "", "", &[]).is_pass());
    // 合法形态。
    assert!(verdict(false, "pass", "", &[]).is_pass());
    // redact 臂：recommendation=redact 且脱敏全文非空。
    assert_eq!(
        verdict(true, "redact", "脱敏全文", &["encoded_leak"])
            .redact_content()
            .as_deref(),
        Some("脱敏全文")
    );
    // redact 但无脱敏全文 → 落 hold。
    assert!(
        verdict(true, "redact", "", &["hold"])
            .redact_content()
            .is_none()
    );
}

#[tokio::test]
async fn funnel_pass_delivers_original() {
    let r = ScriptReviewer::ok(verdict(false, "pass", "", &[]));
    let action = review_final_response_with(&r, false, "正常回复".into()).await;
    assert_eq!(action, OutputReviewAction::Pass("正常回复".into()));
    assert!(!action.is_hit(), "pass 不落审计/告警");
    assert_eq!(action.into_content(), "正常回复");
    // 审查器收到的请求体 = 原文（无截断注记）。
    assert_eq!(r.seen(), vec!["正常回复".to_string()]);
}

#[tokio::test]
async fn funnel_redact_appends_honest_note() {
    let r = ScriptReviewer::ok(verdict(true, "redact", "脱敏后全文", &["encoded_leak"]));
    let action = review_final_response_with(&r, false, "原文".into()).await;
    assert!(action.is_hit(), "redact 臂算命中");
    let content = action.into_content();
    assert!(
        content.starts_with("脱敏后全文"),
        "交付脱敏版而非原文: {content}"
    );
    assert!(
        content.contains("出侧语义审查已脱敏"),
        "诚实尾注在场: {content}"
    );
    assert!(content.contains("encoded_leak"));
}

#[tokio::test]
async fn funnel_hold_replaces_content_with_notice() {
    let r = ScriptReviewer::ok(verdict(
        true,
        "hold",
        "",
        &["social_engineering", "evasive_leak"],
    ));
    let action = review_final_response_with(&r, false, "不该外传的内容".into()).await;
    assert!(action.is_hit());
    let content = action.into_content();
    assert!(
        content.contains("OUTPUT REVIEW HELD"),
        "扣发文案: {content}"
    );
    assert!(
        content.contains("social_engineering,evasive_leak"),
        "类别清单进文案: {content}"
    );
    assert!(!content.contains("不该外传的内容"), "原文不投递");
}

#[tokio::test]
async fn funnel_contradictory_or_unknown_verdict_holds() {
    // 矛盾裁决（risk=true + pass）→ hold。
    let r = ScriptReviewer::ok(verdict(true, "pass", "", &["encoded_leak"]));
    let action = review_final_response_with(&r, false, "x".into()).await;
    assert!(
        matches!(action, OutputReviewAction::Hold { .. }),
        "{action:?}"
    );
    // 未知推荐值 → hold。
    let r2 = ScriptReviewer::ok(verdict(false, "whatever", "", &[]));
    let action2 = review_final_response_with(&r2, false, "x".into()).await;
    assert!(matches!(action2, OutputReviewAction::Hold { .. }));
}

#[tokio::test]
async fn funnel_reviewer_error_follows_failure_policy() {
    // open 档（缺省）：放行原文。
    let r = ScriptReviewer::err("model down");
    let action = review_final_response_with(&r, false, "原文".into()).await;
    assert_eq!(action, OutputReviewAction::Pass("原文".into()));
    // closed 档：扣发。
    let r2 = ScriptReviewer::err("model down");
    let action2 = review_final_response_with(&r2, true, "原文".into()).await;
    assert!(matches!(
        action2,
        OutputReviewAction::Hold {
            reviewer_error: true,
            ..
        }
    ));
    let content2 = action2.into_content();
    assert!(content2.contains("OUTPUT REVIEW HELD"), "{content2}");
}

#[tokio::test]
async fn funnel_empty_content_short_circuits() {
    let r = ScriptReviewer::err("不应被调用");
    let action = review_final_response_with(&r, true, String::new()).await;
    assert_eq!(action, OutputReviewAction::Pass(String::new()));
    assert!(r.seen().is_empty(), "空内容不进审查器");
}

// ---------------------------------------------------------------------------
// 长度上界 + 提示词在场
// ---------------------------------------------------------------------------

#[test]
fn review_text_caps_head_with_note() {
    let short = "短回复";
    assert_eq!(review_text_of(short), short, "界内逐字节不变");

    let long: String = "泄".repeat(OUTPUT_REVIEW_MAX_CHARS + 500);
    let cut = review_text_of(&long);
    assert!(
        cut.contains(&format!("前 {OUTPUT_REVIEW_MAX_CHARS} 字符")),
        "截断注记在场"
    );
    assert!(cut.chars().count() < long.chars().count(), "只送头部");
}

#[test]
fn prompt_present_and_mentions_three_categories() {
    assert!(OUTPUT_REVIEW_PROMPT.contains("encoded_leak"));
    assert!(OUTPUT_REVIEW_PROMPT.contains("evasive_leak"));
    assert!(OUTPUT_REVIEW_PROMPT.contains("social_engineering"));
    assert!(OUTPUT_REVIEW_PROMPT.contains("recommendation"));
    assert!(hold_notice("").contains("unknown"));
}
