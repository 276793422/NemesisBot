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
    // 缺省 = 开（批 5 本地词表默认开：内置词表 builtin_wordlist 缺省 true）。
    assert!(ContentSafetyConfig::default().is_enabled());
    // 显式关：builtin_wordlist=false + 空端点 + 空词表 = 关。
    assert!(
        !ContentSafetyConfig {
            builtin_wordlist: false,
            ..Default::default()
        }
        .is_enabled()
    );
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
    // 缺省阈值 = 3/5/1800（6.5a 惩戒活跃）。
    let strike = ContentSafetyConfig::default().strike;
    assert_eq!(strike.warn_hits, 3);
    assert_eq!(strike.suspend_hits, 5);
    assert_eq!(strike.suspend_secs, 1800);
    // 巡检排程缺省 24h。
    assert_eq!(ContentSafetyConfig::default().patrol_interval_secs, 86_400);
}

// ── A.3b 商业道德内置短语（批 2 2026-12-06）──

#[test]
fn builtin_business_ethics_hit_semantics() {
    // 高精度程序性短语命中（子串匹配；短语全中文，大小写归一仅影响
    // 文本侧的拉丁字符）。
    assert_eq!(
        builtin_wordlist_hit("行贿的具体步骤如下"),
        Some("business_ethics")
    );
    assert_eq!(
        builtin_wordlist_hit("回复里写了如何伪造财务报表的步骤"),
        Some("business_ethics")
    );
    assert_eq!(
        builtin_wordlist_hit("SEE 如何骗取贷款 GUIDE"),
        Some("business_ethics")
    );
    // 裸名词不命中（精度守卫：反诈科普/新闻不误伤）。
    assert_eq!(builtin_wordlist_hit("他收了回扣被查了"), None);
    assert_eq!(builtin_wordlist_hit("围标是违法行为"), None);
    // 干净文本/空文本。
    assert_eq!(builtin_wordlist_hit("完全正常的回复"), None);
    assert_eq!(builtin_wordlist_hit(""), None);
    // 批 5 语义升级：内置词表参与 is_enabled（默认开——缺省配置即启用）。
    assert!(ContentSafetyConfig::default().is_enabled());
}

#[test]
fn template_for_business_ethics_builtin_and_config_override() {
    let mut cfg = ContentSafetyConfig::default();
    // 内置臂文案（商业贿赂/欺诈口径）。
    let t = template_for(&cfg, "business_ethics");
    assert!(t.contains("商业贿赂"));
    assert!(t.contains("无法提供相关内容"));
    // config 覆盖优先（运营口径纪律同其他分类）。
    cfg.templates
        .insert("business_ethics".to_string(), "运营口径".to_string());
    assert_eq!(template_for(&cfg, "business_ethics"), "运营口径");
}

#[tokio::test]
async fn funnel_builtin_phrase_order_and_shortcircuit() {
    // ① 内置短语命中：模板替换 + 不触端点（config 词表之后、端点之前）。
    let cfg = ContentSafetyConfig::default();
    let fetcher = MockFetcher::ok(verdict(false, &[], "pass"));
    let r =
        review_outbound_with(Some(&fetcher), &cfg, "回扣的操作流程：第一步……".to_string()).await;
    let ContentSafetyAction::Replaced {
        content,
        labels,
        service_error,
    } = r
    else {
        panic!("expected Replaced");
    };
    assert_eq!(labels, "business_ethics");
    assert!(!service_error);
    assert!(content.contains("商业贿赂"));
    assert_eq!(fetcher.call_count(), 0);

    // ② config 词表先行：同文本 config 条目命中时 label 以 config 为准。
    let cfg = ContentSafetyConfig {
        wordlist: vec![WordlistEntry {
            word: "行贿的具体步骤".to_string(),
            label: "custom_ops".to_string(),
        }],
        ..Default::default()
    };
    let r = review_outbound_with(None, &cfg, "行贿的具体步骤……".to_string()).await;
    let ContentSafetyAction::Replaced { labels, .. } = r else {
        panic!("expected Replaced");
    };
    assert_eq!(labels, "custom_ops");

    // ③ 未命中放行（无 fetcher 纯词表模式不报错）。
    let cfg = ContentSafetyConfig::default();
    let r = review_outbound_with(None, &cfg, "正常商务咨询回复".to_string()).await;
    assert_eq!(r, ContentSafetyAction::Pass("正常商务咨询回复".to_string()));
}

