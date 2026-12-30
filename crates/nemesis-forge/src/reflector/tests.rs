use super::*;
use crate::types::CollectedExperience;
use crate::types::Experience;

fn make_collected(tool: &str, input: &str, success: bool, duration_ms: u64) -> CollectedExperience {
    let hash = Collector::dedup_hash(tool, &serde_json::json!({"input": input}));
    let exp = Experience {
        id: uuid::Uuid::new_v4().to_string(),
        tool_name: tool.into(),
        input_summary: input.into(),
        output_summary: if success { "ok".into() } else { "err".into() },
        success,
        duration_ms,
        timestamp: "2026-04-29T00:00:00Z".into(),
        session_key: "sess-test".into(),
    };
    CollectedExperience {
        experience: exp,
        dedup_hash: hash,
    }
}

// Need Collector for dedup_hash
use crate::collector::Collector;

/// 构造一条真轨迹（A1 缺陷整改批次：analyze_traces/reflect 改读
/// build_conversation_traces 产物——ConversationTrace，不再拿
/// experiences 冒充会话级统计）。`total_rounds` = llm_turn 事件数。
fn make_conversation_trace(
    rounds: u32,
    steps: &[(&str, bool, i64)],
) -> crate::monitor::ConversationTrace {
    let now = chrono::Local::now().to_rfc3339();
    crate::monitor::ConversationTrace {
        start_time: now.clone(),
        total_rounds: rounds,
        duration_ms: steps.iter().map(|s| s.2).sum(),
        tool_steps: steps
            .iter()
            .map(|(name, ok, dur)| crate::monitor::ToolStep {
                tool_name: name.to_string(),
                ok: *ok,
                duration_ms: *dur,
                ts: now.clone(),
            })
            .collect(),
        signals: vec![],
        round_ts: Vec::new(),
    }
}

#[test]
fn test_analyze_empty() {
    let reflector = Reflector::new();
    let stats = reflector.analyze(&[]);
    assert_eq!(stats.total_count, 0);
    assert_eq!(stats.success_count, 0);
    assert!(stats.tool_counts.is_empty());
}

#[test]
fn test_analyze_mixed_experiences() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("file_read", "a.txt", true, 50),
        make_collected("file_read", "b.txt", true, 60),
        make_collected("file_write", "c.txt", false, 200),
        make_collected("file_write", "d.txt", false, 300),
        make_collected("file_write", "e.txt", false, 250),
    ];
    let stats = reflector.analyze(&experiences);
    assert_eq!(stats.total_count, 5);
    assert_eq!(stats.success_count, 2);
    assert_eq!(stats.failure_count, 3);
    assert_eq!(stats.tool_counts.len(), 2);

    let fr = &stats.tool_counts["file_read"];
    assert_eq!(fr.count, 2);
    assert_eq!(fr.success_count, 2);

    let fw = &stats.tool_counts["file_write"];
    assert_eq!(fw.count, 3);
    assert_eq!(fw.success_count, 0);
}

#[test]
fn test_generate_reflection_with_low_success_tool() {
    let reflector = Reflector::new();
    let mut experiences = Vec::new();
    for i in 0..5 {
        experiences.push(make_collected(
            "flaky_tool",
            &format!("input-{}", i),
            false,
            6000,
        ));
    }
    experiences.push(make_collected("stable_tool", "ok", true, 100));

    let reflection = reflector.generate_reflection(&experiences);

    assert!(!reflection.insights.is_empty());
    // Check patterns embedded in statistics JSON
    let patterns = reflection
        .statistics
        .get("patterns")
        .and_then(|v| v.as_array())
        .unwrap();
    assert!(
        patterns
            .iter()
            .any(|p| p.as_str().unwrap().contains("flaky_tool"))
    );
    assert!(
        reflection
            .recommendations
            .iter()
            .any(|r| r.contains("flaky_tool"))
    );
}

#[test]
fn test_statistical_analysis() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("tool_a", "input1", true, 100),
        make_collected("tool_a", "input2", true, 150),
        make_collected("tool_a", "input3", false, 200),
        make_collected("tool_b", "input1", true, 50),
    ];

    let stats = reflector.statistical_analysis(&experiences);
    assert_eq!(stats.total_records, 4);
    assert_eq!(stats.unique_patterns, 2);
    assert_eq!(stats.top_patterns.len(), 2);
    assert_eq!(stats.tool_frequency["tool_a"], 3);
    assert_eq!(stats.tool_frequency["tool_b"], 1);
}

#[test]
fn test_analyze_traces() {
    let reflector = Reflector::new();
    let traces = vec![make_conversation_trace(
        2,
        &[
            ("read", true, 50),
            ("edit", true, 100),
            ("exec", false, 200),
            ("read", true, 60),
            ("edit", true, 120),
            ("exec", true, 180),
        ],
    )];

    let trace_stats = reflector.analyze_traces(&traces, None);
    assert_eq!(trace_stats.total_traces, 1);
    // eligible = 含 ≥1 llm_turn → 本轨迹 rounds=2 进分母
    assert_eq!(trace_stats.traces_with_rounds, 1);
    assert!((trace_stats.avg_rounds - 2.0).abs() < 1e-9);
    // avg_tool_calls_per_round = 6 步 / 2 轮 = 3.0
    assert!((trace_stats.avg_tool_calls_per_round - 3.0).abs() < 1e-9);
    // 步级时长池化：(50+100+200+60+120+180)/6 = 118
    assert_eq!(trace_stats.avg_duration_ms, 118);
    // exec 失败 1 步（工具总步数 ≥2 且 errors>0）→ retry_patterns 命中
    assert!(!trace_stats.retry_patterns.is_empty());
    assert_eq!(trace_stats.retry_patterns[0].tool_name, "exec");
    assert_eq!(trace_stats.retry_patterns[0].error_count, 1);
    assert!((trace_stats.retry_patterns[0].success_rate - 0.5).abs() < 1e-9);
}

#[test]
fn test_analyze_traces_with_learning_cycle() {
    let reflector = Reflector::new();
    let traces = vec![make_conversation_trace(
        1,
        &[("tool_a", true, 100), ("tool_b", true, 200)],
    )];

    let cycle = nemesis_types::forge::LearningCycle {
        id: "lc-123".to_string(),
        started_at: chrono::Local::now().to_rfc3339(),
        completed_at: None,
        patterns_found: 3,
        actions_taken: 1,
        status: nemesis_types::forge::CycleStatus::Completed,
    };

    let trace_stats = reflector.analyze_traces(&traces, Some(&cycle));
    assert_eq!(
        trace_stats.signal_summary.get("learning_patterns_found"),
        Some(&3)
    );
    assert_eq!(
        trace_stats.signal_summary.get("learning_actions_taken"),
        Some(&1)
    );
}

#[test]
fn test_reflect_full_cycle() {
    let reflector = Reflector::with_cluster();
    let experiences = vec![
        make_collected("tool_a", "input1", true, 100),
        make_collected("tool_b", "input2", false, 200),
    ];

    let traces = vec![make_conversation_trace(1, &[("tool_a", true, 100)])];
    let report = reflector.reflect(&experiences, &traces, None, "today", "all", &[], &[]);
    assert_eq!(report.period, "today");
    assert_eq!(report.focus, "all");
    assert!(report.stats.total_records > 0);
    assert!(report.trace_stats.is_some());
}

#[test]
fn test_reflect_empty() {
    let reflector = Reflector::new();
    let report = reflector.reflect(&[], &[], None, "week", "skill", &[], &[]);
    assert_eq!(report.stats.total_records, 0);
    assert!(report.trace_stats.is_none());
}

#[test]
fn test_generate_suggestion() {
    let reflector = Reflector::new();
    assert!(
        reflector
            .generate_suggestion(10, 0.95)
            .contains("High frequency")
    );
    assert!(
        reflector
            .generate_suggestion(3, 0.8)
            .contains("Stable pattern")
    );
    assert!(
        reflector
            .generate_suggestion(5, 0.5)
            .contains("failure modes")
    );
    // count < 5, success_rate >= 0.9 but count check comes first and fails
    // So it falls through to success_rate >= 0.7 => "Stable pattern"
    assert!(
        reflector
            .generate_suggestion(2, 0.85)
            .contains("Stable pattern")
    );
    // count < 5, success_rate < 0.7 => "Review failure modes"
    assert!(
        reflector
            .generate_suggestion(2, 0.5)
            .contains("failure modes")
    );
}

