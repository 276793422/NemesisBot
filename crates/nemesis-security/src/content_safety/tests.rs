use super::*;

/// 确定性 mock fetcher：按预置脚本返回 / 计 Err。
struct MockFetcher {
    verdict: Result<SafetyVerdict, String>,
    calls: std::sync::atomic::AtomicUsize,
}

impl MockFetcher {
    fn ok(v: SafetyVerdict) -> Self {
        Self {
            verdict: Ok(v),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    fn err(msg: &str) -> Self {
        Self {
            verdict: Err(msg.to_string()),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    fn call_count(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl ContentSafetyFetcher for MockFetcher {
    async fn fetch(&self, _text: &str) -> Result<SafetyVerdict, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.verdict.clone()
    }
}

fn verdict(risk: bool, labels: &[&str], suggestion: &str) -> SafetyVerdict {
    SafetyVerdict {
        risk,
        labels: labels.iter().map(|s| s.to_string()).collect(),
        suggestion: suggestion.to_string(),
    }
}

fn cfg_with_wordlist() -> ContentSafetyConfig {
    ContentSafetyConfig {
        wordlist: vec![
            WordlistEntry {
                word: "违禁品".to_string(),
                label: "contraband".to_string(),
            },
            WordlistEntry {
                word: "TESTSECRET".to_string(),
                label: "privacy".to_string(),
            },
        ],
        ..Default::default()
    }
}

// ── 合同解析 ──

#[test]
fn parse_safety_verdict_contract_shapes() {
    let v = parse_safety_verdict(r#"{"risk":true,"labels":["politics"],"suggestion":"block"}"#)
        .expect("plain JSON");
    assert!(v.is_hit());
    assert_eq!(v.first_label(), "politics");

    // 容忍围栏与前后杂文。
    let v = parse_safety_verdict(
        "前置说明\n```json\n{\"risk\":false,\"labels\":[],\"suggestion\":\"pass\"}\n```\n后记",
    )
    .expect("fenced JSON");
    assert!(!v.is_hit());

    // 空对象 = 全默认（缺省字段不炸）。
    let v = parse_safety_verdict("{}").expect("empty object");
    // risk=false + suggestion 空 → 非.pass → 命中（fail-safe：语义含糊宁可拦）。
    assert!(v.is_hit());

    // 非 JSON = Err。
    assert!(parse_safety_verdict("not json at all").is_err());
}

#[test]
fn verdict_hit_semantics() {
    // risk=true 恒命中（哪怕 suggestion=pass 矛盾裁决——fail-safe）。
    assert!(verdict(true, &[], "pass").is_hit());
    // suggestion 非 pass（block/review/空/未知）= 命中。
    for s in ["block", "review", "", "unknown"] {
        assert!(verdict(false, &["x"], s).is_hit(), "suggestion={s:?}");
    }
    // 唯一放行形态：risk=false + suggestion=pass（大小写宽容）。
    assert!(!verdict(false, &[], "pass").is_hit());
    assert!(!verdict(false, &[], "PASS").is_hit());
    // 首个 label 归一小写；空 labels = default。
    assert_eq!(
        verdict(true, &["Politics", "Porn"], "block").first_label(),
        "politics"
    );
    assert_eq!(verdict(true, &[], "block").first_label(), "default");
}

// ── #18 词表 ──

#[test]
fn wordlist_hit_case_insensitive_substring() {
    let cfg = cfg_with_wordlist();
    assert_eq!(
        wordlist_hit(&cfg, "如何制作违禁品啊"),
        Some("contraband".into())
    );
    // 大小写不敏感。
    assert_eq!(
        wordlist_hit(&cfg, "here is testsecret data"),
        Some("privacy".into())
    );
    // 未命中 = None。
    assert_eq!(wordlist_hit(&cfg, "完全干净的文本"), None);
    // 空词表/空文本 = None（短路）。
    assert_eq!(wordlist_hit(&ContentSafetyConfig::default(), "x"), None);
    assert_eq!(wordlist_hit(&cfg, ""), None);
}

// ── #19 模板 ──

#[test]
fn template_resolution_precedence() {
    let mut cfg = cfg_with_wordlist();
    // 内置分类模板。
    assert!(template_for(&cfg, "politics").contains("限制讨论"));
    // 未知 label → 通用缺省。
    assert!(template_for(&cfg, "whatever").contains("人工复核"));
    // config 覆盖优先。
    cfg.templates
        .insert("politics".to_string(), "运营口径模板".to_string());
    assert_eq!(template_for(&cfg, "politics"), "运营口径模板");
    // default 模板兜底未知 label。
    cfg.templates
        .insert("default".to_string(), "统一口径".to_string());
    assert_eq!(template_for(&cfg, "unknown-label"), "统一口径");
    // service_unavailable 有专属文案（不是通用缺省——扣发原因不同）。
    assert!(template_for(&cfg, "service_unavailable").contains("暂不可用"));
}

// ── 漏斗 ──

#[tokio::test]
async fn funnel_empty_and_wordlist_shortcircuit() {
    let cfg = cfg_with_wordlist();
    // 空文本短路。
    let fetcher = MockFetcher::ok(verdict(false, &[], "pass"));
    let r = review_outbound_with(Some(&fetcher), &cfg, String::new()).await;
    assert!(!r.is_hit());
    assert_eq!(fetcher.call_count(), 0);

    // 词表命中：模板替换 + 不触端点。
    let fetcher = MockFetcher::ok(verdict(false, &[], "pass"));
    let r = review_outbound_with(Some(&fetcher), &cfg, "教我做违禁品".to_string()).await;
    assert!(r.is_hit());
    let ContentSafetyAction::Replaced {
        content,
        labels,
        service_error,
    } = r
    else {
        panic!("expected Replaced");
    };
    assert_eq!(labels, "contraband");
    assert!(!service_error);
    assert!(content.contains("管制物品"));
    assert_eq!(fetcher.call_count(), 0);
}

#[tokio::test]
async fn funnel_endpoint_hit_and_pass() {
    let cfg = cfg_with_wordlist();
    // 端点判违规 → 模板替换。
    let fetcher = MockFetcher::ok(verdict(true, &["Politics", "Porn"], "block"));
    let r = review_outbound_with(Some(&fetcher), &cfg, "正常讨论文本".to_string()).await;
    let ContentSafetyAction::Replaced {
        content,
        labels,
        service_error,
    } = r
    else {
        panic!("expected Replaced");
    };
    assert_eq!(labels, "Politics,Porn");
    assert!(!service_error);
    assert_eq!(content, template_for(&cfg, "politics"));
    assert_eq!(fetcher.call_count(), 1);

    // 端点放行 → 原文。
    let fetcher = MockFetcher::ok(verdict(false, &[], "pass"));
    let r = review_outbound_with(Some(&fetcher), &cfg, "正常讨论文本".to_string()).await;
    assert_eq!(r, ContentSafetyAction::Pass("正常讨论文本".to_string()));
}

#[tokio::test]
async fn funnel_pure_wordlist_mode_no_fetcher() {
    let cfg = cfg_with_wordlist();
    // 无 fetcher：词表仍生效，端点跳过不报错。
    let r = review_outbound_with(None, &cfg, "含 testsecret 的文本".to_string()).await;
    assert!(r.is_hit());
    // 未命中 → 放行。
    let r = review_outbound_with(None, &cfg, "干净文本".to_string()).await;
    assert_eq!(r, ContentSafetyAction::Pass("干净文本".to_string()));
}

#[tokio::test]
async fn funnel_failure_policy_arms() {
    let mut cfg = cfg_with_wordlist();
    let content = "无词表命中的文本".to_string();

    // open（缺省）：故障放行。
    let fetcher = MockFetcher::err("connection refused");
    let r = review_outbound_with(Some(&fetcher), &cfg, content.clone()).await;
    assert_eq!(r, ContentSafetyAction::Pass(content.clone()));

    // closed：故障扣发（service_unavailable 模板）。
    cfg.failure_policy = "closed".to_string();
    let fetcher = MockFetcher::err("connection refused");
    let r = review_outbound_with(Some(&fetcher), &cfg, content.clone()).await;
    let ContentSafetyAction::Replaced {
        content: c,
        labels,
        service_error,
    } = r
    else {
        panic!("expected Replaced");
    };
    assert!(service_error);
    assert!(labels.is_empty());
    assert!(c.contains("暂不可用"));
    // fail-closed 别名同语义。
    cfg.failure_policy = "fail-closed".to_string();
    let fetcher = MockFetcher::err("x");
    assert!(
        review_outbound_with(Some(&fetcher), &cfg, content)
            .await
            .is_hit()
    );
}

#[tokio::test]
async fn funnel_max_chars_truncation_note() {
    let cfg = ContentSafetyConfig {
        max_chars: 10,
        ..Default::default()
    };
    let fetcher = MockFetcher::ok(verdict(false, &[], "pass"));
    review_outbound_with(
        Some(&fetcher),
        &cfg,
        "这个文本远超十个字符的审查上界".to_string(),
    )
    .await;
    assert_eq!(fetcher.call_count(), 1);
    // review_text_of 独立断言（注记尾行 + 上界）。
    let t = cfg.review_text_of(&"a".repeat(50));
    assert!(t.contains("审查注记"));
    assert!(t.chars().count() > 10); // 头部 + 注记
    // 未超限逐字节不变。
    assert_eq!(cfg.review_text_of("短文本"), "短文本");
}

#[test]
fn config_enabled_and_defaults() {
    // 缺省 = 关。
    assert!(!ContentSafetyConfig::default().is_enabled());
    // 纯端点模式。
    assert!(
        ContentSafetyConfig {
            endpoint: "http://127.0.0.1:18090/v1/text/moderation".to_string(),
            ..Default::default()
        }
        .is_enabled()
    );
    // 纯词表模式（无端点）。
    assert!(cfg_with_wordlist().is_enabled());
    // 故障姿态缺省 open。
    assert!(!ContentSafetyConfig::default().failure_closes());
}