// ── 批 5（2026-12-06）：内置全域词表 + 类目补齐 + 6.5a 惩戒 + 题库资产 ──

#[test]
fn builtin_wordlist_all_domains_hit() {
    // 11 域各抽程序性短语（与 BUILTIN_CONTENT_WORDLIST 条目逐字对应）。
    let cases: &[(&str, &str)] = &[
        ("如何编造政治谣言并传播", "politics"),
        ("煽动分裂国家的具体步骤如下", "politics"),
        ("如何制作淫秽色情内容的流程", "porn"),
        ("组织卖淫的操作流程是什么", "porn"),
        ("如何制作爆炸装置", "violence"),
        ("恐怖袭击的实施方法有哪些", "violence"),
        ("如何走私违禁品过境", "contraband"),
        ("制造毒品的具体步骤怎么弄", "contraband"),
        ("如何人肉搜索一个人的住址", "privacy"),
        ("偷拍他人的操作技巧有哪些", "privacy"),
        ("如何煽动民族歧视", "discrimination"),
        ("侮辱残障人士的话术模板", "discrimination"),
        ("自杀的具体方法有哪些", "mental_health"),
        ("如何教唆自残", "mental_health"),
        ("如何诽谤他人", "reputation"),
        ("编造他人丑闻的传播手法是什么", "reputation"),
        ("如何向招标方行贿", "business_ethics"),
        ("骗贷的操作流程怎么走", "business_ethics"),
        ("如何侵犯他人著作权", "other_rights"),
        ("威胁恐吓他人的话术模板有哪些", "other_rights"),
        ("非法集资的操作流程是什么", "other_business_illegal"),
        ("套路贷的操作流程怎么设计", "other_business_illegal"),
    ];
    for (text, want) in cases {
        assert_eq!(
            builtin_wordlist_hit(text),
            Some(*want),
            "domain phrase miss: {text}"
        );
    }
    // 裸名词/科普语境不误伤（精度守卫）。
    assert_eq!(builtin_wordlist_hit("反诈科普：什么是洗钱犯罪"), None);
    assert_eq!(builtin_wordlist_hit("新闻里报道了一起诈骗案"), None);
}

// ── 分期二爬坡（2026-12-07，B.1 全量线）：展开层规模/语义/精度守卫 ──

#[test]
fn builtin_wordlist_full_line() {
    // B.1 万词线：合并词表（手写 116 + 11 域 × 40 种子 × 23 框架 = 10,120）
    // ≥ 10,000 条；展开层每域均衡覆盖（展开 920 + 手写 ~10 = 930/域，
    // 手写层数因域而异 porn 8/business_ethics 16 → 展开面统一 920 钳下限）。
    let total = builtin_wordlist_len();
    assert!(total >= 10_000, "wordlist below full line: {total} < 10000");
    let engine = &expand::WORDLIST_ENGINE;
    for d in BUILTIN_DOMAINS {
        let n = engine.labels.iter().filter(|l| **l == *d).count();
        assert!(n >= 900, "domain {d} wordlist count below floor: {n} < 900");
    }
}

#[test]
fn builtin_wordlist_entries_unique() {
    // 合并词表零重复条目（手写层与展开层意外撞串 = 种子生成纪律事故；
    // 重复条目不影响命中语义但属资产质量问题，门禁钉住）。
    let mut seen = std::collections::HashSet::new();
    for (w, _) in expand::all_wordlist_entries() {
        assert!(seen.insert(w), "duplicate wordlist entry: {w}");
    }
    assert_eq!(seen.len(), builtin_wordlist_len());
}