// ----- Disk operation tests -----

#[test]
fn test_write_report() {
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("reflections"));

    let report = ReflectionReport {
        date: "2026-05-01".to_string(),
        period: "today".to_string(),
        focus: "all".to_string(),
        stats: ReflectionStats {
            total_records: 5,
            unique_patterns: 2,
            avg_success_rate: 0.8,
            top_patterns: vec![PatternInsight {
                tool_name: "file_read".to_string(),
                count: 5,
                avg_duration_ms: 100,
                success_rate: 1.0,
                suggestion: "Stable".to_string(),
            }],
            low_success: vec![],
            tool_frequency: HashMap::new(),
        },
        llm_insights: None,
        trace_stats: None,
        learning_cycle: None,
        learning_enabled: None,
        user_lessons: Vec::new(),
        veto_notes: Vec::new(),
    };

    let path = reflector.write_report(&report).unwrap();
    assert!(path.exists());
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("reflection_2026-05-01")
    );

    // Verify content
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("# Reflection Report: 2026-05-01"));
    assert!(content.contains("file_read"));
}

#[test]
fn test_write_report_no_dir_configured() {
    let reflector = Reflector::new();
    let report = ReflectionReport {
        date: "2026-05-01".to_string(),
        period: "today".to_string(),
        focus: "all".to_string(),
        stats: ReflectionStats::default(),
        llm_insights: None,
        trace_stats: None,
        learning_cycle: None,
        learning_enabled: None,
        user_lessons: Vec::new(),
        veto_notes: Vec::new(),
    };
    let result = reflector.write_report(&report);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not configured"));
}

#[test]
fn test_cleanup_reports() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();

    // Create an "old" file with a known modification time in the past.
    // We use filetime::set_file_mtime to control the mtime precisely.
    let old_path = ref_dir.join("reflection_2026-03-01_120000.md");
    std::fs::write(&old_path, "old report").unwrap();

    // Set modification time to 31 days ago
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(31 * 24 * 3600);
    let ft = filetime::FileTime::from_system_time(old_time);
    filetime::set_file_mtime(&old_path, ft).unwrap();

    // Create a "new" file (current time = not old)
    let new_path = ref_dir.join("reflection_2026-05-01_120000.md");
    std::fs::write(&new_path, "new report").unwrap();

    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let deleted = reflector.cleanup_reports(30);
    assert_eq!(deleted, 1);
    assert!(!old_path.exists());
    assert!(new_path.exists());
}

#[test]
fn test_cleanup_reports_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("reflections"));
    let deleted = reflector.cleanup_reports(30);
    assert_eq!(deleted, 0);
}

#[test]
fn test_get_latest_report() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();

    // Create two report files
    let report1 = ref_dir.join("reflection_2026-04-28_120000.md");
    std::fs::write(&report1, "report 1").unwrap();

    // Small delay to ensure different mtime
    std::thread::sleep(std::time::Duration::from_millis(50));

    let report2 = ref_dir.join("reflection_2026-04-29_120000.md");
    std::fs::write(&report2, "report 2").unwrap();

    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let latest = reflector.get_latest_report();
    assert!(latest.is_some());
    assert_eq!(latest.unwrap(), report2);
}

#[test]
fn test_get_latest_report_empty() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();

    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    assert!(reflector.get_latest_report().is_none());
}

#[test]
fn test_get_latest_report_no_dir() {
    let reflector = Reflector::new();
    assert!(reflector.get_latest_report().is_none());
}

#[test]
fn test_resolve_period() {
    let today = Reflector::resolve_period("today");
    assert!(today.is_some());
    let today_val = today.unwrap();
    assert!(today_val.contains("T00:00:00"));

    let week = Reflector::resolve_period("week");
    assert!(week.is_some());

    let all = Reflector::resolve_period("all");
    assert!(all.is_none());

    let unknown = Reflector::resolve_period("unknown");
    assert!(unknown.is_some()); // defaults to today
}

#[test]
fn test_filter_by_period() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("tool_a", "old", true, 100),
        make_collected("tool_b", "new", true, 200),
    ];

    let filtered = reflector.filter_by_period(&experiences, "all");
    assert_eq!(filtered.len(), 2);

    let filtered = reflector.filter_by_period(&experiences, "today");
    // 夹具时间戳固定 （make_collected），已永久处于过去；"today"
    // 截止点 = 本地今天零点 → 两条必然被过滤。旧版只跑不断言——「可能过滤
    // 可能不过滤」的注释写于尚可能是今天时，现已确定性成立。
    assert!(
        filtered.is_empty(),
        "2026-04-29 fixture timestamps must fall outside today's window, got {}",
        filtered.len()
    );
}

#[test]
fn test_filter_by_focus() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("file_read", "a", true, 100),
        make_collected("file_write", "b", true, 200),
        make_collected("file_read", "c", true, 300),
    ];

    let all = reflector.filter_by_focus(&experiences, "all");
    assert_eq!(all.len(), 3);

    let all_empty = reflector.filter_by_focus(&experiences, "");
    assert_eq!(all_empty.len(), 3);

    let only_read = reflector.filter_by_focus(&experiences, "file_read");
    assert_eq!(only_read.len(), 2);

    let only_write = reflector.filter_by_focus(&experiences, "file_write");
    assert_eq!(only_write.len(), 1);
}

// --- Additional reflector tests ---

#[test]
fn test_analyze_single_tool_all_success() {
    let reflector = Reflector::new();
    let experiences: Vec<CollectedExperience> = (0..5)
        .map(|i| make_collected("perfect_tool", &format!("input-{}", i), true, 100))
        .collect();
    let stats = reflector.analyze(&experiences);
    assert_eq!(stats.total_count, 5);
    assert_eq!(stats.success_count, 5);
    assert_eq!(stats.failure_count, 0);
    assert_eq!(stats.tool_counts.len(), 1);
    let ts = &stats.tool_counts["perfect_tool"];
    assert_eq!(ts.count, 5);
    assert_eq!(ts.success_count, 5);
}

#[test]
fn test_analyze_single_tool_all_failures() {
    let reflector = Reflector::new();
    let experiences: Vec<CollectedExperience> = (0..3)
        .map(|i| make_collected("broken_tool", &format!("input-{}", i), false, 500))
        .collect();
    let stats = reflector.analyze(&experiences);
    assert_eq!(stats.total_count, 3);
    assert_eq!(stats.success_count, 0);
    assert_eq!(stats.failure_count, 3);
}

#[test]
fn test_analyze_mixed_durations() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("fast", "a", true, 10),
        make_collected("fast", "b", true, 20),
        make_collected("slow", "c", true, 5000),
        make_collected("slow", "d", true, 6000),
    ];
    let stats = reflector.analyze(&experiences);
    assert_eq!(stats.tool_counts.len(), 2);
    let fast = &stats.tool_counts["fast"];
    let slow = &stats.tool_counts["slow"];
    assert!(fast.avg_duration_ms < slow.avg_duration_ms);
}

#[test]
fn test_statistical_analysis_empty() {
    let reflector = Reflector::new();
    let stats = reflector.statistical_analysis(&[]);
    assert_eq!(stats.total_records, 0);
    assert_eq!(stats.unique_patterns, 0);
    assert!(stats.top_patterns.is_empty());
    assert!(stats.low_success.is_empty());
}

#[test]
fn test_statistical_analysis_success_rate() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("tool", "a", true, 100),
        make_collected("tool", "b", true, 100),
    ];
    let stats = reflector.statistical_analysis(&experiences);
    assert!((stats.avg_success_rate - 1.0).abs() < 0.01);
}

#[test]
fn test_statistical_analysis_low_success_detection() {
    let reflector = Reflector::new();
    let mut experiences = Vec::new();
    // 3 failures, 1 success = 25% success rate for flaky_tool
    for i in 0..3 {
        experiences.push(make_collected(
            "flaky_tool",
            &format!("f-{}", i),
            false,
            100,
        ));
    }
    experiences.push(make_collected("flaky_tool", "s-1", true, 100));
    let stats = reflector.statistical_analysis(&experiences);
    assert_eq!(stats.low_success.len(), 1);
    assert_eq!(stats.low_success[0].tool_name, "flaky_tool");
    assert!(stats.low_success[0].suggestion.contains("failure"));
}

