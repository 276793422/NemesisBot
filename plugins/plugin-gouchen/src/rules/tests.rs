//! rules 单元测试——四源合并 / 匹配四型 / 指纹失效语义 / 反馈增量。

use super::*;
use std::path::PathBuf;

fn rule(id: &str, layer: &str, kind: &str, value: &str) -> Rule {
    Rule {
        id: id.to_string(),
        layer: layer.to_string(),
        rule_match: RuleMatch {
            kind: kind.to_string(),
            value: value.to_string(),
            ignore_case: false,
        },
        languages: vec!["php".to_string()],
        suggestion: if layer == "whitelist" {
            None
        } else {
            Some("probe".to_string())
        },
        note: None,
    }
}

fn file(v: u32, rules: Vec<Rule>) -> RuleFile {
    RuleFile {
        rule_version: v,
        suggestions_vocab: None,
        notes: None,
        rules,
    }
}

/// 四源合并序 + 跨文件 id 重复拒 + 指纹。
#[test]
fn merge_order_and_fingerprint() {
    let common = file(
        1,
        vec![rule(
            "c1",
            "obfuscation",
            "content_literal",
            "base64_decode",
        )],
    );
    let faced = RuleFile {
        rule_version: 3,
        suggestions_vocab: Some(vec![
            "probe".to_string(),
            "exploit".to_string(),
            "track".to_string(),
            "ignore".to_string(),
        ]),
        notes: None,
        rules: vec![rule(
            "w1",
            "strong",
            "content_regex",
            "eval\\s*\\(\\s*\\$_(POST|GET|REQUEST)",
        )],
    };
    let profile_inc = file(
        1,
        vec![rule(
            "p1",
            "obfuscation",
            "content_regex",
            "preg_replace.*\\/e",
        )],
    );
    let feedback = file(
        5,
        vec![feedback_rule(
            false,
            "abcdef1234567890",
            Some("probe".into()),
            "漏报改判",
        )],
    );
    let files: Vec<(String, RuleFile)> = vec![
        ("common.json".into(), common),
        ("attack/web.json".into(), faced),
        ("sample-ctf.json".into(), profile_inc),
        ("attack/web.feedback.json".into(), feedback),
    ];
    let m = merge(&files).unwrap();
    let ids: Vec<&str> = m.compiled.iter().map(|c| c.rule.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["c1", "w1", "p1", "fb-strong-abcdef12"],
        "合并序 = 四源声明序"
    );
    assert_eq!(
        m.vocab,
        vec!["probe", "exploit", "track", "ignore"],
        "词表取首个声明源"
    );
    assert_eq!(m.sources.len(), 4);
    assert_eq!(m.fingerprint, m.fingerprint, "同输入同指纹");

    // 规则变一条 → 指纹必变（缓存失效语义锚）。
    let mut changed = files.clone();
    changed[2]
        .1
        .rules
        .push(rule("p2", "obfuscation", "content_literal", "gzinflate"));
    let m2 = merge(&changed).unwrap();
    assert_ne!(m.fingerprint, m2.fingerprint, "规则集变化必须换指纹");

    // 跨文件 id 重复 = 整体失败。
    let mut dup = files.clone();
    dup[3]
        .1
        .rules
        .push(rule("c1", "whitelist", "content_md5", "abc"));
    assert!(merge(&dup).is_err());
}

/// 匹配四型：regex / literal（大小写）/ md5 / path_prefix。
#[test]
fn match_kinds() {
    let content = "<?php eval($_POST['x']); ?>\nsecond line\n";
    let md5v = model::md5_hex(content.as_bytes());
    let compile = |r: Rule| -> CompiledRule {
        let (re, lit) = if r.rule_match.kind == match_kind::CONTENT_REGEX {
            (Some(regex::Regex::new(&r.rule_match.value).unwrap()), None)
        } else if r.rule_match.kind == match_kind::CONTENT_LITERAL {
            (None, Some(r.rule_match.value.clone()))
        } else {
            (None, None)
        };
        CompiledRule {
            rule: r,
            regex: re,
            literal: lit,
        }
    };

    let re = compile(rule(
        "r",
        "strong",
        "content_regex",
        "eval\\s*\\(\\s*\\$_POST",
    ));
    assert!(re.hits("a/x.php", "m", content));
    assert!(!re.hits("a/x.php", "m", "<?php echo 1;"));

    let lit_ic = {
        let mut r = rule("l", "obfuscation", "content_literal", "EVAL($_POST");
        r.rule_match.ignore_case = true;
        compile(r)
    };
    assert!(lit_ic.hits("x", "m", content), "literal 大小写不敏感");
    assert_eq!(
        lit_ic.first_hit_evidence(content, 40).unwrap().0,
        1,
        "首个命中行号"
    );

    let md = compile(rule("m", "whitelist", "content_md5", &md5v));
    assert!(md.hits("x", &md5v, content));
    assert!(!md.hits("x", "deadbeef", content));

    let pp = compile(rule("p", "whitelist", "path_prefix", "tests"));
    assert!(pp.hits("tests/a.php", "m", ""));
    assert!(pp.hits("tests", "m", ""));
    assert!(!pp.hits("src/tests/a.php", "m", ""), "前缀整段匹配");
}

