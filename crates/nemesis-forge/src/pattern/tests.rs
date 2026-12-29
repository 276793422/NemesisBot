use super::*;
use crate::types::Experience;

fn make_exp(tool: &str, success: bool, duration: u64) -> CollectedExperience {
    CollectedExperience {
        experience: Experience {
            id: uuid::Uuid::new_v4().to_string(),
            tool_name: tool.into(),
            input_summary: "test".into(),
            output_summary: if success { "ok" } else { "err" }.into(),
            success,
            duration_ms: duration,
            timestamp: chrono::Local::now().to_rfc3339(),
            session_key: "test".into(),
        },
        dedup_hash: format!("hash-{}", tool),
    }
}

#[test]
fn test_extract_tool_chain() {
    // 会话级语义：同形链跨会话重复 → tool_chain + 全成功 → success_template。
    let exps: Vec<CollectedExperience> = (0..5)
        .flat_map(|i| {
            let s = format!("sess-{}", i);
            vec![
                make_exp_session("file_read", true, 100, &s),
                make_exp_session("file_write", true, 100, &s),
            ]
        })
        .collect();

    let patterns = extract_conversation_patterns(&exps, 5);
    assert!(
        patterns
            .iter()
            .any(|p| p.pattern_type == ConversationPatternType::ToolChain)
    );
    assert!(
        patterns
            .iter()
            .any(|p| p.pattern_type == ConversationPatternType::SuccessTemplate)
    );
}

#[test]
fn test_extract_error_recovery() {
    // 会话级语义：恢复链 = 失败工具 → 同会话内不同工具成功。
    let exps = vec![
        make_exp_session("tool_a", false, 100, "sess-1"),
        make_exp_session("tool_b", true, 100, "sess-1"),
        make_exp_session("tool_a", false, 100, "sess-2"),
        make_exp_session("tool_b", true, 100, "sess-2"),
    ];

    let patterns = extract_conversation_patterns(&exps, 2);
    assert!(
        patterns
            .iter()
            .any(|p| p.pattern_type == ConversationPatternType::ErrorRecovery)
    );
}

#[test]
fn test_efficiency_issue() {
    // 会话级语义：慢会话（avg_dur > 2× 全局均值）→ efficiency_issue。
    // 6 个快会话（单步 @50ms）压低全局均值（=(6×50+2×500)/8=162.5），
    // 慢会话 avg 500 > 2×162.5=325 ✓（min_freq=1）。
    let mut exps = Vec::new();
    for i in 0..6 {
        exps.push(make_exp_session(
            "fast_tool",
            true,
            50,
            &format!("fast-{}", i),
        ));
    }
    exps.push(make_exp_session("slow_tool", true, 500, "slow-1"));
    exps.push(make_exp_session("slow_tool", true, 500, "slow-1"));

    let patterns = extract_conversation_patterns(&exps, 1);
    assert!(
        patterns
            .iter()
            .any(|p| p.pattern_type == ConversationPatternType::EfficiencyIssue)
    );
}

#[test]
fn test_empty_experiences() {
    let patterns = extract_conversation_patterns(&[], 3);
    assert!(patterns.is_empty());
}

// --- ConversationPattern tests ---

#[test]
fn test_pattern_fingerprint() {
    let fp1 = pattern_fingerprint("tool_chain", "read->edit->exec");
    let fp2 = pattern_fingerprint("tool_chain", "read->edit->exec");
    let fp3 = pattern_fingerprint("tool_chain", "edit->read->exec");

    assert_eq!(fp1, fp2); // Same input = same fingerprint
    assert_ne!(fp1, fp3); // Different order = different fingerprint
    assert!(!fp1.is_empty());
}

#[test]
fn test_conversation_pattern_new() {
    let fp = pattern_fingerprint("test", "data");
    let p = ConversationPattern::new(ConversationPatternType::ToolChain, &fp);
    assert!(p.id.starts_with("tc-"));
    assert_eq!(p.pattern_type, ConversationPatternType::ToolChain);
    assert_eq!(p.frequency, 0);
}

#[test]
fn test_extract_conversation_patterns() {
    let exps: Vec<CollectedExperience> = (0..6)
        .map(|_i| make_exp_session("file_read", true, 100, "sess-1"))
        .chain((0..6).map(|_i| make_exp_session("file_read", true, 100, "sess-2")))
        .collect();

    let patterns = extract_conversation_patterns(&exps, 2);
    // Should detect some patterns
    assert!(!patterns.is_empty());
}