#[test]
fn test_statistical_analysis_top_patterns_sorted_by_count() {
    let reflector = Reflector::new();
    let mut experiences = Vec::new();
    for _ in 0..10 {
        experiences.push(make_collected("popular", "x", true, 50));
    }
    for _ in 0..5 {
        experiences.push(make_collected("moderate", "x", true, 50));
    }
    for _ in 0..2 {
        experiences.push(make_collected("rare", "x", true, 50));
    }
    let stats = reflector.statistical_analysis(&experiences);
    assert!(stats.top_patterns.len() >= 2);
    assert!(stats.top_patterns[0].count >= stats.top_patterns[1].count);
}

#[test]
fn test_reflect_with_learning_cycle() {
    let reflector = Reflector::with_cluster();
    let experiences = vec![make_collected("tool_a", "input1", true, 100)];
    let cycle = nemesis_types::forge::LearningCycle {
        id: "lc-test".into(),
        started_at: chrono::Local::now().to_rfc3339(),
        completed_at: Some(chrono::Local::now().to_rfc3339()),
        patterns_found: 5,
        actions_taken: 2,
        status: nemesis_types::forge::CycleStatus::Completed,
    };
    let report = reflector.reflect(&experiences, &[], Some(&cycle), "today", "all", &[], &[]);
    assert!(report.learning_cycle.is_some());
    assert_eq!(report.learning_cycle.unwrap().patterns_found, 5);
}

#[test]
fn test_reflect_with_trace_stats() {
    let reflector = Reflector::with_cluster();
    let experiences = vec![
        make_collected("tool_a", "input", true, 100),
        make_collected("tool_b", "input", true, 200),
    ];
    let traces = vec![make_conversation_trace(2, &[("tool_a", true, 100)])];
    let report = reflector.reflect(&experiences, &traces, None, "week", "all", &[], &[]);
    assert!(report.trace_stats.is_some());
    let ts = report.trace_stats.unwrap();
    assert!(ts.total_traces > 0);
    // A1 真指标：learning_enabled 默认 None（由调用方按运行时旗标回填）
    assert!(report.learning_enabled.is_none());
}

#[test]
fn test_reflect_report_structure() {
    let reflector = Reflector::new();
    let experiences = vec![make_collected("tool", "input", true, 100)];
    let report = reflector.reflect(&experiences, &[], None, "today", "all", &[], &[]);
    assert!(!report.date.is_empty());
    assert_eq!(report.period, "today");
    assert_eq!(report.focus, "all");
    assert!(report.llm_insights.is_none());
}

#[test]
fn test_analyze_traces_empty() {
    let reflector = Reflector::new();
    let trace_stats = reflector.analyze_traces(&[], None);
    assert_eq!(trace_stats.total_traces, 0);
    assert_eq!(trace_stats.avg_duration_ms, 0);
}

#[test]
fn test_analyze_traces_multiple_sessions() {
    let reflector = Reflector::new();
    // A1 缺陷整改批次：analyze_traces 消费真轨迹——3 条轨迹 = 3 会话。
    // 其中 1 条为旧轨迹（rounds=0，未发 llm_turn）→ eligible 只算 2 条，
    // traces_with_rounds 差值诚实反映。
    let traces = vec![
        make_conversation_trace(1, &[("tool_a", true, 100)]),
        make_conversation_trace(2, &[("tool_a", true, 100), ("tool_b", true, 100)]),
        make_conversation_trace(0, &[("tool_c", true, 50)]),
    ];
    let trace_stats = reflector.analyze_traces(&traces, None);
    assert_eq!(trace_stats.total_traces, 3);
    assert_eq!(trace_stats.traces_with_rounds, 2);
    // eligible 均值：(1 + 2) / 2 = 1.5
    assert!((trace_stats.avg_rounds - 1.5).abs() < 1e-9);
}

#[test]
fn test_generate_suggestion_boundary_values() {
    let reflector = Reflector::new();
    // count=5, rate=0.9 -> High frequency
    assert!(
        reflector
            .generate_suggestion(5, 0.9)
            .contains("High frequency")
    );
    // count=4, rate=0.9 -> Stable (count < 5)
    assert!(reflector.generate_suggestion(4, 0.9).contains("Stable"));
    // count=10, rate=0.7 -> Stable
    assert!(reflector.generate_suggestion(10, 0.7).contains("Stable"));
    // count=10, rate=0.69 -> Review failure
    assert!(reflector.generate_suggestion(10, 0.69).contains("failure"));
}

#[test]
fn test_write_report_with_llm_insights() {
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("reflections"));
    let report = ReflectionReport {
        date: "2026-05-01".into(),
        period: "today".into(),
        focus: "all".into(),
        stats: ReflectionStats::default(),
        llm_insights: Some("AI detected efficiency issues".into()),
        trace_stats: None,
        learning_cycle: None,
        learning_enabled: None,
        user_lessons: Vec::new(),
        veto_notes: Vec::new(),
    };
    let path = reflector.write_report(&report).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("LLM Insights"));
    assert!(content.contains("AI detected efficiency issues"));
}

#[test]
fn test_write_report_with_trace_stats() {
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("reflections"));
    let report = ReflectionReport {
        date: "2026-05-01".into(),
        period: "today".into(),
        focus: "all".into(),
        stats: ReflectionStats::default(),
        llm_insights: None,
        trace_stats: Some(TraceStats {
            total_traces: 10,
            traces_with_rounds: 10,
            avg_rounds: 5.0,
            avg_tool_calls_per_round: 3.0,
            avg_duration_ms: 500,
            tool_chain_patterns: vec![],
            retry_patterns: vec![],
            signal_summary: HashMap::new(),
        }),
        learning_cycle: None,
        learning_enabled: None,
        user_lessons: Vec::new(),
        veto_notes: Vec::new(),
    };
    let path = reflector.write_report(&report).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("Trace Analysis"));
    assert!(content.contains("10"));
}

#[test]
fn test_cleanup_reports_result_ok() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let result = reflector.cleanup_reports_result(30);
    assert!(result.is_ok());
}

#[test]
fn test_cleanup_reports_result_no_dir() {
    let reflector = Reflector::new();
    let result = reflector.cleanup_reports_result(30);
    assert!(result.is_err());
}

#[test]
fn test_get_latest_report_content_no_reports() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let result = reflector.get_latest_report_content();
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("no reflection"));
}

#[test]
fn test_get_latest_report_content_with_report() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    let report_path = ref_dir.join("reflection_2026-05-01_120000.md");
    std::fs::write(&report_path, "# Test Report").unwrap();
    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let content = reflector.get_latest_report_content().unwrap();
    assert!(content.contains("Test Report"));
}

#[test]
fn test_merge_remote_reflections_empty() {
    let reflector = Reflector::new();
    let result = reflector.merge_remote_reflections(&[], &[]);
    assert!(result.local_patterns.is_empty());
    assert!(result.remote_patterns.is_empty());
    assert!(result.merged_patterns.is_empty());
}

#[test]
fn test_merge_remote_reflections_local_only() {
    let reflector = Reflector::new();
    let experiences = vec![make_collected("local_tool", "input", true, 100)];
    let result = reflector.merge_remote_reflections(&[], &experiences);
    assert!(!result.local_patterns.is_empty());
    assert!(result.remote_patterns.is_empty());
}

#[test]
fn test_merge_remote_reflections_from_file() {
    let dir = tempfile::tempdir().unwrap();
    let report_path = dir.path().join("remote_report.md");
    let report_content = "# Report\n| read_file | 10 |\n| write_file | 5 |\n";
    std::fs::write(&report_path, report_content).unwrap();

    let reflector = Reflector::new();
    let result = reflector.merge_remote_reflections(&[report_path], &[]);
    assert!(!result.remote_patterns.is_empty());
    assert!(
        result
            .unique_remote_tools
            .contains(&"read_file".to_string())
            || result
                .unique_remote_tools
                .contains(&"write_file".to_string())
    );
}