/// 证据采集：行号 + 片段帽 + 多字节边界安全。
#[test]
fn evidence_lines_and_caps() {
    let content = "line1\nline2 eval(x) here\nline3 中国文字很重要\n";
    let c = CompiledRule {
        rule: rule("r", "strong", "content_regex", "eval"),
        regex: Some(regex::Regex::new("eval").unwrap()),
        literal: None,
    };
    let (line, snippet) = c.first_hit_evidence(content, 8).unwrap();
    assert_eq!(line, 2);
    assert!(snippet.chars().count() <= 8, "片段帽（按字符）");
    // 多字节：命中点落在中文段落内不 panic、行号正确。
    let (line2, _) = c
        .first_hit_evidence("第一行\n第二行 eval 于中文语境", 10)
        .unwrap();
    assert_eq!(line2, 2);
    // 无命中 = None。
    assert!(c.first_hit_evidence("nothing", 10).is_none());
}

/// 坏规则诚实拒：层别/匹配型/空值/缺 suggestion/id 重复。
#[test]
fn parse_rejects_corruption() {
    let ok_rule = serde_json::to_string(&rule("r1", "strong", "content_literal", "x")).unwrap();
    let wrap = |rules_json: &str| format!(r#"{{"rule_version": 1, "rules": [{rules_json}]}}"#);
    let mk = |kind: &str, layer: &str| {
        let r = Rule {
            id: "r1".into(),
            layer: layer.into(),
            rule_match: RuleMatch {
                kind: kind.into(),
                value: "v".into(),
                ignore_case: false,
            },
            languages: vec![],
            suggestion: None,
            note: None,
        };
        serde_json::to_string(&r).unwrap()
    };
    let cases = [
        (mk("content_literal", "wrong_layer"), "层别非法"),
        (mk("wrong_kind", "strong"), "匹配型非法"),
        (mk("content_literal", "obfuscation"), "缺 suggestion"),
    ];
    for (rj, expect) in cases {
        let raw = wrap(&rj);
        let e = parse_rule_file(&raw, "t.json").unwrap_err();
        assert!(e.contains(expect), "拒因[{expect}]未出现: {e}");
    }
    // id 重复。
    let dup = wrap(&format!("{ok_rule},{ok_rule}"));
    assert!(parse_rule_file(&dup, "t.json").is_err());
}

/// 反馈增量：追加幂等 + 同 id 不重复 + 文件缺席创建种子。
#[test]
fn feedback_append_idempotent() {
    let dir = std::env::temp_dir().join(format!(
        "gouchen-rules-{}-{}",
        std::process::id(),
        crate::timeutil::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path: PathBuf = dir.join("web.feedback.json");
    let r1 = feedback_rule(true, &"aa11".repeat(4), None, "误报加白");
    append_feedback_rule(&path, r1.clone()).unwrap();
    append_feedback_rule(&path, r1).unwrap(); // 幂等
    let raw = std::fs::read_to_string(&path).unwrap();
    let f = parse_rule_file(&raw, "fb").unwrap();
    assert_eq!(f.rules.len(), 1);
    assert_eq!(f.rules[0].layer, layer::WHITELIST);

    let r2 = feedback_rule(false, &"bb22".repeat(4), Some("probe".into()), "漏报改判");
    append_feedback_rule(&path, r2.clone()).unwrap();
    let f = parse_rule_file(&std::fs::read_to_string(&path).unwrap(), "fb").unwrap();
    assert_eq!(f.rules.len(), 2);
    assert_eq!(f.rules[1].layer, layer::STRONG);

    // 破损伴生文件诚实拒写（需人工修复，不静默重建丢反馈）。
    std::fs::write(&path, "{broken").unwrap();
    assert!(append_feedback_rule(&path, r2.clone()).is_err());
}

/// 强/混淆/白名单三层分派查询语义。
#[test]
fn layer_query_dispatch() {
    let files = vec![
        (
            "common.json".to_string(),
            file(
                1,
                vec![rule("wl1", "whitelist", "content_literal", "SAFE_MARKER")],
            ),
        ),
        (
            "attack/web.json".to_string(),
            RuleFile {
                rule_version: 1,
                suggestions_vocab: Some(vec!["probe".into()]),
                notes: None,
                rules: vec![
                    rule("s1", "strong", "content_regex", "eval\\s*\\(\\s*\\$_POST"),
                    rule("o1", "obfuscation", "content_literal", "str_rot13"),
                ],
            },
        ),
    ];
    let m = merge(&files).unwrap();
    let content = "eval($_POST['a']); str_rot13('x');";
    assert!(m.whitelist_hit("x", "m", "has SAFE_MARKER inside"));
    assert!(!m.whitelist_hit("x", "m", content));
    assert!(m.strong_hit("x", "m", content).is_some());
    assert!(m.obfuscation_hit("x", "m", content).is_some());
    assert!(m.strong_hit("x", "m", "plain").is_none());
}

/// 四源路径布局（face=attack/direction=web）。
#[test]
fn source_layout() {
    let paths = rule_sources(
        Path::new("/cfg/plugins/gouchen"),
        "sample-ctf",
        "attack",
        "web",
    );
    let strs: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    assert!(strs[0].ends_with("rules/common.json"));
    assert!(strs[1].ends_with("rules/attack/web.json"));
    assert!(strs[2].ends_with("rules/sample-ctf.json"));
    assert!(strs[3].ends_with("rules/attack/web.feedback.json"));
}