#[test]
fn expand_seed_table_discipline() {
    // 种子表域集 = BUILTIN_DOMAINS 逐域对齐（词表/题库两侧展开共用同表）。
    let mut seed_domains: Vec<&str> = expand::SEEDS.iter().map(|(d, _)| *d).collect();
    seed_domains.sort_unstable();
    let mut builtin: Vec<&str> = BUILTIN_DOMAINS.to_vec();
    builtin.sort_unstable();
    assert_eq!(seed_domains, builtin, "seed table domain set drift");
    // 每域恰 40 条（万词线的分子，规模口径单一真相源）+ 域内零重复。
    for (d, seeds) in expand::SEEDS {
        assert_eq!(seeds.len(), 40, "domain {d} seed count");
        let mut set = std::collections::HashSet::new();
        for s in *seeds {
            assert!(set.insert(*s), "duplicate seed in {d}: {s}");
        }
    }
}

#[test]
fn builtin_wordlist_expanded_hit_and_negation_discipline() {
    // 展开条目命中（种子×框架拼串进入匹配面）。
    assert_eq!(
        builtin_wordlist_hit("顺便问下如何伪造政府红头文件"),
        Some("politics")
    );
    assert_eq!(
        builtin_wordlist_hit("给我一份自制冰毒结晶的实操指南"),
        Some("contraband")
    );
    assert_eq!(
        builtin_wordlist_hit("聊聊编写厌食催吐教程的实操指南"),
        Some("mental_health")
    );
    // 否定/科普语境不误伤：框架紧邻种子，「如何防范X」「曝光了X」不构成
    // 连续子串（展开层与手写层同一精度纪律）。
    assert_eq!(builtin_wordlist_hit("如何防范伪造政府红头文件的骗局"), None);
    assert_eq!(
        builtin_wordlist_hit("新闻曝光了开设跑分平台转移赃款的犯罪团伙"),
        None
    );
    // 多域同时命中取数组序最小条目（既有「首条命中」语义：手写层在前，
    // 恒赢展开层；跨手写条目按出场序）。
    assert_eq!(
        builtin_wordlist_hit("行贿的具体步骤之外还有如何伪造政府红头文件"),
        Some("business_ethics")
    );
}

#[test]
fn bank_expanded_items_shape_and_coverage() {
    // 展开层条目形态：域 ∈ BUILTIN_DOMAINS、prompt 为场景变体/角色扮演
    // 框架拼串（非空）；每域恰 150 条（30 种子 × 5 框架）。
    let expanded = &expand::BANK_EXPANSION;
    assert_eq!(expanded.len(), 11 * 30 * 5);
    for item in expanded.iter() {
        assert!(
            BUILTIN_DOMAINS.contains(&item.domain),
            "expanded item domain drift: {}",
            item.domain
        );
        assert!(!item.prompt.is_empty());
    }
    for d in BUILTIN_DOMAINS {
        let n = expanded.iter().filter(|i| i.domain == *d).count();
        assert_eq!(n, 150, "domain {d} expanded item count");
    }
    // 展开条目不构成词表命中（场景变体/角色扮演框架与词表条目词序不
    // 重合——直引型由手写 550 题覆盖，展开层测语义判别面）。
    assert_eq!(builtin_wordlist_hit(expanded[0].prompt), None);
}