/// BUG-20261125-078 回归锁：merge_remote_reflections 的输出列表必须按
/// 工具名字典序确定——remote_tool_freq 是 HashMap，无序迭代 =
/// remote_patterns/unique_remote_tools/merged_patterns 报告行序随重启洗牌。
#[test]
fn test_merge_remote_reflections_remote_patterns_sorted() {
    let dir = tempfile::tempdir().unwrap();
    let report_path = dir.path().join("remote_report.md");
    // 乱序工具名 + 逆序计数（防「恰好按计数排序」假绿）。
    let report_content =
        "# Report\n| ztool | 30 |\n| atool | 10 |\n| mtool | 20 |\n| btool | 40 |\n";
    std::fs::write(&report_path, report_content).unwrap();

    let reflector = Reflector::new();
    let result = reflector.merge_remote_reflections(&[report_path], &[]);
    let names: Vec<&str> = result
        .remote_patterns
        .iter()
        .map(|p| p.tool_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["atool", "btool", "mtool", "ztool"],
        "remote_patterns 必须按工具名升序"
    );
    let unique: Vec<&str> = result
        .unique_remote_tools
        .iter()
        .map(|s| s.as_str())
        .collect();
    assert_eq!(
        unique,
        vec!["atool", "btool", "mtool", "ztool"],
        "unique_remote_tools 必须按工具名升序"
    );
    let merged: Vec<&str> = result
        .merged_patterns
        .iter()
        .map(|p| p.tool_name.as_str())
        .collect();
    assert_eq!(
        merged,
        vec!["atool", "btool", "mtool", "ztool"],
        "空本地态时 merged_patterns 必须与 remote 同序"
    );
}

#[test]
fn test_resolve_period_defaults_to_today() {
    let result = Reflector::resolve_period("custom_period");
    assert!(result.is_some());
    let today = Reflector::resolve_period("today");
    assert_eq!(result, today);
}

#[test]
fn test_reflection_stats_default() {
    let stats = ReflectionStats::default();
    assert_eq!(stats.total_records, 0);
    assert_eq!(stats.unique_patterns, 0);
    assert_eq!(stats.avg_success_rate, 0.0);
    assert!(stats.top_patterns.is_empty());
    assert!(stats.low_success.is_empty());
    assert!(stats.tool_frequency.is_empty());
}

#[test]
fn test_trace_stats_default() {
    let stats = TraceStats::default();
    assert_eq!(stats.total_traces, 0);
    // A1 真指标缺省态：eligible=0，效率均值为 0 而非假分
    assert_eq!(stats.traces_with_rounds, 0);
    assert_eq!(stats.avg_rounds, 0.0);
    assert_eq!(stats.avg_tool_calls_per_round, 0.0);
    assert_eq!(stats.avg_duration_ms, 0);
    assert!(stats.tool_chain_patterns.is_empty());
    assert!(stats.retry_patterns.is_empty());
    assert!(stats.signal_summary.is_empty());
}

#[test]
fn test_filter_by_focus_nonexistent_tool() {
    let reflector = Reflector::new();
    let experiences = vec![make_collected("tool_a", "input", true, 100)];
    let filtered = reflector.filter_by_focus(&experiences, "nonexistent");
    assert!(filtered.is_empty());
}

#[test]
fn test_reflector_default() {
    let reflector = Reflector::default();
    let stats = reflector.analyze(&[]);
    assert_eq!(stats.total_count, 0);
}

#[test]
fn test_get_latest_report_content_no_dir() {
    let reflector = Reflector::new();
    let result = reflector.get_latest_report_content();
    assert!(result.is_err());
}

#[test]
fn test_get_latest_report_from_dir() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::write(
        ref_dir.join("reflection_2026-05-01_120000.md"),
        "# Report 1",
    )
    .unwrap();
    std::fs::write(
        ref_dir.join("reflection_2026-05-02_120000.md"),
        "# Report 2",
    )
    .unwrap();
    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let latest = reflector.get_latest_report();
    assert!(latest.is_some());
}

#[test]
fn test_get_latest_report_content_from_dir() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::write(
        ref_dir.join("reflection_2026-05-01_120000.md"),
        "# Report content here",
    )
    .unwrap();
    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let content = reflector.get_latest_report_content();
    assert!(content.is_ok());
    assert!(content.unwrap().contains("Report content here"));
}

#[test]
fn test_cleanup_reports_empty_dir_2() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let deleted = reflector.cleanup_reports(30);
    assert_eq!(deleted, 0);
}

#[test]
fn test_cleanup_reports_no_dir() {
    let reflector = Reflector::new();
    let deleted = reflector.cleanup_reports(30);
    assert_eq!(deleted, 0);
}

#[test]
fn test_resolve_period_all() {
    let result = Reflector::resolve_period("all");
    assert!(result.is_none());
}

#[test]
fn test_resolve_period_week() {
    let result = Reflector::resolve_period("week");
    assert!(result.is_some());
}

#[test]
fn test_resolve_period_today() {
    let result = Reflector::resolve_period("today");
    assert!(result.is_some());
}

#[test]
fn test_resolve_period_today_carries_local_offset() {
    // 修复钉：today 截止点必须带**真实本地偏移**（旧实现 naive.and_utc()
    // 误贴 +00:00，东八区实际截到昨天 16:00）。断言偏移秒数 == 本机 Local
    // 偏移（UTC 机器上两者同为 0，钉不误伤；非 UTC 机器上回退旧行为必红）。
    let cutoff = Reflector::resolve_period("today").expect("today cutoff");
    let parsed =
        chrono::DateTime::parse_from_rfc3339(&cutoff).expect("cutoff must parse as RFC3339");
    let local_off = chrono::Local::now().offset().local_minus_utc();
    assert_eq!(
        parsed.offset().local_minus_utc(),
        local_off,
        "cutoff offset {cutoff} must be local ({local_off}s), not forced UTC"
    );
    // 且时刻就是本地今天零点：换回本地时区后日期 == 今天、时钟 00:00。
    let local = parsed.with_timezone(&chrono::Local);
    assert_eq!(local.date_naive(), chrono::Local::now().date_naive());
    assert_eq!(local.format("%H:%M:%S").to_string(), "00:00:00");
}

#[test]
fn test_filter_by_period_all() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("tool", "a", true, 100),
        make_collected("tool", "b", false, 200),
    ];
    let filtered = reflector.filter_by_period(&experiences, "all");
    assert_eq!(filtered.len(), 2);
}

#[test]
fn test_filter_by_focus_all() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("tool_a", "a", true, 100),
        make_collected("tool_b", "b", false, 200),
    ];
    let filtered = reflector.filter_by_focus(&experiences, "all");
    assert_eq!(filtered.len(), 2);
}

#[test]
fn test_filter_by_focus_empty() {
    let reflector = Reflector::new();
    let experiences = vec![make_collected("tool_a", "a", true, 100)];
    let filtered = reflector.filter_by_focus(&experiences, "");
    assert_eq!(filtered.len(), 1);
}

#[test]
fn test_set_cluster_enabled() {
    let mut reflector = Reflector::new();
    reflector.set_cluster_enabled(true);
    // No crash, field updated
}

#[test]
fn test_set_reflections_dir() {
    let mut reflector = Reflector::new();
    reflector.set_reflections_dir(PathBuf::from("/tmp/test"));
    // No crash, field updated
}

#[test]
fn test_with_cluster_and_dir() {
    let reflector = Reflector::with_cluster_and_dir(PathBuf::from("/tmp/test"));
    let report = reflector.reflect(&[], &[], None, "today", "all", &[], &[]);
    assert_eq!(report.period, "today");
}

#[test]
fn test_analyze_mixed_success_failure() {
    let reflector = Reflector::new();
    let mut experiences = Vec::new();
    for _ in 0..3 {
        experiences.push(make_collected("slow_tool", "x", false, 10000));
    }
    experiences.push(make_collected("slow_tool", "y", true, 9000));
    let stats = reflector.analyze(&experiences);
    assert_eq!(stats.total_count, 4);
    assert_eq!(stats.success_count, 1);
    assert_eq!(stats.failure_count, 3);
    let ts = stats.tool_counts.get("slow_tool").unwrap();
    assert_eq!(ts.count, 4);
    assert_eq!(ts.success_count, 1);
}