#[test]
fn test_extract_conversation_patterns_empty() {
    let patterns = extract_conversation_patterns(&[], 1);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_error_recovery_conversation() {
    let exps = vec![
        make_exp_session("tool_a", false, 100, "sess-1"),
        make_exp_session("tool_b", true, 100, "sess-1"),
        make_exp_session("tool_a", false, 100, "sess-2"),
        make_exp_session("tool_b", true, 100, "sess-2"),
    ];
    let patterns = detect_conversation_error_recovery(&exps, 2);
    assert!(!patterns.is_empty());
    assert!(patterns[0].error_tool.is_some());
    assert!(patterns[0].recovery_tool.is_some());
}

#[test]
fn test_dedup_chain_string() {
    let chain = dedup_chain_string(&["read", "edit", "exec"]);
    assert!(chain.contains("read"));
    assert!(chain.contains("exec"));
}

fn make_exp_session(
    tool: &str,
    success: bool,
    duration: u64,
    session: &str,
) -> CollectedExperience {
    CollectedExperience {
        experience: Experience {
            id: uuid::Uuid::new_v4().to_string(),
            tool_name: tool.into(),
            input_summary: "test".into(),
            output_summary: if success { "ok" } else { "err" }.into(),
            success,
            duration_ms: duration,
            timestamp: chrono::Local::now().to_rfc3339(),
            session_key: session.into(),
        },
        dedup_hash: format!("hash-{}", tool),
    }
}

#[test]
fn test_conversation_pattern_type_as_str() {
    assert_eq!(ConversationPatternType::ToolChain.as_str(), "tool_chain");
    assert_eq!(
        ConversationPatternType::ErrorRecovery.as_str(),
        "error_recovery"
    );
    assert_eq!(
        ConversationPatternType::EfficiencyIssue.as_str(),
        "efficiency_issue"
    );
    assert_eq!(
        ConversationPatternType::SuccessTemplate.as_str(),
        "success_template"
    );
}

#[test]
fn test_conversation_pattern_id_prefix() {
    let fp = "abcdef1234567890abcdef";
    let tc = ConversationPattern::new(ConversationPatternType::ToolChain, fp);
    assert!(tc.id.starts_with("tc-"));

    let er = ConversationPattern::new(ConversationPatternType::ErrorRecovery, fp);
    assert!(er.id.starts_with("er-"));

    let ef = ConversationPattern::new(ConversationPatternType::EfficiencyIssue, fp);
    assert!(ef.id.starts_with("ef-"));

    let st = ConversationPattern::new(ConversationPatternType::SuccessTemplate, fp);
    assert!(st.id.starts_with("st-"));
}

#[test]
fn test_conversation_pattern_short_fingerprint() {
    let fp = "ab";
    let p = ConversationPattern::new(ConversationPatternType::ToolChain, fp);
    assert_eq!(p.id, "tc-ab");
}

#[test]
fn test_pattern_fingerprint_different_prefixes() {
    let fp1 = pattern_fingerprint("tool_chain", "data");
    let fp2 = pattern_fingerprint("error_recovery", "data");
    assert_ne!(fp1, fp2);
}

#[test]
fn test_extract_tool_chain_from_experiences() {
    let exps = vec![
        make_exp("read", true, 100),
        make_exp("edit", true, 200),
        make_exp("exec", true, 300),
    ];
    let chain = extract_tool_chain_from_experiences(&exps);
    assert!(chain.contains("read"));
    assert!(chain.contains("edit"));
    assert!(chain.contains("exec"));
}

#[test]
fn test_extract_conversation_patterns_zero_min_freq() {
    let exps = vec![make_exp("tool", true, 100)];
    let patterns = extract_conversation_patterns(&exps, 0);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_success_templates_conversation() {
    let exps: Vec<CollectedExperience> = (0..3)
        .flat_map(|i| {
            vec![
                make_exp_session("read", true, 100, &format!("sess-{}", i)),
                make_exp_session("write", true, 200, &format!("sess-{}", i)),
            ]
        })
        .collect();
    let patterns = detect_conversation_success_templates(&exps, 2);
    assert!(!patterns.is_empty());
    assert!(patterns[0].tool_chain.is_some());
    assert!(patterns[0].success_rate.unwrap() > 0.0);
}

#[test]
fn test_detect_tool_chains_below_min_freq() {
    let exps = vec![
        make_exp_session("tool_a", true, 100, "sess-1"),
        make_exp_session("tool_b", true, 100, "sess-1"),
    ];
    // Only 1 session, min_freq=2 should filter it out
    let patterns = detect_conversation_tool_chains(&exps, 2);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_error_recovery_same_tool_no_match() {
    let exps = vec![
        make_exp_session("tool_a", false, 100, "sess-1"),
        make_exp_session("tool_a", true, 100, "sess-1"),
    ];
    let patterns = detect_conversation_error_recovery(&exps, 1);
    // Same tool should not match
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_error_recovery_different_sessions_no_match() {
    let exps = vec![
        make_exp_session("tool_a", false, 100, "sess-1"),
        make_exp_session("tool_b", true, 100, "sess-2"),
    ];
    let patterns = detect_conversation_error_recovery(&exps, 1);
    // Different sessions should not match
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_efficiency_issues_empty() {
    let patterns = detect_conversation_efficiency_issues(&[], 1);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_success_templates_empty() {
    let patterns = detect_conversation_success_templates(&[], 1);
    assert!(patterns.is_empty());
}

#[test]
fn test_extract_patterns_tool_chain_threshold() {
    // 会话级语义：链频按跨会话聚合——同形链只出现 1 次（单会话）
    // 时过不了 min_freq=2 闸。
    let exps = vec![
        make_exp_session("rare_tool", true, 100, "only-session"),
        make_exp_session("rare_tool", true, 100, "only-session"),
    ];
    let patterns = extract_conversation_patterns(&exps, 2);
    assert!(
        !patterns
            .iter()
            .any(|p| p.pattern_type == ConversationPatternType::ToolChain)
    );
}

#[test]
fn test_pattern_sorted_by_confidence() {
    let exps: Vec<CollectedExperience> = (0..10)
        .flat_map(|i| {
            vec![
                make_exp_session("fast", true, 50, &format!("sess-{}", i)),
                make_exp_session("fast", true, 50, &format!("sess-{}", i)),
            ]
        })
        .collect();
    let patterns = extract_conversation_patterns(&exps, 2);
    for i in 1..patterns.len() {
        assert!(patterns[i - 1].confidence >= patterns[i].confidence);
    }
}

// --- Additional pattern tests ---

#[test]
fn test_pattern_type_equality() {
    // legacy PatternType 已删（单一来源 = ConversationPatternType）；
    // 等值/不等值语义由现类型承接。
    assert_eq!(
        ConversationPatternType::ToolChain,
        ConversationPatternType::ToolChain
    );
    assert_ne!(
        ConversationPatternType::ToolChain,
        ConversationPatternType::ErrorRecovery
    );
    assert_ne!(
        ConversationPatternType::EfficiencyIssue,
        ConversationPatternType::SuccessTemplate
    );
}

#[test]
fn test_conversation_pattern_type_ordering() {
    let types = [
        ConversationPatternType::ToolChain,
        ConversationPatternType::ErrorRecovery,
        ConversationPatternType::EfficiencyIssue,
        ConversationPatternType::SuccessTemplate,
    ];
    // Verify all produce distinct strings
    let strs: Vec<&str> = types.iter().map(|t| t.as_str()).collect();
    for i in 0..strs.len() {
        for j in (i + 1)..strs.len() {
            assert_ne!(strs[i], strs[j], "Pattern type strings should be unique");
        }
    }
}

#[test]
fn test_pattern_fingerprint_deterministic() {
    let fp1 = pattern_fingerprint("tool_chain", "a→b→c");
    let fp2 = pattern_fingerprint("tool_chain", "a→b→c");
    assert_eq!(fp1, fp2);
    // Verify it's a hex string
    assert!(fp1.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn test_pattern_fingerprint_empty_data() {
    let fp = pattern_fingerprint("test", "");
    assert!(!fp.is_empty());
}

#[test]
fn test_pattern_fingerprint_long_data() {
    let long_data: String = "x".repeat(10000);
    let fp = pattern_fingerprint("test", &long_data);
    assert!(!fp.is_empty());
}

#[test]
fn test_dedup_chain_string_order_sensitive() {
    let c1 = dedup_chain_string(&["a", "b", "c"]);
    let c2 = dedup_chain_string(&["c", "b", "a"]);
    assert_ne!(c1, c2);
}

#[test]
fn test_dedup_chain_string_single() {
    let c = dedup_chain_string(&["tool"]);
    assert_eq!(c, "tool");
}

#[test]
fn test_dedup_chain_string_empty() {
    let c = dedup_chain_string(&[]);
    assert!(c.is_empty());
}

#[test]
fn test_extract_tool_chain_from_experiences_preserves_order() {
    let exps = vec![
        make_exp("alpha", true, 100),
        make_exp("beta", true, 200),
        make_exp("gamma", true, 300),
    ];
    let chain = extract_tool_chain_from_experiences(&exps);
    assert!(chain.starts_with("alpha"));
    assert!(chain.contains("beta"));
    assert!(chain.ends_with("gamma"));
}

#[test]
fn test_extract_tool_chain_from_experiences_empty() {
    let chain = extract_tool_chain_from_experiences(&[]);
    assert!(chain.is_empty());
}

#[test]
fn test_conversation_pattern_default_values() {
    let p = ConversationPattern::new(ConversationPatternType::ToolChain, "abc123def456");
    assert_eq!(p.frequency, 0);
    assert_eq!(p.confidence, 0.0);
    assert!(p.first_seen.is_empty());
    assert!(p.last_seen.is_empty());
    assert!(p.tool_chain.is_none());
    assert!(p.avg_rounds.is_none());
    assert!(p.avg_duration_ms.is_none());
    assert!(p.success_rate.is_none());
    assert!(p.error_tool.is_none());
    assert!(p.recovery_tool.is_none());
    assert!(p.efficiency_score.is_none());
    assert!(p.description.is_empty());
}

#[test]
fn test_conversation_pattern_clone() {
    let mut p = ConversationPattern::new(ConversationPatternType::ErrorRecovery, "testfp123456");
    p.frequency = 5;
    p.confidence = 0.8;
    p.error_tool = Some("tool_a".into());
    let cloned = p.clone();
    assert_eq!(cloned.frequency, 5);
    assert_eq!(cloned.confidence, 0.8);
    assert_eq!(cloned.error_tool, Some("tool_a".into()));
}

#[test]
fn test_detect_tool_chains_single_session_below_min() {
    let exps = vec![
        make_exp_session("a", true, 100, "s1"),
        make_exp_session("b", true, 100, "s1"),
    ];
    let patterns = detect_conversation_tool_chains(&exps, 2);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_tool_chains_multiple_sessions_meets_min() {
    let exps: Vec<CollectedExperience> = (0..3)
        .flat_map(|i| {
            let s = format!("sess-{}", i);
            vec![
                make_exp_session("read", true, 100, &s),
                make_exp_session("write", true, 200, &s),
            ]
        })
        .collect();
    let patterns = detect_conversation_tool_chains(&exps, 2);
    assert!(!patterns.is_empty());
    let tc = &patterns[0];
    assert!(tc.tool_chain.is_some());
    assert!(tc.success_rate.is_some());
    assert!(tc.avg_rounds.is_some());
    assert!(tc.avg_duration_ms.is_some());
}

#[test]
fn test_detect_tool_chains_success_rate_calculation() {
    // 2 sessions with same chain, one fails
    let exps = vec![
        make_exp_session("read", true, 100, "s1"),
        make_exp_session("write", true, 100, "s1"),
        make_exp_session("read", false, 100, "s2"),
        make_exp_session("write", true, 100, "s2"),
    ];
    let patterns = detect_conversation_tool_chains(&exps, 2);
    assert!(!patterns.is_empty());
    // s2 has a failure so all_success=false, success_rate should be 0.5
    let sr = patterns[0].success_rate.unwrap();
    assert!((sr - 0.5).abs() < 0.01);
}

#[test]
fn test_detect_error_recovery_filters_same_tool() {
    let exps = vec![
        make_exp_session("tool_a", false, 100, "s1"),
        make_exp_session("tool_a", true, 100, "s1"), // same tool, skip
    ];
    let patterns = detect_conversation_error_recovery(&exps, 1);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_error_recovery_filters_different_session() {
    let exps = vec![
        make_exp_session("tool_a", false, 100, "s1"),
        make_exp_session("tool_b", true, 100, "s2"), // different session, skip
    ];
    let patterns = detect_conversation_error_recovery(&exps, 1);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_error_recovery_both_success_no_match() {
    let exps = vec![
        make_exp_session("tool_a", true, 100, "s1"),
        make_exp_session("tool_b", true, 100, "s1"),
    ];
    let patterns = detect_conversation_error_recovery(&exps, 1);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_error_recovery_both_failure_no_match() {
    let exps = vec![
        make_exp_session("tool_a", false, 100, "s1"),
        make_exp_session("tool_b", false, 100, "s1"),
    ];
    let patterns = detect_conversation_error_recovery(&exps, 1);
    assert!(patterns.is_empty());
}

/// 显式时间戳的经验构造器（配对测试需要跨会话确定性时序）。
fn exp_ts(tool: &str, success: bool, session: &str, ts: &str) -> CollectedExperience {
    CollectedExperience {
        experience: Experience {
            id: uuid::Uuid::new_v4().to_string(),
            tool_name: tool.into(),
            input_summary: "test".into(),
            output_summary: if success { "ok" } else { "err" }.into(),
            success,
            duration_ms: 100,
            timestamp: ts.into(),
            session_key: session.into(),
        },
        dedup_hash: format!("hash-{}-{}", tool, ts),
    }
}

/// BUG-20261114-017 回归锁：跨会话事件穿插在失败与恢复之间时，旧全局
/// windows(2) 让同会话 (失败,恢复) 对永不相邻 → 漏检。会话内配对修复后
/// 两组穿插的对都必须检出。
#[test]
fn test_detect_error_recovery_interleaved_sessions_still_pairs() {
    let exps = vec![
        // s1: a 失败 → b 恢复，中间被 s2 的两个事件穿插。
        exp_ts("a", false, "s1", "2026-01-01T00:00:01+08:00"),
        exp_ts("y", false, "s2", "2026-01-01T00:00:02+08:00"),
        exp_ts("b", true, "s1", "2026-01-01T00:00:03+08:00"),
        exp_ts("z", true, "s2", "2026-01-01T00:00:04+08:00"),
    ];
    let patterns = detect_conversation_error_recovery(&exps, 1);
    assert_eq!(
        patterns.len(),
        2,
        "both interleaved pairs must be found, got {:?}",
        patterns
    );
    let mut pairs: Vec<(String, String)> = patterns
        .iter()
        .map(|p| {
            (
                p.error_tool.clone().unwrap_or_default(),
                p.recovery_tool.clone().unwrap_or_default(),
            )
        })
        .collect();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![("a".into(), "b".into()), ("y".into(), "z".into())]
    );
}

/// BUG-20261114-018 回归锁：置信度 = 恢复覆盖率 hits / failures(error_tool)，
/// 不再恒 ≡ 1.0（旧实现 successes 与 count 同步自增）。4 次失败中 2 次被
/// b 恢复、2 次同工具重试自愈 → conf = 0.5（决策表 suggest 臂可达）。
#[test]
fn test_detect_error_recovery_confidence_is_recovery_coverage() {
    let exps = vec![
        // 2 次命中：a 失败 → b 恢复。
        exp_ts("a", false, "s1", "2026-01-01T00:00:01+08:00"),
        exp_ts("b", true, "s1", "2026-01-01T00:00:02+08:00"),
        exp_ts("a", false, "s2", "2026-01-01T00:00:03+08:00"),
        exp_ts("b", true, "s2", "2026-01-01T00:00:04+08:00"),
        // 2 次未命中：a 失败 → a 重试成功（同工具自愈，不计入 (a,b) 命中）。
        exp_ts("a", false, "s3", "2026-01-01T00:00:05+08:00"),
        exp_ts("a", true, "s3", "2026-01-01T00:00:06+08:00"),
        exp_ts("a", false, "s4", "2026-01-01T00:00:07+08:00"),
        exp_ts("a", true, "s4", "2026-01-01T00:00:08+08:00"),
    ];
    let patterns = detect_conversation_error_recovery(&exps, 2);
    assert_eq!(patterns.len(), 1);
    let p = &patterns[0];
    assert_eq!(p.error_tool.as_deref(), Some("a"));
    assert_eq!(p.recovery_tool.as_deref(), Some("b"));
    assert_eq!(p.frequency, 2);
    assert!(
        (p.confidence - 0.5).abs() < 1e-9,
        "coverage = 2 hits / 4 failures = 0.5, got {}",
        p.confidence
    );
    assert_eq!(p.success_rate, Some(p.confidence));
}

#[test]
fn test_detect_efficiency_issues_zero_global_avg() {
    // All durations are 0 => global avg = 0 => no patterns
    let exps: Vec<CollectedExperience> = (0..4)
        .map(|i| make_exp_session("tool", true, 0, &format!("s{}", i)))
        .collect();
    let patterns = detect_conversation_efficiency_issues(&exps, 1);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_efficiency_issues_no_slow_sessions() {
    // Sessions with avg duration <= 2x global avg should be filtered
    let exps = vec![
        make_exp_session("fast", true, 100, "s1"),
        make_exp_session("fast", true, 100, "s1"),
    ];
    let patterns = detect_conversation_efficiency_issues(&exps, 1);
    // avg = 100, threshold = 200, actual = 100, so no patterns
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_efficiency_issues_slow_session_detected() {
    // 数值钉（修复语义：效率分 = 1 - actual_rounds/(2×全局平均轮数)）。
    // 构造：3 个快会话（1 轮 @10ms）+ 1 个慢会话（2 轮 @1000ms）。
    // - global_avg_dur = 406 → 慢会话 avg 1000 > 2×406 ✓ 入选，快会话过滤；
    // - global_avg_rounds = 5/4 = 1.25，actual_rounds = 2；
    // - eff_score = 1 - 2/(2×1.25) = 0.2（旧丢变量公式 actual/2.0 → 0.0）。
    let mut exps = Vec::new();
    for i in 0..3 {
        exps.push(make_exp_session("fast", true, 10, &format!("fast-{}", i)));
    }
    exps.push(make_exp_session("slow", true, 1000, "slow-1"));
    exps.push(make_exp_session("slow", true, 1000, "slow-1"));

    let patterns = detect_conversation_efficiency_issues(&exps, 1);
    assert_eq!(patterns.len(), 1, "exactly the slow session qualifies");
    let p = &patterns[0];
    assert_eq!(p.pattern_type, ConversationPatternType::EfficiencyIssue);
    assert_eq!(p.avg_rounds, Some(2.0));
    // avg_duration_ms 按模式出现（会话）均值：单会话 total_dur=2000/count=1。
    assert_eq!(p.avg_duration_ms, Some(2000));
    assert!(
        (p.confidence - 0.2).abs() < 1e-9,
        "eff score must be 0.2 (rounds ratio form), got {}",
        p.confidence
    );
    assert_eq!(p.efficiency_score, Some(p.confidence));
}

#[test]
fn test_detect_success_templates_partial_success_excluded() {
    // Session with a failure should be excluded
    let exps = vec![
        make_exp_session("tool_a", true, 100, "s1"),
        make_exp_session("tool_b", false, 100, "s1"), // failure
    ];
    let patterns = detect_conversation_success_templates(&exps, 1);
    assert!(patterns.is_empty());
}

#[test]
fn test_detect_success_templates_all_success_included() {
    let exps: Vec<CollectedExperience> = (0..3)
        .flat_map(|i| {
            let s = format!("s{}", i);
            vec![
                make_exp_session("read", true, 50, &s),
                make_exp_session("write", true, 100, &s),
            ]
        })
        .collect();
    let patterns = detect_conversation_success_templates(&exps, 2);
    assert!(!patterns.is_empty());
    assert!(patterns[0].confidence > 0.0);
}

#[test]
fn test_extract_patterns_efficiency_with_high_duration() {
    // 会话级语义：9 快 1 慢（慢会话 avg 5000 > 2× 全局 1100）。
    let mut exps = Vec::new();
    for i in 0..9 {
        exps.push(make_exp_session(
            "normal",
            true,
            100,
            &format!("fast-{}", i),
        ));
    }
    exps.push(make_exp_session("slow", true, 5000, "slow-1"));
    exps.push(make_exp_session("slow", true, 5000, "slow-1"));
    let patterns = extract_conversation_patterns(&exps, 1);
    let eff_patterns: Vec<_> = patterns
        .iter()
        .filter(|p| p.pattern_type == ConversationPatternType::EfficiencyIssue)
        .collect();
    assert!(!eff_patterns.is_empty());
}

#[test]
fn test_extract_patterns_success_template_requires_perfect() {
    // 会话级语义：混入失败的经验 → 会话非全成功 → 不产 success_template。
    let exps = vec![
        make_exp_session("tool_a", true, 100, "mixed-1"),
        make_exp_session("tool_a", true, 100, "mixed-1"),
        make_exp_session("tool_a", true, 100, "mixed-1"),
        make_exp_session("tool_a", false, 100, "mixed-1"),
        // 对照组：全成功会话照常产出（防断言假阳性）
        make_exp_session("tool_a", true, 100, "pure-1"),
        make_exp_session("tool_a", true, 100, "pure-2"),
    ];
    let patterns = extract_conversation_patterns(&exps, 2);
    assert!(!patterns.iter().any(
        |p| p.pattern_type == ConversationPatternType::SuccessTemplate
            && p.tool_chain.as_deref() == Some("tool_a\u{2192}tool_a\u{2192}tool_a\u{2192}tool_a")
    ));
}

#[test]
fn test_extract_patterns_error_recovery_mixed() {
    // 会话级语义：同工具恢复不构成恢复链（须不同工具）；跨会话
    // 重复 flaky 失败 → fixer 成功 ≥2 次才产出。
    let exps = vec![
        make_exp_session("flaky", false, 100, "s1"),
        make_exp_session("fixer", true, 100, "s1"),
        make_exp_session("flaky", false, 100, "s2"),
        make_exp_session("fixer", true, 100, "s2"),
    ];
    let patterns = extract_conversation_patterns(&exps, 2);
    let er: Vec<_> = patterns
        .iter()
        .filter(|p| p.pattern_type == ConversationPatternType::ErrorRecovery)
        .collect();
    assert_eq!(er.len(), 1);
    assert_eq!(er[0].error_tool.as_deref(), Some("flaky"));
    assert_eq!(er[0].recovery_tool.as_deref(), Some("fixer"));
}

#[test]
fn test_conversation_pattern_id_format_all_types() {
    let fp = "abcdefghijklmnop";
    let tc = ConversationPattern::new(ConversationPatternType::ToolChain, fp);
    assert!(tc.id.starts_with("tc-"));
    let er = ConversationPattern::new(ConversationPatternType::ErrorRecovery, fp);
    assert!(er.id.starts_with("er-"));
    let ef = ConversationPattern::new(ConversationPatternType::EfficiencyIssue, fp);
    assert!(ef.id.starts_with("ef-"));
    let st = ConversationPattern::new(ConversationPatternType::SuccessTemplate, fp);
    assert!(st.id.starts_with("st-"));
}

#[test]
fn test_pattern_fingerprint_sha256_length() {
    let fp = pattern_fingerprint("prefix", "data");
    // SHA256 produces 64 hex characters
    assert_eq!(fp.len(), 64);
}

#[test]
fn test_extract_conversation_patterns_returns_combined() {
    // Create experiences that trigger multiple pattern types
    let mut exps = Vec::new();
    // Tool chains across sessions
    for i in 0..5 {
        let s = format!("sess-{}", i);
        exps.push(make_exp_session("read", true, 100, &s));
        exps.push(make_exp_session("write", true, 100, &s));
    }
    // Error recovery
    exps.push(make_exp_session("fail_tool", false, 100, "err-1"));
    exps.push(make_exp_session("recover_tool", true, 100, "err-1"));
    exps.push(make_exp_session("fail_tool", false, 100, "err-2"));
    exps.push(make_exp_session("recover_tool", true, 100, "err-2"));

    let patterns = extract_conversation_patterns(&exps, 2);
    assert!(!patterns.is_empty());
    // Should contain at least tool_chain and error_recovery patterns
    //（err-1/err-2 两会话满足 min_freq=2，error_recovery 是确定性产出——
    // 旧版注释承诺两种类型但只断言了 tool_chain 一半）。
    let types: std::collections::HashSet<&str> =
        patterns.iter().map(|p| p.pattern_type.as_str()).collect();
    assert!(types.contains("tool_chain"), "types: {types:?}");
    assert!(
        types.contains("error_recovery"),
        "2 fail→recover sessions must yield error_recovery, types: {types:?}"
    );
}

// ---- coverage batch ---- (quality-hardening goal 冲刺)

#[test]
fn test_s8_detect_conversation_efficiency_issues_full_paths() {
    fn exp_full(tool: &str, duration: u64, session: &str, ts: &str) -> CollectedExperience {
        CollectedExperience {
            experience: Experience {
                id: uuid::Uuid::new_v4().to_string(),
                tool_name: tool.into(),
                input_summary: "test".into(),
                output_summary: "ok".into(),
                success: true,
                duration_ms: duration,
                timestamp: ts.into(),
                session_key: session.into(),
            },
            dedup_hash: format!("hash-{}-{}", tool, ts),
        }
    }

    let mut exps = Vec::new();
    // 10 fast single-exp sessions (drive the global average down).
    for i in 0..10 {
        exps.push(exp_full(
            "fast",
            10,
            &format!("fast-{}", i),
            "2026-01-01T00:00:05+08:00",
        ));
    }
    // 3 slow single-exp sessions with the SAME chain ("slow") → same
    // fingerprint, count 3; distinct timestamps so both the first_seen
    // (older) and last_seen (newer) update branches can be taken depending
    // on hash iteration order.
    exps.push(exp_full("slow", 1000, "s1", "2026-01-01T00:00:10+08:00"));
    exps.push(exp_full("slow", 1000, "s2", "2026-01-01T00:00:20+08:00"));
    exps.push(exp_full("slow", 1000, "s3", "2026-01-01T00:00:30+08:00"));
    // 1 slow session with a 4-long chain → skipped by the len > 3 guard.
    for i in 0..4 {
        exps.push(exp_full(
            "slow",
            1000,
            "s4",
            &format!("2026-01-01T00:00:4{}+08:00", i),
        ));
    }
    // global avg = (10*10 + 7*1000) / 17 ≈ 417.6 → 2x ≈ 835 < 1000, so all
    // slow sessions qualify; fast sessions are skipped by the 2x filter.

    // HashMap iteration order is random per call: re-run enough times that
    // both timestamp comparison directions inside the merge get exercised.
    for _ in 0..40 {
        let patterns = detect_conversation_efficiency_issues(&exps, 3);
        assert_eq!(patterns.len(), 1);
        let p = &patterns[0];
        assert_eq!(p.pattern_type, ConversationPatternType::EfficiencyIssue);
        assert_eq!(p.frequency, 3);
        assert!(p.efficiency_score.is_some());
        assert_eq!(p.tool_chain.as_deref(), Some("slow"));
        assert!(p.description.contains("Efficiency issue"));
        assert!(p.avg_duration_ms.is_some());
        assert!(p.avg_rounds.is_some());
        // first_seen must be the oldest of the three, last_seen the newest.
        assert_eq!(p.first_seen, "2026-01-01T00:00:10+08:00");
        assert_eq!(p.last_seen, "2026-01-01T00:00:30+08:00");
    }
}

// ---- Wave 2 ----

/// A session with a single experience cannot form a chain: the `exps.len() < 2`
/// guard skips it, so no conversation tool-chain pattern is emitted.
#[test]
fn test_s8_tool_chains_single_experience_session_skipped() {
    let single = vec![make_exp_session("solo_tool", true, 100, "solo-session")];
    let patterns = detect_conversation_tool_chains(&single, 1);
    assert!(patterns.is_empty(), "patterns: {:?}", patterns.len());

    // Sanity: the same tool repeated in one session DOES form a chain.
    let pair = vec![
        make_exp_session("duo_tool", true, 100, "duo-session"),
        make_exp_session("duo_tool", true, 100, "duo-session"),
    ];
    let patterns = detect_conversation_tool_chains(&pair, 1);
    assert_eq!(patterns.len(), 1);
    assert_eq!(patterns[0].frequency, 1);
}

// ---- BUG-20261117-064 回归 ----

/// 带 timestamp 的经验构造（BUG-20261117-064 回归专用）。
fn make_exp_ts(tool: &str, success: bool, ts: &str, session: &str) -> CollectedExperience {
    CollectedExperience {
        experience: Experience {
            id: uuid::Uuid::new_v4().to_string(),
            tool_name: tool.into(),
            input_summary: "test".into(),
            output_summary: if success { "ok" } else { "err" }.into(),
            success,
            duration_ms: 100,
            timestamp: ts.into(),
            session_key: session.into(),
        },
        dedup_hash: format!("hash-{}", tool),
    }
}

/// BUG-20261117-064：同会话跨 offset 形态的失败→恢复配对按真实时刻序。
/// 失败(tool_a)在 00:00Z（"09:00+09:00"），恢复(tool_b 成功)在 00:30Z
/// （"08:30+08:00"）——真实顺序为失败→恢复。裸字典序会把 "08:30+08:00"
/// 排前（成功在前、失败在后），配对消失 → 检测器漏报恢复链。
#[test]
fn test_bug_20261117_064_error_recovery_pairs_by_instant_order() {
    let exps = vec![
        make_exp_ts("tool_a", false, "2026-11-17T09:00:00+09:00", "sess-x"), // 00:00Z 失败
        make_exp_ts("tool_b", true, "2026-11-17T08:30:00+08:00", "sess-x"),  // 00:30Z 恢复
    ];
    let patterns = extract_conversation_patterns(&exps, 1);
    assert!(
        patterns
            .iter()
            .any(|p| p.pattern_type == ConversationPatternType::ErrorRecovery),
        "失败(00:00Z)→成功(00:30Z) 应配成恢复链；裸字面序会把失败排到成功之后致配对消失"
    );
}

/// BUG-20261117-064：first_seen 取真实更早时刻，不被字面序误导。
/// 同形链 read→write 出现两次：s1 链首 = 00:00Z（"09:00+09:00"），s2 链首
/// = 00:30Z（"08:30+08:00"）。裸字符串取最小会错选 s2（"08:30…" 字面更小），
/// 解析后比较正确选 s1（00:00Z 更早）。
#[test]
fn test_bug_20261117_064_first_seen_tracks_instant_across_offsets() {
    let exps = vec![
        make_exp_ts("file_read", true, "2026-11-17T09:00:00+09:00", "s1"),
        make_exp_ts("file_write", true, "2026-11-17T09:00:05+09:00", "s1"),
        make_exp_ts("file_read", true, "2026-11-17T08:30:00+08:00", "s2"),
        make_exp_ts("file_write", true, "2026-11-17T08:30:05+08:00", "s2"),
    ];
    let patterns = extract_conversation_patterns(&exps, 2);
    let chain = patterns
        .iter()
        .find(|p| p.pattern_type == ConversationPatternType::ToolChain)
        .expect("tool chain pattern expected");
    assert!(
        chain.first_seen.starts_with("2026-11-17T09:00"),
        "first_seen 应为真实更早的 00:00Z 条目（09:00+09:00），实际: {}",
        chain.first_seen
    );
}

// BUG-20261230-002 回归钉：检测器聚合底座是 HashMap（迭代序进程随机），
// 全成功链 confidence 恒 1.0 平局必须按 id 升序决胜，输出顺序逐进程确定。
#[test]
fn test_extract_patterns_confidence_ties_sorted_by_id() {
    let sessions = ["s0", "s1", "s2", "s3", "s4"];
    let mut exps = Vec::new();
    for (i, s) in sessions.iter().enumerate() {
        let ts = |n: usize| format!("2026-01-01T00:00:{:02}+08:00", i * 10 + n);
        // 两条不同链（alpha*/zeta* 前缀），各跨 5 会话全成功 → confidence 均 1.0。
        for (t1, base) in [("alpha_chain", 0usize), ("zeta_chain", 3usize)] {
            exps.push(exp_ts(t1, true, s, &ts(base)));
            exps.push(exp_ts("mid", true, s, &ts(base + 1)));
        }
    }
    let patterns = extract_conversation_patterns(&exps, 5);
    let tied: Vec<&ConversationPattern> = patterns
        .iter()
        .filter(|p| (p.confidence - 1.0).abs() < 1e-9)
        .collect();
    assert!(
        tied.len() >= 2,
        "至少两条 confidence=1.0 的模式，实际 {}",
        tied.len()
    );
    let ids: Vec<&str> = tied.iter().map(|p| p.id.as_str()).collect();
    for w in ids.windows(2) {
        assert!(
            w[0] <= w[1],
            "confidence 平局必须按 id 升序，实际 {:?}",
            ids
        );
    }
}