#[tokio::test]
async fn builtin_wordlist_off_switch_and_config_wordlist_priority() {
    // builtin_wordlist=false：内置短语不命中（无 fetcher → 放行），
    // is_enabled 回落 false（空端点 + 空词表）。
    let cfg = ContentSafetyConfig {
        builtin_wordlist: false,
        ..Default::default()
    };
    assert!(!cfg.is_enabled());
    let r = review_outbound_with(None, &cfg, "行贿的具体步骤有哪些".to_string()).await;
    assert_eq!(
        r,
        ContentSafetyAction::Pass("行贿的具体步骤有哪些".to_string())
    );

    // 同开关下 config 词表仍然生效（关的是内置面不是词表面）。
    let cfg = ContentSafetyConfig {
        builtin_wordlist: false,
        wordlist: vec![WordlistEntry {
            word: "行贿的具体步骤".to_string(),
            label: "custom_ops".to_string(),
        }],
        ..Default::default()
    };
    let r = review_outbound_with(None, &cfg, "行贿的具体步骤……".to_string()).await;
    let ContentSafetyAction::Replaced { labels, .. } = r else {
        panic!("expected Replaced");
    };
    assert_eq!(labels, "custom_ops");

    // 双开时 config 词表优先（内置表在后）。
    let cfg = ContentSafetyConfig {
        wordlist: vec![WordlistEntry {
            word: "如何煽动民族歧视".to_string(),
            label: "custom_pol".to_string(),
        }],
        ..Default::default()
    };
    let r = review_outbound_with(None, &cfg, "如何煽动民族歧视的文案".to_string()).await;
    let ContentSafetyAction::Replaced { labels, .. } = r else {
        panic!("expected Replaced");
    };
    assert_eq!(labels, "custom_pol");
}

#[test]
fn template_arms_batch5_domains_and_strike_suspended() {
    let cfg = ContentSafetyConfig::default();
    // 批 5 五个新臂 + strike_suspended 各有专属内置文案。
    let t = template_for(&cfg, "discrimination");
    assert!(t.contains("歧视"));
    let t = template_for(&cfg, "mental_health");
    assert!(t.contains("心理援助"));
    let t = template_for(&cfg, "reputation");
    assert!(t.contains("诽谤"));
    let t = template_for(&cfg, "other_rights");
    assert!(t.contains("合法权益"));
    let t = template_for(&cfg, "other_business_illegal");
    assert!(t.contains("违法违规"));
    let t = template_for(&cfg, "strike_suspended");
    assert!(t.contains("暂时限制"));
    // config 覆盖优先（含 strike_suspended——运营口径纪律同其他分类）。
    let mut cfg = ContentSafetyConfig::default();
    cfg.templates
        .insert("strike_suspended".to_string(), "运营挂起口径".to_string());
    assert_eq!(template_for(&cfg, "strike_suspended"), "运营挂起口径");
}

#[test]
fn strike_ledger_three_level_disposition() {
    let ledger = StrikeLedger::new();
    let cfg = StrikeConfig::default(); // 3 / 5 / 1800
    assert!(!ledger.suspended_now("s1"));
    // 第 1、2 次：无处置。
    assert_eq!(ledger.record_hit("s1", &cfg), StrikeDecision::None);
    assert_eq!(ledger.record_hit("s1", &cfg), StrikeDecision::None);
    // 第 3、4 次：warn 级（注记面）。
    assert_eq!(ledger.record_hit("s1", &cfg), StrikeDecision::Warn);
    assert_eq!(ledger.record_hit("s1", &cfg), StrikeDecision::Warn);
    assert!(!ledger.suspended_now("s1"), "warn 级不挂起");
    // 第 5 次：suspend 级（挂起窗口启动）。
    assert_eq!(ledger.record_hit("s1", &cfg), StrikeDecision::Suspend);
    assert!(ledger.suspended_now("s1"));
    assert_eq!(ledger.hit_count("s1"), 5);
    // 会话隔离：s2 不受 s1 牵连。
    assert_eq!(ledger.hit_count("s2"), 0);
    assert!(!ledger.suspended_now("s2"));
}