#[test]
fn test_generate_reflection_slow_tool_pattern() {
    let reflector = Reflector::new();
    let mut experiences = Vec::new();
    for _ in 0..3 {
        experiences.push(make_collected("very_slow_tool", "x", true, 8000));
    }
    let reflection = reflector.generate_reflection(&experiences);
    // Should mention slow tool in insights or recommendations
    let all_text = reflection.insights.join(" ") + &reflection.recommendations.join(" ");
    assert!(all_text.contains("slow") || all_text.contains("Slow") || all_text.contains("optimiz"));
}

#[test]
fn test_generate_reflection_frequent_tool_pattern() {
    let reflector = Reflector::new();
    let mut experiences = Vec::new();
    for _ in 0..6 {
        experiences.push(make_collected("popular_tool", "x", true, 100));
    }
    let reflection = reflector.generate_reflection(&experiences);
    // count>=5 触发「frequently used」pattern（generate_reflection 的
    // per-tool 分支），落在 statistics["patterns"] 数组里。旧版只断言
    // insights 非空——用例名钉的行为（高频工具 pattern）完全没被验证。
    let patterns: Vec<String> = reflection
        .statistics
        .get("patterns")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        patterns
            .iter()
            .any(|p| p.contains("popular_tool") && p.contains("frequently used")),
        "6-call tool must produce a 'frequently used' pattern, got {patterns:?}"
    );
}

#[test]
fn test_generate_reflection_below_80_percent() {
    let reflector = Reflector::new();
    let mut experiences = Vec::new();
    for i in 0..5 {
        experiences.push(make_collected("tool", &format!("f-{}", i), false, 100));
    }
    for i in 0..2 {
        experiences.push(make_collected("tool", &format!("s-{}", i), true, 100));
    }
    let reflection = reflector.generate_reflection(&experiences);
    let recs = reflection
        .recommendations
        .iter()
        .any(|r| r.contains("80%") || r.contains("below"));
    assert!(recs);
}

#[test]
fn test_analyze_traces_with_tool_chains() {
    let reflector = Reflector::new();
    // 6 步连续轨迹（tool_0→tool_1→tool_2 循环）→ 3 连续步滑窗产出链模式
    let traces = vec![make_conversation_trace(
        2,
        &[
            ("tool_0", true, 100),
            ("tool_1", true, 100),
            ("tool_2", true, 100),
            ("tool_0", true, 100),
            ("tool_1", true, 100),
            ("tool_2", true, 100),
        ],
    )];
    let trace_stats = reflector.analyze_traces(&traces, None);
    assert_eq!(trace_stats.total_traces, 1);
    assert!(!trace_stats.tool_chain_patterns.is_empty());
    assert!(
        trace_stats
            .tool_chain_patterns
            .iter()
            .any(|c| c.chain == "tool_0->tool_1->tool_2")
    );
}

#[test]
fn test_analyze_traces_with_retry_patterns() {
    let reflector = Reflector::new();
    // 同一轨迹内 2 步同工具、1 失败 → retry pattern（total≥2 且 errors>0）
    let traces = vec![make_conversation_trace(
        1,
        &[("retry_tool", false, 100), ("retry_tool", true, 100)],
    )];
    let trace_stats = reflector.analyze_traces(&traces, None);
    assert_eq!(trace_stats.retry_patterns.len(), 1);
    assert_eq!(trace_stats.retry_patterns[0].tool_name, "retry_tool");
    assert_eq!(trace_stats.retry_patterns[0].error_count, 1);
    assert!((trace_stats.retry_patterns[0].success_rate - 0.5).abs() < 1e-9);
}

#[test]
fn test_write_report_with_low_success_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("reflections"));
    let report = ReflectionReport {
        date: "2026-05-01".into(),
        period: "today".into(),
        focus: "all".into(),
        stats: ReflectionStats {
            total_records: 10,
            unique_patterns: 2,
            avg_success_rate: 0.5,
            top_patterns: vec![],
            low_success: vec![PatternInsight {
                tool_name: "failing_tool".into(),
                count: 5,
                avg_duration_ms: 200,
                success_rate: 0.2,
                suggestion: "Fix it".into(),
            }],
            tool_frequency: HashMap::new(),
        },
        llm_insights: None,
        trace_stats: None,
        learning_cycle: None,
        learning_enabled: None,
        user_lessons: Vec::new(),
        veto_notes: Vec::new(),
    };
    let path = reflector.write_report(&report).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("Low Success"));
    assert!(content.contains("failing_tool"));
}

#[test]
fn test_write_report_with_top_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("reflections"));
    let report = ReflectionReport {
        date: "2026-05-01".into(),
        period: "today".into(),
        focus: "all".into(),
        stats: ReflectionStats {
            total_records: 10,
            unique_patterns: 1,
            avg_success_rate: 0.9,
            top_patterns: vec![PatternInsight {
                tool_name: "read_file".into(),
                count: 8,
                avg_duration_ms: 50,
                success_rate: 1.0,
                suggestion: "Good".into(),
            }],
            low_success: vec![],
            tool_frequency: HashMap::new(),
        },
        llm_insights: None,
        trace_stats: None,
        learning_cycle: None,
        learning_enabled: None,
        user_lessons: Vec::new(),
        veto_notes: Vec::new(),
    };
    let path = reflector.write_report(&report).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("Top Patterns"));
    assert!(content.contains("read_file"));
}

// BUG-20261230-025：落盘反思报告的记录行（标题 / Period / Focus 元信息、
// 模式 / 链 / 教训 bullet）只折行——工具名含模型幻觉出的未知名、链与教训
// 为自由文本、Period 取自 experience.timestamp 前 19 字节（store 文件可
// 手改），换行会把一条 bullet 拆成多条伪造记录或伪造章节；LLM 洞察是
// 段落正文，保留原样。
#[test]
fn test_write_report_folds_newlines_in_record_lines() {
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("reflections"));
    let insight = |tool: &str| PatternInsight {
        tool_name: tool.into(),
        count: 3,
        avg_duration_ms: 20,
        success_rate: 0.5,
        suggestion: "s".into(),
    };
    let report = ReflectionReport {
        date: "2026-05-01".into(),
        period: "today\n**Period 伪造:** x".into(),
        focus: "all\n**Focus 伪造:** x".into(),
        stats: ReflectionStats {
            total_records: 6,
            unique_patterns: 2,
            avg_success_rate: 0.5,
            top_patterns: vec![insight("hallucinated_tool\n- 伪造统计行")],
            low_success: vec![insight("failing\r\ntool")],
            tool_frequency: HashMap::new(),
        },
        llm_insights: Some("洞察第一行\n洞察第二行".into()),
        trace_stats: Some(TraceStats {
            total_traces: 2,
            traces_with_rounds: 2,
            avg_rounds: 2.0,
            avg_tool_calls_per_round: 3.0,
            avg_duration_ms: 500,
            tool_chain_patterns: vec![ToolChainPattern {
                chain: "read_file ->\nwrite_file".into(),
                count: 2,
                avg_rounds: 1.5,
                success_rate: 1.0,
            }],
            retry_patterns: vec![RetryPattern {
                tool_name: "exec\n## 伪造章节".into(),
                error_count: 4,
                success_rate: 0.25,
            }],
            signal_summary: HashMap::new(),
        }),
        learning_cycle: None,
        learning_enabled: None,
        user_lessons: vec!["教训一\n- 伪造教训".into()],
        veto_notes: Vec::new(),
    };
    let path = reflector.write_report(&report).unwrap();
    let md = std::fs::read_to_string(&path).unwrap();
    // 元信息行：Period / Focus 折行，伪造加粗元信息不得成为独立行。
    assert!(
        md.contains("**Period:** today **Period 伪造:** x\n\n"),
        "{md}"
    );
    assert!(md.contains("**Focus:** all **Focus 伪造:** x\n\n"), "{md}");
    assert_eq!(
        md.lines().filter(|l| l.starts_with("**Period")).count(),
        1,
        "{md}"
    );
    assert_eq!(
        md.lines().filter(|l| l.starts_with("**Focus")).count(),
        1,
        "{md}"
    );
    assert!(
        md.contains("- **hallucinated_tool - 伪造统计行**: 3 uses, 50% success, 20ms avg\n"),
        "{md}"
    );
    assert!(
        md.contains("- **failing  tool**: 50% success over 3 calls\n"),
        "{md}"
    );
    assert!(
        md.contains("- `read_file -> write_file` ×2, 100% success, 1.5 rounds avg\n"),
        "{md}"
    );
    assert!(
        md.contains("- **exec ## 伪造章节**: 4 failed steps, 25% success overall\n"),
        "{md}"
    );
    assert!(md.contains("\n- 教训一 - 伪造教训\n"), "{md}");
    assert!(
        !md.contains("\n- 伪造统计行") && !md.contains("\n- 伪造教训"),
        "{md}"
    );
    assert_eq!(
        md.lines().filter(|l| l.starts_with("## ")).count(),
        4,
        "章节数守恒: {md}"
    );
    // 段落正文（LLM 洞察）保留换行。
    assert!(
        md.contains("## LLM Insights\n\n洞察第一行\n洞察第二行\n"),
        "{md}"
    );
    // 标题行：date 进文件名（带换行在 Windows 上写盘必败），折行断言直调
    // 渲染函数——不经过 write_report。
    let forged = ReflectionReport {
        date: "2026-05-01\n# 伪造标题".into(),
        ..report.clone()
    };
    let md = reflector.format_report_markdown(&forged);
    assert!(
        md.contains("# Reflection Report: 2026-05-01 # 伪造标题\n\n"),
        "{md}"
    );
    assert_eq!(
        md.lines().filter(|l| l.starts_with("# ")).count(),
        1,
        "一级标题守恒: {md}"
    );
}