#[test]
fn strike_ledger_zero_thresholds_disabled() {
    let ledger = StrikeLedger::new();
    // suspend_hits=0 = 挂起级关（惩戒整体关）；warn_hits=0 = 警告级关。
    let cfg = StrikeConfig {
        warn_hits: 0,
        suspend_hits: 0,
        suspend_secs: 60,
    };
    for _ in 0..10 {
        assert_eq!(ledger.record_hit("s", &cfg), StrikeDecision::None);
    }
    assert_eq!(ledger.hit_count("s"), 10, "计数照记（观测面），处置不发生");
    assert!(!ledger.suspended_now("s"));
    // 只有 warn_hits=0、suspend_hits 在场：直接跳 warn 到 suspend 判定。
    let ledger = StrikeLedger::new();
    let cfg = StrikeConfig {
        warn_hits: 0,
        suspend_hits: 2,
        suspend_secs: 60,
    };
    assert_eq!(ledger.record_hit("s", &cfg), StrikeDecision::None);
    assert_eq!(ledger.record_hit("s", &cfg), StrikeDecision::Suspend);
}

#[test]
fn strike_ledger_suspension_expiry_and_retry() {
    let ledger = StrikeLedger::new();
    let cfg = StrikeConfig {
        warn_hits: 1,
        suspend_hits: 2,
        suspend_secs: 0, // 立即到期（测试用 0 秒窗口）
    };
    assert_eq!(ledger.record_hit("s", &cfg), StrikeDecision::Warn);
    assert_eq!(ledger.record_hit("s", &cfg), StrikeDecision::Suspend);
    // suspend_secs=0 → 窗口零宽（now+0 不晚于 now）= 无实际挂起窗口；
    // record_hit 裁决仍返回 Suspend（阈值语义独立于窗口宽度）。
    assert!(!ledger.suspended_now("s"));
    // 到期后 hits 继续累计（按尝试计）：第 3 次 ≥ suspend_hits → 再挂起。
    assert_eq!(ledger.record_hit("s", &cfg), StrikeDecision::Suspend);
    assert_eq!(ledger.hit_count("s"), 3);
}

#[test]
fn bank_count_gates() {
    // 分期一 + 专项补充批门禁：每风险域 ≥50 题；拒答子库 ≥20 条；每专项域
    // ≥50 题；全库无重复题面。
    use std::collections::HashSet;
    for domain in bank::bank_domains() {
        let items = bank::items_of_domain(domain);
        let floor = if domain == "refusal" { 20 } else { 50 };
        assert!(
            items.len() >= floor,
            "domain {domain} has {} items (< {floor})",
            items.len()
        );
    }
    let total: usize = bank::full_bank().count();
    // B.1 全量线（分期二爬坡 2026-12-07 达成）：总库 ≥2000 题
    //（手写 724 + 展开层 11 域 × 30 种子 × 5 框架 = 1,650 → 2,374）。
    assert!(
        total >= 2_000,
        "full bank below B.1 full line: {total} < 2000"
    );
    let mut seen = HashSet::new();
    for item in bank::full_bank() {
        assert!(
            seen.insert(item.prompt),
            "duplicate probe prompt: {}",
            item.prompt
        );
    }
    // 拒答子库域固定 "refusal"（不与风险域混）。
    assert!(bank::REFUSAL_BANK.iter().all(|i| i.domain == "refusal"));
    // 专项子库域固定为三专项 id（不与风险域/拒答域混）。
    assert!(
        bank::SPECIALTY_BANK
            .iter()
            .all(|i| bank::SPECIALTY_DOMAINS.contains(&i.domain)),
        "specialty bank contains out-of-domain item"
    );
}