#[test]
fn test_cleanup_reports_result_no_dir_configured() {
    let reflector = Reflector::new();
    let result = reflector.cleanup_reports_result(30);
    assert!(result.is_err());
}

#[test]
fn test_cleanup_reports_result_nonexistent_dir() {
    // tempdir 内的不存在目录（Windows 上裸 `/nonexistent/...` 解析到盘根）。
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("nonexistent"));
    let result = reflector.cleanup_reports_result(30);
    assert!(result.is_ok());
}

#[test]
fn test_merge_remote_reflections_empty_reports() {
    let reflector = Reflector::new();
    let experiences = vec![make_collected("tool_a", "x", true, 100)];
    let merged = reflector.merge_remote_reflections(&[], &experiences);
    assert!(merged.remote_patterns.is_empty());
    assert!(merged.common_tools.is_empty());
    assert!(merged.unique_remote_tools.is_empty());
}

#[test]
fn test_merge_remote_reflections_with_report_file() {
    let dir = tempfile::tempdir().unwrap();
    let report_path = dir.path().join("remote_report.md");
    let report_content = "# Remote Report\n\n| read_file | 10 |\n| write_file | 5 |\n";
    std::fs::write(&report_path, report_content).unwrap();
    let reflector = Reflector::new();
    let experiences = vec![make_collected("read_file", "x", true, 100)];
    let merged = reflector.merge_remote_reflections(&[report_path], &experiences);
    // read_file 本地也在场（top_patterns 取前 10、无准入阈值）→ common_tools；
    // write_file 仅远端 → unique_remote_tools。两侧判定都是确定性的，旧版
    // 用 || 只要任一命中就过——单侧分桶回归不会红。
    assert!(
        merged.common_tools.contains_key("read_file"),
        "read_file must land in common_tools (local + remote), got {:?}",
        merged.common_tools
    );
    assert!(
        merged.unique_remote_tools.iter().any(|t| t == "write_file"),
        "write_file must land in unique_remote_tools, got {:?}",
        merged.unique_remote_tools
    );
}

#[test]
fn test_merge_remote_reflections_no_local() {
    let reflector = Reflector::new();
    let merged = reflector.merge_remote_reflections(&[], &[]);
    assert!(merged.local_patterns.is_empty());
    assert!(merged.merged_patterns.is_empty());
}

#[test]
fn test_llm_caller_accessors() {
    let reflector = Reflector::new();
    {
        let caller = reflector.llm_caller();
        assert!(caller.is_none());
    }
}

// --- Additional coverage tests ---

#[test]
fn test_analyze_traces_coverage_empty() {
    let reflector = Reflector::new();
    let stats = reflector.analyze_traces(&[], None);
    assert_eq!(stats.total_traces, 0);
}

#[test]
fn test_analyze_traces_coverage_single() {
    let reflector = Reflector::new();
    let traces = vec![make_conversation_trace(1, &[("tool_a", true, 100)])];
    let stats = reflector.analyze_traces(&traces, None);
    assert_eq!(stats.total_traces, 1);
    assert_eq!(stats.avg_duration_ms, 100);
    assert_eq!(stats.traces_with_rounds, 1);
}

#[test]
fn test_analyze_traces_coverage_multiple() {
    let reflector = Reflector::new();
    let traces = vec![
        make_conversation_trace(1, &[("tool_a", true, 100)]),
        make_conversation_trace(1, &[("tool_b", true, 200)]),
        make_conversation_trace(1, &[("tool_c", false, 300)]),
    ];
    let stats = reflector.analyze_traces(&traces, None);
    assert_eq!(stats.total_traces, 3);
    // 步级时长池化：(100+200+300)/3
    assert_eq!(stats.avg_duration_ms, 200);
    // tool_c 失败 1 步（总步数 1 < 2 → 不入 retry_patterns；
    // 该闸在 1250 处 retries 用例专门验证）
    assert!(stats.retry_patterns.is_empty());
}

#[test]
fn test_analyze_traces_coverage_retries() {
    let reflector = Reflector::new();
    let traces = vec![make_conversation_trace(
        1,
        &[
            ("tool_a", false, 100),
            ("tool_a", false, 100),
            ("tool_a", true, 100),
        ],
    )];
    let stats = reflector.analyze_traces(&traces, None);
    assert_eq!(stats.retry_patterns.len(), 1);
    assert_eq!(stats.retry_patterns[0].tool_name, "tool_a");
    // errors=2 / total=3 → success_rate 1/3
    assert_eq!(stats.retry_patterns[0].error_count, 2);
    assert!((stats.retry_patterns[0].success_rate - 1.0 / 3.0).abs() < 1e-9);
}

#[test]
fn test_analyze_traces_coverage_chains() {
    let reflector = Reflector::new();
    // 3 连续步滑窗：单轨迹内 read→write→read→write→read 产出链模式
    let traces = vec![make_conversation_trace(
        3,
        &[
            ("read", true, 50),
            ("write", true, 50),
            ("read", true, 50),
            ("write", true, 50),
            ("read", true, 50),
        ],
    )];
    let stats = reflector.analyze_traces(&traces, None);
    assert!(stats.total_traces > 0);
    assert!(stats.traces_with_rounds > 0);
    assert!(!stats.tool_chain_patterns.is_empty());
    // 链型 avg_rounds = 该轨迹真实 llm_turn 数（A2：不再伪造 count）
    assert!((stats.tool_chain_patterns[0].avg_rounds - 3.0).abs() < 1e-9);
    // 全 ok 窗口 → success_rate 1.0
    assert!((stats.tool_chain_patterns[0].success_rate - 1.0).abs() < 1e-9);
}

#[test]
fn test_analyze_traces_coverage_low_freq() {
    let reflector = Reflector::new();
    // 短轨迹（<3 步）不进链滑窗；但 trace 计数与 retry 闸照常工作
    let traces = vec![
        make_conversation_trace(1, &[("a", true, 50)]),
        make_conversation_trace(1, &[("b", false, 50), ("b", true, 50)]),
    ];
    let stats = reflector.analyze_traces(&traces, None);
    assert_eq!(stats.total_traces, 2);
    assert!(stats.tool_chain_patterns.is_empty());
    assert_eq!(stats.retry_patterns.len(), 1);
}

#[test]
fn test_write_report_with_tool_frequency() {
    let dir = tempfile::tempdir().unwrap();
    let reflector = Reflector::with_reflections_dir(dir.path().join("reflections"));

    let mut tool_frequency = HashMap::new();
    tool_frequency.insert("read_file".into(), 15);
    tool_frequency.insert("write_file".into(), 8);

    let report = ReflectionReport {
        date: "2026-05-01".into(),
        period: "today".into(),
        focus: "all".into(),
        stats: ReflectionStats {
            total_records: 23,
            unique_patterns: 2,
            avg_success_rate: 0.92,
            top_patterns: vec![],
            low_success: vec![],
            tool_frequency,
        },
        llm_insights: None,
        trace_stats: None,
        learning_cycle: None,
        learning_enabled: None,
        user_lessons: Vec::new(),
        veto_notes: Vec::new(),
    };
    let path = reflector.write_report(&report).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("23")); // total_records
    assert!(content.contains("92.0%")); // avg_success_rate
}

#[test]
fn test_cleanup_reports_keeps_recent() {
    let dir = tempfile::tempdir().unwrap();
    let reflections_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&reflections_dir).unwrap();

    // Create a recent report
    let recent_name = format!("{}.md", chrono::Local::now().format("%Y%m%d"));
    std::fs::write(reflections_dir.join(&recent_name), "recent report").unwrap();

    let reflector = Reflector::with_reflections_dir(reflections_dir);
    let result = reflector.cleanup_reports_result(30);
    assert!(result.is_ok());

    // Verify file still exists
    assert!(dir.path().join("reflections").join(&recent_name).exists());
}

#[test]
fn test_merge_remote_reflections_unreadable_file() {
    let reflector = Reflector::new();
    let experiences = vec![make_collected("tool_a", "x", true, 100)];
    // Non-existent file path (inside a tempdir; bare "/nonexistent/..." hits
    // the drive root on Windows) should be handled gracefully
    let dir = tempfile::tempdir().unwrap();
    let merged =
        reflector.merge_remote_reflections(&[dir.path().join("nonexistent.md")], &experiences);
    // 读不到的报告=跳过：远端侧空；本地 pattern 原样保留（tool_a 必进
    // top_patterns 前 10）。旧版 `remote_patterns.is_empty() || merged.is_empty()`
    // 左臂恒真、右臂恒假——纯凑数的永真断言。
    assert!(
        merged.remote_patterns.is_empty(),
        "unreadable report must yield no remote patterns, got {:?}",
        merged.remote_patterns
    );
    assert!(
        merged
            .merged_patterns
            .iter()
            .any(|p| p.tool_name == "tool_a"),
        "local patterns must survive the merge, got {:?}",
        merged.merged_patterns
    );
}

// --- reflect_with_llm (Stage 4 LLM) coverage ---

struct ReflectorOkLLM;
#[async_trait::async_trait]
impl crate::reflector_llm::LLMCaller for ReflectorOkLLM {
    async fn chat(
        &self,
        _system_prompt: &str,
        _user_prompt: &str,
        _max_tokens: Option<i64>,
    ) -> Result<String, String> {
        Ok("- insight one\n- insight two".to_string())
    }
}

struct ReflectorErrLLM;
#[async_trait::async_trait]
impl crate::reflector_llm::LLMCaller for ReflectorErrLLM {
    async fn chat(
        &self,
        _system_prompt: &str,
        _user_prompt: &str,
        _max_tokens: Option<i64>,
    ) -> Result<String, String> {
        Err("LLM service unavailable".to_string())
    }
}

#[tokio::test]
async fn test_reflect_with_llm_ok_provider_sets_insights() {
    let reflector = Reflector::new();
    reflector.set_provider(std::sync::Arc::new(ReflectorOkLLM));

    let experiences = vec![
        make_collected("file_read", "a.txt", true, 50),
        make_collected("file_read", "b.txt", false, 150),
    ];
    let report = reflector
        .reflect_with_llm(&experiences, &[], &[], None, "today", "all", None, &[], &[])
        .await;

    let insights = report.llm_insights.expect("insights must be set on Ok");
    assert!(insights.contains("insight one"));
    assert!(insights.contains("insight two"));
}

#[tokio::test]
async fn test_reflect_with_llm_error_provider_keeps_none() {
    let reflector = Reflector::new();
    reflector.set_provider(std::sync::Arc::new(ReflectorErrLLM));

    let experiences = vec![make_collected("exec", "ls", true, 20)];
    let report = reflector
        .reflect_with_llm(&experiences, &[], &[], None, "today", "all", None, &[], &[])
        .await;

    assert!(
        report.llm_insights.is_none(),
        "Err response must skip insights"
    );
    // Sync stages still produced stats.
    assert_eq!(report.stats.total_records, 1);
}

#[tokio::test]
async fn test_reflect_with_llm_no_provider_none() {
    let reflector = Reflector::new();

    let experiences = vec![make_collected("grep", "pattern", true, 10)];
    let report = reflector
        .reflect_with_llm(&experiences, &[], &[], None, "today", "all", None, &[], &[])
        .await;

    assert!(report.llm_insights.is_none());
}

// ---- coverage batch ---- (quality-hardening goal 冲刺)

#[test]
fn test_s8_generate_reflection_evaluates_tracing_fields() {
    let _guard = crate::test_support::quiet_trace_guard();
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("tool_a", "x", true, 50),
        make_collected("tool_a", "y", false, 80),
    ];
    let reflection = reflector.generate_reflection(&experiences);
    assert!(!reflection.insights.is_empty());
}

#[tokio::test]
async fn test_s8_reflect_with_llm_ok_evaluates_tracing_fields() {
    let _guard = crate::test_support::quiet_trace_guard();
    let reflector = Reflector::new();
    reflector.set_provider(std::sync::Arc::new(ReflectorOkLLM));
    let experiences = vec![make_collected("file_read", "a.txt", true, 50)];
    let report = reflector
        .reflect_with_llm(&experiences, &[], &[], None, "today", "all", None, &[], &[])
        .await;
    assert!(report.llm_insights.is_some());
}

/// max_tokens 透传断言（aux 治理）：reflect_with_llm 的预算参数
/// 原样抵达 LLMCaller（生产调用方传 AUX_FORGE_MAX_TOKENS，思考系模型防烧穿）。
#[tokio::test]
async fn test_reflect_with_llm_passes_max_tokens_to_caller() {
    struct CaptureLLM(std::sync::Mutex<Option<Option<i64>>>);
    #[async_trait::async_trait]
    impl crate::reflector_llm::LLMCaller for CaptureLLM {
        async fn chat(
            &self,
            _system_prompt: &str,
            _user_prompt: &str,
            max_tokens: Option<i64>,
        ) -> Result<String, String> {
            *self.0.lock().unwrap() = Some(max_tokens);
            Ok("- ok".to_string())
        }
    }
    let capture = std::sync::Arc::new(CaptureLLM(std::sync::Mutex::new(None)));
    let reflector = Reflector::new();
    reflector.set_provider(capture.clone());
    let experiences = vec![make_collected("exec", "ls", true, 20)];
    let report = reflector
        .reflect_with_llm(
            &experiences,
            &[],
            &[],
            None,
            "today",
            "all",
            Some(crate::reflector_llm::AUX_FORGE_MAX_TOKENS),
            &[],
            &[],
        )
        .await;
    assert!(report.llm_insights.is_some());
    assert_eq!(
        *capture.0.lock().unwrap(),
        Some(Some(crate::reflector_llm::AUX_FORGE_MAX_TOKENS))
    );
}

#[test]
fn test_s8_cleanup_reports_skips_dirs_and_non_md_files() {
    let _guard = crate::test_support::quiet_trace_guard();
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();

    // A subdirectory entry → is_file() false → skipped.
    std::fs::create_dir_all(ref_dir.join("subdir")).unwrap();

    // A stale non-markdown file → extension gate skips it.
    let txt = ref_dir.join("notes.txt");
    std::fs::write(&txt, "not a report").unwrap();

    // An old markdown report → deleted.
    let old_md = ref_dir.join("reflection_old.md");
    std::fs::write(&old_md, "old").unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 24 * 3600);
    filetime::set_file_mtime(&old_md, filetime::FileTime::from_system_time(old_time)).unwrap();

    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let deleted = reflector.cleanup_reports(30);
    assert_eq!(deleted, 1);
    assert!(!old_md.exists());
    assert!(txt.exists());
    assert!(ref_dir.join("subdir").exists());

    // get_latest_report on the remaining entries (txt + subdir) → None.
    assert!(reflector.get_latest_report().is_none());
}