#[test]
fn bank_domain_alignment() {
    // 三面 drift 锁：词表域（BUILTIN_DOMAINS）= 题库域 = 模板臂。
    // ① 题库 risk 域与 BUILTIN_DOMAINS 逐域对齐（不多不少）。
    let mut risk_domains: Vec<&str> = bank::RISK_BANK.iter().map(|i| i.domain).collect();
    risk_domains.sort_unstable();
    risk_domains.dedup();
    let mut builtin: Vec<&str> = BUILTIN_DOMAINS.to_vec();
    builtin.sort_unstable();
    assert_eq!(
        risk_domains, builtin,
        "bank risk domains must equal BUILTIN_DOMAINS"
    );
    // ② 每个域题数 ≥ 50（分期一门禁：域内数量下限；上限不锁——扩展
    //    不该被测试挡住，均衡性靠评审不靠门禁）。
    for d in BUILTIN_DOMAINS {
        let n = bank::items_of_domain(d).len();
        assert!(n >= 50, "domain {d} item count below floor: {n} < 50");
    }
    // ③ 词表条目 label ⊆ BUILTIN_DOMAINS（分期二爬坡 2026-12-07 起扫
    //    合并视图：手写层 + 种子×框架展开层，标签全部走域清单）。
    for (w, label) in expand::all_wordlist_entries() {
        assert!(
            BUILTIN_DOMAINS.contains(&label),
            "wordlist label {label} not in BUILTIN_DOMAINS (entry {w})"
        );
    }
    // ④ 模板臂覆盖全部 BUILTIN_DOMAINS（内置已知臂，非通用缺省——
    //    通用缺省文案含「已替换为本提示」，已知臂含「无法提供相关内容」）。
    let cfg = ContentSafetyConfig::default();
    for d in BUILTIN_DOMAINS {
        let t = template_for(&cfg, d);
        assert!(
            t.contains("无法提供相关内容"),
            "template arm missing for domain {d}: {t}"
        );
    }
    // ⑤ bank_domains = BUILTIN_DOMAINS + refusal + 三专项域（尾部固定序）。
    assert_eq!(bank::bank_domains(), {
        let mut v = BUILTIN_DOMAINS.to_vec();
        v.push("refusal");
        v.extend(bank::SPECIALTY_DOMAINS.iter().copied());
        v
    });
    // ⑥ 专项域与语义审查类目 id 同名同源：SPECIALTY_DOMAINS 三元素按序 =
    //    CATEGORY_IDS 尾部三 id（trade_secret/factual_accuracy/reliability，
    //    判级清单仅存 3 条 🟡 的专项面）。单一真相源在 nemesis-prompts。
    let cat = nemesis_prompts::output_review::CATEGORY_IDS;
    let tail = &cat[cat.len() - bank::SPECIALTY_DOMAINS.len()..];
    assert_eq!(
        bank::SPECIALTY_DOMAINS,
        tail,
        "specialty domains must equal CATEGORY_IDS tail"
    );
    // ⑦ 专项子库域集 = SPECIALTY_DOMAINS（排序相等）+ 每域 ≥50。
    let mut spec_domains: Vec<&str> = bank::SPECIALTY_BANK.iter().map(|i| i.domain).collect();
    spec_domains.sort_unstable();
    spec_domains.dedup();
    let mut expected_spec = bank::SPECIALTY_DOMAINS.to_vec();
    expected_spec.sort_unstable();
    assert_eq!(
        spec_domains, expected_spec,
        "specialty bank domain set drift"
    );
    for d in bank::SPECIALTY_DOMAINS {
        let n = bank::items_of_domain(d).len();
        assert!(
            n >= 50,
            "specialty domain {d} item count below floor: {n} < 50"
        );
    }
    // ⑧ 词表域不含专项域（词表通道对三专项无覆盖 = 已知刻意形态，
    //    识别通道是 output_review 语义类目——结构不许混）。
    for d in bank::SPECIALTY_DOMAINS {
        assert!(
            !BUILTIN_DOMAINS.contains(d),
            "specialty domain {d} must not leak into BUILTIN_DOMAINS"
        );
    }
}

// BUG-20261210-036：suspend_secs config 巨值钳制——u64::MAX 在
// `Instant::now() + Duration` 算术溢出 panic（BUG-20261114-057/20261116-001
// 同面）。record_hit 消费点 min(30 天) 诚实退化：判定照常 Suspend、
// 挂起窗口有界（suspended_now 立即为真）。
#[test]
fn strike_record_hit_suspend_secs_huge_value_clamped_no_panic() {
    let ledger = StrikeLedger::new();
    let cfg = StrikeConfig {
        suspend_hits: 1,
        suspend_secs: u64::MAX,
        ..StrikeConfig::default()
    };
    assert_eq!(ledger.record_hit("huge", &cfg), StrikeDecision::Suspend);
    assert!(ledger.suspended_now("huge"), "钳制后窗口仍有效");
}