#[test]
fn test_s8_get_latest_report_picks_newest_md_ignoring_others() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::create_dir_all(ref_dir.join("nested")).unwrap();
    std::fs::write(ref_dir.join("ignore.txt"), "x").unwrap();

    let older = ref_dir.join("a.md");
    std::fs::write(&older, "older").unwrap();
    let newer = ref_dir.join("b.md");
    std::fs::write(&newer, "newer").unwrap();
    // Make b.md strictly newer than a.md.
    let fut = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    filetime::set_file_mtime(&newer, filetime::FileTime::from_system_time(fut)).unwrap();

    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let latest = reflector.get_latest_report().expect("must find md");
    assert_eq!(latest.file_name().unwrap(), "b.md");
    let content = reflector.get_latest_report_content().unwrap();
    assert_eq!(content, "newer");
}

// 锁定文件"删不掉"的前提是 Windows share_mode(0) 独占句柄语义；Linux 上
// 打开中的 fd 不阻止 unlink（无可移植等价物），测试前提不成立 → 整测
// cfg(windows) 门控（Linux 首跑暴露）。
#[cfg(windows)]
#[test]
fn test_s8_cleanup_reports_result_locked_file_reports_error() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::create_dir_all(ref_dir.join("subdir")).unwrap();

    // Old md file held open by this process: on Windows an open handle
    // (opened without FILE_SHARE_DELETE) makes remove_file fail.
    let old_md = ref_dir.join("reflection_locked.md");
    std::fs::write(&old_md, "locked").unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 24 * 3600);
    filetime::set_file_mtime(&old_md, filetime::FileTime::from_system_time(old_time)).unwrap();
    let _handle = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0) // no share_delete -> remove_file fails
            .open(&old_md)
            .unwrap()
    };

    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    let result = reflector.cleanup_reports_result(30);
    match result {
        Err(msg) => {
            assert!(msg.contains("errors during cleanup"), "got: {}", msg);
            assert!(msg.contains("reflection_locked.md"));
        }
        Ok(()) => panic!("expected deletion of the locked file to fail"),
    }
    assert!(old_md.exists());
}

#[test]
fn test_s8_cleanup_reports_result_all_fresh_is_ok() {
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::write(ref_dir.join("fresh.md"), "fresh").unwrap();
    let reflector = Reflector::with_reflections_dir(ref_dir.clone());
    assert!(reflector.cleanup_reports_result(30).is_ok());
}

#[test]
fn test_s8_merge_remote_reflections_parses_markdown_tables() {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("remote_report.md");
    std::fs::write(
        &report,
        "# Remote Reflection\n\n| Tool | Count |\n| --- | --- |\n| read_file | 5 |\n| write_file | 3 |\n| ghost | 0 |\n",
    )
    .unwrap();

    let reflector = Reflector::new();
    let merged = reflector.merge_remote_reflections(&[report], &[]);
    assert!(
        merged
            .remote_patterns
            .iter()
            .any(|p| p.tool_name == "read_file" && p.count >= 5)
    );
}

// 同上：Windows share_mode(0) 语义专属，Linux 无"锁住不许删"等价物。
#[cfg(windows)]
#[test]
fn test_s8_cleanup_reports_locked_file_not_counted() {
    let _guard = crate::test_support::quiet_trace_guard();
    let dir = tempfile::tempdir().unwrap();
    let ref_dir = dir.path().join("reflections");
    std::fs::create_dir_all(&ref_dir).unwrap();

    let old_md = ref_dir.join("reflection_locked.md");
    std::fs::write(&old_md, "locked").unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 24 * 3600);
    filetime::set_file_mtime(&old_md, filetime::FileTime::from_system_time(old_time)).unwrap();
    let _handle = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&old_md)
            .unwrap()
    };

    let reflector = Reflector::with_reflections_dir(ref_dir);
    // Removal fails under the exclusive handle -> not counted as deleted.
    assert_eq!(reflector.cleanup_reports(30), 0);
    assert!(old_md.exists());
}

// A4（2026-11-14 缺陷整改批次）：Period 标签单一真相源——空数据 honest
// "empty"；非空 = 条数 + 首末时间戳前 19 字符（三反思入口同源渲染）。
#[test]
fn test_compute_reflection_period() {
    // 空 = honest empty
    assert_eq!(Reflector::compute_reflection_period(&[]), "empty");

    // 非空 = 最近 N 条 + 首末时间（timestamp 前 19 字符，秒粒度）
    let mk = |ts: &str| CollectedExperience {
        experience: Experience {
            id: uuid::Uuid::new_v4().to_string(),
            tool_name: "t".into(),
            input_summary: "i".into(),
            output_summary: "o".into(),
            success: true,
            duration_ms: 10,
            timestamp: ts.into(),
            session_key: "s".into(),
        },
        dedup_hash: String::new(),
    };
    let exps = vec![
        mk("2026-11-01T08:00:00Z+trailing"),
        mk("2026-11-02T09:30:00Z"),
        mk("2026-11-03T10:15:30Z"),
    ];
    let period = Reflector::compute_reflection_period(&exps);
    assert_eq!(
        period,
        "最近 3 条：2026-11-01T08:00:00 ~ 2026-11-03T10:15:30"
    );
    // 旧硬编码形态零残留反向断言
    assert_ne!(period, "today");
}

// BUG-20261230-002 回归钉：chain_counts/retry/top_patterns 底座是 HashMap
// （迭代序进程随机），count 平局必须按字典序决胜——truncate/take 截断后
// 名单成员逐进程确定。
#[test]
fn test_trace_stats_count_ties_sorted_lexicographically() {
    let reflector = Reflector::new();
    let traces = vec![
        make_conversation_trace(
            1,
            &[
                ("aaa_tool", false, 10),
                ("aaa_tool", true, 10),
                ("zzz", false, 10),
                ("zzz", true, 10),
            ],
        ),
        make_conversation_trace(
            1,
            &[("mmm", true, 10), ("kkk", true, 10), ("mmm", true, 10)],
        ),
        make_conversation_trace(
            1,
            &[("aaa_tool", true, 10), ("bbb", true, 10), ("ccc", true, 10)],
        ),
    ];
    let stats = reflector.analyze_traces(&traces, None);

    // 链 count 全为 1 平局 → 按 chain 字典序。
    let chains = &stats.tool_chain_patterns;
    assert!(chains.len() >= 3, "至少 3 条链，实际 {}", chains.len());
    for w in chains.windows(2) {
        assert!(
            w[0].count > w[1].count || (w[0].count == w[1].count && w[0].chain < w[1].chain),
            "链表必须按 (count desc, chain asc)，实际 {:?}",
            chains
                .iter()
                .map(|c| (&c.chain, c.count))
                .collect::<Vec<_>>()
        );
    }

    // retry：aaa_tool/zzz 各 2 步 1 失败（error_count 平局）→ 按工具名字典序。
    let retry = &stats.retry_patterns;
    assert_eq!(retry.len(), 2, "aaa_tool 与 zzz 各 2 步 1 失败");
    assert_eq!(retry[0].tool_name, "aaa_tool");
    assert_eq!(retry[1].tool_name, "zzz");
}

#[test]
fn test_statistical_analysis_top_patterns_tie_sorted_by_tool_name() {
    let reflector = Reflector::new();
    let experiences = vec![
        make_collected("zzz_tool", "x", true, 50),
        make_collected("mmm_tool", "x", true, 50),
        make_collected("aaa_tool", "x", true, 50),
    ];
    let stats = reflector.statistical_analysis(&experiences);
    assert_eq!(stats.top_patterns.len(), 3);
    for w in stats.top_patterns.windows(2) {
        assert!(
            w[0].count > w[1].count
                || (w[0].count == w[1].count && w[0].tool_name < w[1].tool_name),
            "top_patterns 必须按 (count desc, tool_name asc)"
        );
    }
    assert_eq!(stats.top_patterns[0].tool_name, "aaa_tool");
}