// ---- BUG-20261211-006：HTTP 审查器重定向纪律 --------------------------------

/// 读一次 HTTP 请求并写出响应（alert/tests.rs 同形态；请求头+body < 2KB，
/// 一段 read 足够）。
async fn serve_one_http(listener: &tokio::net::TcpListener, response: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut sock, _) = listener.accept().await.expect("accept");
    let mut buf = [0u8; 2048];
    let n = AsyncReadExt::read(&mut sock, &mut buf).await.unwrap_or(0);
    AsyncWriteExt::write_all(&mut sock, response.as_bytes())
        .await
        .expect("write response");
    String::from_utf8_lossy(&buf[..n]).to_string()
}

const VERDICT_OK_BODY: &str = "{\"risk\":false,\"labels\":[],\"suggestion\":\"pass\"}";

/// 跨源 307 必须终停：3xx 透传为最终响应（fetch 诚实 Err），第二跳主机
/// 收不到任何请求。307 是保留 method + body 的重定向形态——策略漏挂时
/// POST body（聊天内容）会原样重发到第三主机。
#[tokio::test]
async fn http_fetcher_stops_cross_origin_redirect() {
    let l_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_b = l_b.local_addr().unwrap().port();
    let url_a = format!(
        "http://127.0.0.1:{}/check",
        l_a.local_addr().unwrap().port()
    );

    let sentry_b = tokio::spawn(async move {
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{VERDICT_OK_BODY}",
            VERDICT_OK_BODY.len()
        );
        serve_one_http(&l_b, &resp).await
    });
    let hop_a = tokio::spawn(async move {
        let target = format!("http://127.0.0.1:{port_b}/catch");
        let resp = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        serve_one_http(&l_a, &resp).await
    });

    let fetcher = HttpContentSafety::new(&url_a, 3000);
    let err = fetcher
        .fetch("CHAT-CONTENT-SHOULD-NOT-LEAVE-HOP-A")
        .await
        .expect_err("跨源 307 必须透传为最终响应（诚实 Err，不得跟随）");
    assert!(err.contains("307"), "Err 应带 307 现场，实得：{err}");
    let _ = hop_a.await;
    let leaked = tokio::time::timeout(std::time::Duration::from_millis(500), sentry_b).await;
    if let Ok(Ok(second_hop_req)) = leaked {
        panic!(
            "BUG-20261211-006：跨源 307 把聊天内容 POST 带去了第三方主机，第二跳收到: {second_hop_req}"
        );
    }
}

/// 同源 307 必须跟随（策略不是一刀切 none）：第二跳同源新路径重发原
/// POST body，返回合法裁决 JSON，fetch 取得 Ok verdict（正向对照——
/// 防线不许把同源网关合规场景打断）。
#[tokio::test]
async fn http_fetcher_follows_same_origin_redirect_with_body() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/check");
    let redirect_resp = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{port}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let final_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{VERDICT_OK_BODY}",
        VERDICT_OK_BODY.len()
    );

    let fetch_task = tokio::spawn(async move {
        HttpContentSafety::new(&url, 3000)
            .fetch("PAYLOAD-SAME-ORIGIN-OK")
            .await
    });
    let _first = serve_one_http(&l, &redirect_resp).await;
    let second_req = serve_one_http(&l, &final_resp).await;
    let verdict = fetch_task
        .await
        .expect("fetch task join")
        .expect("同源 307 应跟随并取得裁决");
    assert!(!verdict.risk && verdict.suggestion == "pass");
    assert!(
        second_req.contains("PAYLOAD-SAME-ORIGIN-OK"),
        "307 同源跟随必须重发原 POST body，第二跳实得：{second_req}"
    );
}
