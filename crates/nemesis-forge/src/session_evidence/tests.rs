//! 纠正候选扫描 + 台账 + 游标 + 证据包行为测试。

use super::*;

// ── 夹具构建（chat_log jsonl 行形态锚点：chat_log.rs write_chat_entry）──

fn user_row(content: &str) -> String {
    serde_json::json!({
        "role": "user",
        "content": content,
        "timestamp": "2026-11-24T10:00:00+08:00",
    })
    .to_string()
}

/// 注入形态 user 行（system_notice 标记——不是用户说的话）。
fn system_notice_row(content: &str) -> String {
    serde_json::json!({
        "role": "user",
        "content": content,
        "timestamp": "2026-11-24T09:59:00+08:00",
        "system_notice": {"kind": "test"},
    })
    .to_string()
}

fn question_tool_record(args: &str, result: &str) -> serde_json::Value {
    serde_json::json!({
        "tool": "question",
        "call_id": "call_1",
        "ok": true,
        "duration_ms": 5000,
        "args_preview": args,
        "result_preview": result,
    })
}

fn other_tool_record(tool: &str) -> serde_json::Value {
    serde_json::json!({
        "tool": tool,
        "call_id": "call_x",
        "ok": true,
        "duration_ms": 100,
        "args_preview": "{}",
        "result_preview": "done",
    })
}

fn assistant_row(content: &str, tools: Vec<serde_json::Value>) -> String {
    serde_json::json!({
        "role": "assistant",
        "content": content,
        "timestamp": "2026-11-24T10:05:00+08:00",
        "work": {
            "started_at_ms": 1,
            "ended_at_ms": 2,
            "rounds": [{"text": "", "tools": tools}],
        },
    })
    .to_string()
}

fn plain_assistant_row(content: &str) -> String {
    serde_json::json!({
        "role": "assistant",
        "content": content,
        "timestamp": "2026-11-24T10:05:00+08:00",
    })
    .to_string()
}

fn log_bytes(rows: &[String]) -> Vec<u8> {
    rows.join("\n").into_bytes()
}

/// 标准「问→答→收敛」夹具 args/result 对。
const ASK_ARGS: &str = r#"{"question":"需要授权才能继续吗？","options":["需要","不需要"]}"#;
const ANSWERED: &str = "User selected: 不需要";

fn store_in(dir: &std::path::Path) -> CandidateStore {
    CandidateStore::from_forge_dir(dir)
}

// ── 扫描器 ────────────────────────────────────────────────────────────

#[test]
fn test_scan_full_shape_extracts_candidate() {
    let rows = [
        user_row("帮我跑测试并修复失败"),
        assistant_row(
            "已修复全部失败，测试通过。",
            vec![question_tool_record(ASK_ARGS, ANSWERED)],
        ),
    ];
    let drafts = scan_chat_log("web_12", None, &log_bytes(&rows));
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert_eq!(d.session_key, "web_12");
    assert_eq!(d.ts, "2026-11-24T10:05:00+08:00");
    assert_eq!(d.ask, "需要授权才能继续吗？", "args JSON 取 question 字段");
    assert_eq!(d.reply, ANSWERED);
    assert_eq!(d.goal, "帮我跑测试并修复失败");
    assert_eq!(d.result, "已修复全部失败，测试通过。");
    assert!(!d.fp.is_empty());
}

#[test]
fn test_scan_timeout_is_not_candidate() {
    for no_answer in [
        "No answer: user did not answer, proceed with your best judgment.",
        "No answer: emergency stop was triggered while waiting; do not retry this question, stop and report.",
    ] {
        let rows = [
            user_row("任务"),
            assistant_row("完成", vec![question_tool_record(ASK_ARGS, no_answer)]),
        ];
        assert!(
            scan_chat_log("web_12", None, &log_bytes(&rows)).is_empty(),
            "未作答（超时/estop）不是候选：{no_answer}"
        );
    }
}

#[test]
fn test_scan_ignores_non_question_and_plain_rows() {
    let rows = [
        user_row("任务"),
        assistant_row("带 exec", vec![other_tool_record("exec")]),
        plain_assistant_row("直答行（无 work）"),
    ];
    assert!(scan_chat_log("s", None, &log_bytes(&rows)).is_empty());
}

#[test]
fn test_scan_goal_skips_injected_user_rows() {
    let rows = [
        system_notice_row("（系统注入：时间同步）"),
        user_row("真正的任务目标"),
        assistant_row("done", vec![question_tool_record(ASK_ARGS, ANSWERED)]),
    ];
    let d = &scan_chat_log("s", None, &log_bytes(&rows))[0];
    assert_eq!(d.goal, "真正的任务目标", "goal 不吃注入行");
}

#[test]
fn test_scan_malformed_args_falls_back_to_raw_preview() {
    let rows = [
        user_row("任务"),
        assistant_row(
            "done",
            vec![question_tool_record("这是被截断的半截 JSON {", ANSWERED)],
        ),
    ];
    let d = &scan_chat_log("s", None, &log_bytes(&rows))[0];
    assert_eq!(d.ask, "这是被截断的半截 JSON {", "解析失败回退原始 preview");
}

#[test]
fn test_scan_summaries_capped() {
    let long_question = format!(r#"{{"question":"{}"}}"#, "长".repeat(500));
    let long_goal = "目".repeat(500);
    let long_result = "尾".repeat(500);
    let rows = [
        user_row(&long_goal),
        assistant_row(
            &long_result,
            vec![question_tool_record(&long_question, ANSWERED)],
        ),
    ];
    let d = &scan_chat_log("s", None, &log_bytes(&rows))[0];
    assert_eq!(d.ask.chars().count(), ASK_MAX_CHARS);
    assert_eq!(d.goal.chars().count(), GOAL_MAX_CHARS);
    assert_eq!(d.result.chars().count(), RESULT_MAX_CHARS);
    // reply 截断：超长答复取头
    let long_reply = format!("User selected: {}", "选".repeat(500));
    let rows2 = [
        user_row("t"),
        assistant_row("r", vec![question_tool_record(ASK_ARGS, &long_reply)]),
    ];
    let d2 = &scan_chat_log("s", None, &log_bytes(&rows2))[0];
    assert_eq!(d2.reply.chars().count(), REPLY_MAX_CHARS);
}

#[test]
fn test_scan_result_takes_tail_not_head() {
    let content = format!("{}结尾结论", "过".repeat(400));
    let rows = [
        user_row("t"),
        assistant_row(&content, vec![question_tool_record(ASK_ARGS, ANSWERED)]),
    ];
    let d = &scan_chat_log("s", None, &log_bytes(&rows))[0];
    assert!(
        d.result.ends_with("结尾结论"),
        "收敛结果取尾段：{}",
        d.result
    );
}

#[test]
fn test_scan_multiple_questions_each_a_candidate() {
    let args2 = r#"{"question":"第二个问题？"}"#;
    let rows = [
        user_row("t"),
        assistant_row(
            "done",
            vec![
                question_tool_record(ASK_ARGS, ANSWERED),
                question_tool_record(args2, "User selected: 选项甲"),
            ],
        ),
    ];
    let drafts = scan_chat_log("s", None, &log_bytes(&rows));
    assert_eq!(drafts.len(), 2, "同 turn 两次问询各成一个候选");
    assert_ne!(drafts[0].fp, drafts[1].fp);
}

#[test]
fn test_scan_workspace_logs_sorted_and_filtered() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let logs = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&logs).unwrap();
    // 写两个会话（乱序创建时间——目录序不可依赖，扫描必须显式排序稳定）
    let rows_a = [
        user_row("A 会话目标"),
        assistant_row("A done", vec![question_tool_record(ASK_ARGS, ANSWERED)]),
    ];
    std::fs::write(logs.join("web_1.jsonl"), log_bytes(&rows_a)).unwrap();
    let rows_b = [
        user_row("B 会话目标"),
        assistant_row("B done", vec![question_tool_record(ASK_ARGS, ANSWERED)]),
    ];
    std::fs::write(logs.join("web_2.jsonl"), log_bytes(&rows_b)).unwrap();
    // 干扰文件：meta sidecar + boundary 无后缀 + 子目录
    std::fs::write(logs.join("web_1.meta.json"), "{}").unwrap();
    std::fs::write(logs.join("boundary_20261124"), "").unwrap();
    std::fs::create_dir_all(logs.join("nested_dir")).unwrap();
    let drafts = scan_workspace_logs(ws);
    assert_eq!(drafts.len(), 2, "meta/boundary/子目录全过滤");
    // 显式排序：web_1 在前
    assert_eq!(drafts[0].session_key, "web_1");
    assert_eq!(drafts[0].goal, "A 会话目标");
    assert_eq!(drafts[1].session_key, "web_2");
    // workspace 缺席 = 空（合法初态）
    assert!(scan_workspace_logs(&dir.path().join("missing")).is_empty());
}

#[test]
fn test_scan_workspace_logs_includes_tree_chat_logs() {
    // v3 批次 6 双根聚合（回归锁）：锚 meta + 树内 chat_log 的会话与
    // 平面会话同权取证；同 stem 平面残留剔除；树内场景戳走虚拟平面路径。
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let logs = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&logs).unwrap();
    let mk_rows = |goal: &str| -> Vec<u8> {
        log_bytes(&[
            user_row(goal),
            assistant_row("done", vec![question_tool_record(ASK_ARGS, ANSWERED)]),
        ])
    };
    // 平面会话
    std::fs::write(logs.join("flat_1.jsonl"), mk_rows("平面目标")).unwrap();
    // 树会话：锚 meta（受控 id + 合法类型段）+ 树内 chat_log；锚 meta 带
    // project_id → 树内条目场景戳必须命中（虚拟平面路径构造）
    let tree_id = "d".repeat(32);
    std::fs::write(
        logs.join("web_tree.meta.json"),
        format!(
            r#"{{"key":"agent:main:session:web_tree","home_agent_id":"{tree_id}","home_type":"chat","project_id":"prj-tree"}}"#
        ),
    )
    .unwrap();
    let tree_home = ws.join("agents").join("chat").join(&tree_id).join("home");
    std::fs::create_dir_all(&tree_home).unwrap();
    std::fs::write(tree_home.join("chat_log.jsonl"), mk_rows("树内目标")).unwrap();

    let drafts = scan_workspace_logs(ws);
    assert_eq!(drafts.len(), 2, "平面 + 树内各一");
    let tree_draft = drafts
        .iter()
        .find(|d| d.session_key == "web_tree")
        .expect("树会话必须取证");
    assert_eq!(tree_draft.goal, "树内目标");
    assert_eq!(
        tree_draft.scope.as_deref(),
        Some("prj-tree"),
        "树内场景戳走虚拟平面路径"
    );

    // 同 stem 双残留：平面旧文件（定形前残留）不再重复取证
    std::fs::write(logs.join("web_tree.jsonl"), mk_rows("平面残留目标")).unwrap();
    let drafts = scan_workspace_logs(ws);
    assert_eq!(drafts.len(), 2, "同 stem 平面残留剔除");
    assert_eq!(
        drafts
            .iter()
            .find(|d| d.session_key == "web_tree")
            .unwrap()
            .goal,
        "树内目标",
        "树内是读面真相"
    );
}

#[test]
fn test_scan_stamps_scope_from_sidecar_project_id() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let logs = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&logs).unwrap();
    let mk_rows = |goal: &str| -> Vec<u8> {
        log_bytes(&[
            user_row(goal),
            assistant_row("done", vec![question_tool_record(ASK_ARGS, ANSWERED)]),
        ])
    };
    // ① 有 sidecar 带 project_id → 项目戳
    std::fs::write(logs.join("proj_a.jsonl"), mk_rows("A 目标")).unwrap();
    std::fs::write(
        logs.join("proj_a.meta.json"),
        r#"{"project_id":"prj-42","project_path":"D:/work/a"}"#,
    )
    .unwrap();
    // ② 无 sidecar → 对话（None）
    std::fs::write(logs.join("chat_b.jsonl"), mk_rows("B 目标")).unwrap();
    // ③ sidecar 损坏 → None（诚实缺省不猜测）
    std::fs::write(logs.join("broken_c.jsonl"), mk_rows("C 目标")).unwrap();
    std::fs::write(logs.join("broken_c.meta.json"), "{not json").unwrap();
    // ④ sidecar project_id 空串 → None
    std::fs::write(logs.join("empty_d.jsonl"), mk_rows("D 目标")).unwrap();
    std::fs::write(logs.join("empty_d.meta.json"), r#"{"project_id":"  "}"#).unwrap();
    // ⑤ 含点会话键（回归锁 2026-11-25）：sidecar 路径一步构造——两步
    // 「先剥后接」把 `dot.e.jsonl` 错位成 `dot.meta.json`，sidecar 读不见
    // → 项目会话被误标对话洞察。
    std::fs::write(logs.join("dot.e.jsonl"), mk_rows("E 目标")).unwrap();
    std::fs::write(
        logs.join("dot.e.meta.json"),
        r#"{"project_id":"prj-77","project_path":"D:/work/e"}"#,
    )
    .unwrap();

    let drafts = scan_workspace_logs(ws);
    assert_eq!(drafts.len(), 5);
    let scope_of = |k: &str| {
        drafts
            .iter()
            .find(|d| d.session_key == k)
            .unwrap()
            .scope
            .clone()
    };
    assert_eq!(scope_of("proj_a").as_deref(), Some("prj-42"));
    assert_eq!(scope_of("chat_b"), None);
    assert_eq!(scope_of("broken_c"), None);
    assert_eq!(scope_of("empty_d"), None);
    assert_eq!(
        scope_of("dot.e").as_deref(),
        Some("prj-77"),
        "含点键 sidecar 必须命中"
    );
}

// ── 台账 + 游标 ───────────────────────────────────────────────────────

fn sample_draft(session_key: &str, ask: &str) -> CandidateDraft {
    CandidateDraft {
        session_key: session_key.to_string(),
        ts: "2026-11-24T10:05:00+08:00".into(),
        ask: ask.into(),
        reply: ANSWERED.into(),
        goal: "目标".into(),
        result: "结果".into(),
        fp: candidate_fingerprint(session_key, ask, ANSWERED),
        scope: None,
        kind: CandidateKind::QuestionAnswer,
    }
}

#[test]
fn test_ingest_dedups_by_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path());
    let d = sample_draft("web_1", "问题甲");
    assert_eq!(store.ingest(vec![d.clone()]).unwrap(), 1, "首落 1 条");
    assert_eq!(store.ingest(vec![d]).unwrap(), 0, "同指纹重扫不重复");
    // 同会话不同答复（改选）= 新候选
    let mut d2 = sample_draft("web_1", "问题甲");
    d2.reply = "User selected: 需要".into();
    d2.fp = candidate_fingerprint("web_1", "问题甲", &d2.reply);
    assert_eq!(store.ingest(vec![d2]).unwrap(), 1);
    assert_eq!(store.read_all().len(), 2);
    // 空输入幂等
    assert_eq!(store.ingest(Vec::new()).unwrap(), 0);
}

#[test]
fn test_ingest_dedups_within_batch() {
    // BUG-20261125-051 回归锁：同批两条同指纹草稿（同会话两次完全相同
    // 问答，agent 迭代重复提问时可达）只落一条——批内去重，不只对盘上
    // 已有行去重。
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path());
    let d = sample_draft("web_1", "是否继续？");
    assert_eq!(
        store.ingest(vec![d.clone(), d.clone()]).unwrap(),
        1,
        "同批重复只落一条"
    );
    assert_eq!(store.read_all().len(), 1);
    // 同批新指纹 + 重复指纹混合：新指纹落、重复不落
    let mut d2 = sample_draft("web_1", "是否继续？");
    d2.reply = "User selected: 暂停".into();
    d2.fp = candidate_fingerprint("web_1", "是否继续？", &d2.reply);
    assert_eq!(store.ingest(vec![d.clone(), d2.clone(), d2]).unwrap(), 1);
    assert_eq!(store.read_all().len(), 2);
}

#[test]
fn test_ingest_id_sequence_increments() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path());
    store
        .ingest(vec![sample_draft("s1", "问一"), sample_draft("s2", "问二")])
        .unwrap();
    let all = store.read_all();
    assert_eq!(all.len(), 2);
    assert!(all[0].id.ends_with("-001"), "{}", all[0].id);
    assert!(all[1].id.ends_with("-002"), "{}", all[1].id);
    assert!(all[0].id.starts_with("cand-"));
    // 第二批继续递增（跨 ingest 不重号）
    store.ingest(vec![sample_draft("s3", "问三")]).unwrap();
    assert!(store.read_all()[2].id.ends_with("-003"));
}

#[test]
fn test_read_all_tolerates_torn_last_line() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path());
    store.ingest(vec![sample_draft("s1", "问一")]).unwrap();
    // 模拟 append 中断撕裂：追加半截行
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(store.candidates_path())
        .unwrap();
    write!(f, "{{\"id\":\"cand-x\", \"draft\": {{\"sess").unwrap();
    let all = store.read_all();
    assert_eq!(all.len(), 1, "撕裂行跳过不炸：{:?}", all.len());
}

#[test]
fn test_two_consumers_independent_cursors() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path());
    store
        .ingest(vec![
            sample_draft("s1", "问一"),
            sample_draft("s2", "问二"),
            sample_draft("s3", "问三"),
        ])
        .unwrap();
    // dialogue 消费 1 条 → 剩 2
    let d1 = store.unconsumed(CONSUMER_DIALOGUE);
    assert_eq!(d1.len(), 3);
    store.mark_consumed(CONSUMER_DIALOGUE, 1).unwrap();
    assert_eq!(store.unconsumed(CONSUMER_DIALOGUE).len(), 2);
    // profile 独立游标：仍看全量（一次捕获两次提取）
    assert_eq!(store.unconsumed(CONSUMER_PROFILE).len(), 3);
    store.mark_consumed(CONSUMER_PROFILE, 3).unwrap();
    assert_eq!(store.unconsumed(CONSUMER_PROFILE).len(), 0);
    // dialogue 不受 profile 消费影响
    assert_eq!(store.unconsumed(CONSUMER_DIALOGUE).len(), 2);
    // 超额推进钳到总行数
    store.mark_consumed(CONSUMER_DIALOGUE, 99).unwrap();
    assert_eq!(store.unconsumed(CONSUMER_DIALOGUE).len(), 0);
    // 0 消费不写盘
    store.mark_consumed(CONSUMER_DIALOGUE, 0).unwrap();
}

#[test]
fn test_corrupt_consumed_ledger_resets_cursors() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path());
    store
        .ingest(vec![sample_draft("s1", "问一"), sample_draft("s2", "问二")])
        .unwrap();
    store.mark_consumed(CONSUMER_DIALOGUE, 1).unwrap();
    assert_eq!(store.unconsumed(CONSUMER_DIALOGUE).len(), 1);
    // 毁游标账 → 归零重投递
    std::fs::write(
        dir.path().join("evidence").join("consumed.json"),
        "{ corrupt",
    )
    .unwrap();
    assert_eq!(
        store.unconsumed(CONSUMER_DIALOGUE).len(),
        2,
        "游标损坏归零（重投递宁滥勿缺）"
    );
    // 归零后可正常推进（坏文件不挡写入）
    store.mark_consumed(CONSUMER_DIALOGUE, 2).unwrap();
    assert_eq!(store.unconsumed(CONSUMER_DIALOGUE).len(), 0);
}

// ── 证据包 ────────────────────────────────────────────────────────────

fn pack_candidate(id: &str) -> CorrectionCandidate {
    CorrectionCandidate {
        id: id.into(),
        draft: CandidateDraft {
            session_key: "web_1".into(),
            ts: "2026-11-24T10:05:00+08:00".into(),
            ask: "需要授权吗？".into(),
            reply: ANSWERED.into(),
            goal: "跑测试修失败".into(),
            result: "全部通过".into(),
            fp: "fp".into(),
            scope: None,
            kind: CandidateKind::QuestionAnswer,
        },
    }
}

fn experience(success: bool, tool: &str, input: &str, output: &str) -> Experience {
    Experience {
        id: uuid::Uuid::new_v4().to_string(),
        tool_name: tool.into(),
        input_summary: input.into(),
        output_summary: output.into(),
        success,
        duration_ms: 10,
        timestamp: "2026-11-24T10:00:00+08:00".into(),
        session_key: "web:1".into(),
    }
}

fn insight_entry(statement: &str, status: crate::insights::InsightStatus) -> InsightEntry {
    InsightEntry {
        id: "ins-x-001".into(),
        fingerprint: "fp".into(),
        statement: statement.into(),
        category: "process_constraint".into(),
        evidence: String::new(),
        source: crate::insights::InsightSource::Dialogue,
        confidence: 0.9,
        occurrences: 3,
        first_seen: String::new(),
        last_seen: String::new(),
        status,
        retire_reason: None,
        activated_at: None,
        scope: None,
    }
}

#[test]
fn test_pack_full_assembly() {
    let cands = vec![pack_candidate("cand-20261124-001")];
    let insights = vec![
        insight_entry("先尝试再询问", crate::insights::InsightStatus::Active),
        insight_entry("退役条目不进包", crate::insights::InsightStatus::Retired),
    ];
    let exps = vec![
        experience(false, "exec", "cargo test", "1 failed"),
        experience(true, "read_file", "a.rs", "ok"),
    ];
    let pack = build_evidence_pack(
        Some("修登录 bug"),
        &cands,
        &[],
        Some(&insights),
        Some("- [efficiency_issue] web_search 3 次连跑"),
        &exps,
        Some("# 反思报告\n\n## 洞察\n- 高频 exec 失败"),
        Some("weather, github"),
    );
    assert_eq!(pack.candidate_count, 1);
    assert!(!pack.truncated);
    assert!(pack.text.contains("cand-20261124-001"));
    assert!(pack.text.contains("需要授权吗？"));
    assert!(pack.text.contains("修登录 bug"), "任务目标节");
    assert!(pack.text.contains("先尝试再询问"), "active 洞察节");
    assert!(!pack.text.contains("退役条目不进包"), "非 active 不进包");
    assert!(pack.text.contains("监控闭环模式高亮"), "模式高亮节");
    assert!(pack.text.contains("web_search 3 次连跑"));
    assert!(pack.text.contains("cargo test"), "失败经验节");
    assert!(!pack.text.contains("ok"), "成功经验不进 digest");
    assert!(pack.text.contains("最新反思报告摘录"), "报告摘录节");
    assert!(pack.text.contains("高频 exec 失败"));
    assert!(pack.text.contains("weather"), "技能库节");
}

// BUG-20261209-033 回归锁：失败经验 digest 摘要入包前脱敏——新记录已在
// Collector 落库前清洗，历史盘上记录仍原始，包组装层兜底。
#[test]
fn test_pack_failure_digest_sanitizes_summaries() {
    let exps = vec![experience(
        false,
        "exec",
        r#"{"api_key": "sk-abcdefghijklmnopqrstuvwxyz012345"}"#,
        "boom: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOnt9.sig",
    )];
    let pack = build_evidence_pack(None, &[], &[], None, None, &exps, None, None);
    assert!(
        !pack.text.contains("sk-abcdefghijklmnopqrstuvwxyz"),
        "pack leaked input secret: {}",
        pack.text
    );
    assert!(
        !pack.text.contains("eyJzdWIiOnt9"),
        "pack leaked output token: {}",
        pack.text
    );
    assert!(pack.text.contains("[REDACTED]"));
}

// BUG-20261209-033 回归锁：包级出站脱敏——候选对话原文（用户粘贴密钥）
// 进云 LLM 前必须被清洗；条目 id（cand- 前缀）不受误红。
#[test]
fn test_pack_sanitizes_candidate_content_outbound() {
    let mut cand = pack_candidate("cand-20261124-001");
    cand.draft.reply = "不对，正确配置是 api_key=sk-abcdefghijklmnopqrstuvwxyz012345".into();
    let pack = build_evidence_pack(
        Some("修登录 bug"),
        &[cand],
        &[],
        None,
        None,
        &[],
        None,
        None,
    );
    assert!(
        !pack.text.contains("sk-abcdefghijklmnopqrstuvwxyz"),
        "pack leaked candidate secret: {}",
        pack.text
    );
    assert!(pack.text.contains("[REDACTED]"));
    assert!(
        pack.text.contains("cand-20261124-001"),
        "id 不受误红: {}",
        pack.text
    );
}

#[test]
fn test_pack_pattern_and_report_none_omits_sections() {
    let pack = build_evidence_pack(None, &[], &[], None, None, &[], None, None);
    assert!(!pack.text.contains("监控闭环模式高亮"), "None 模式节省略");
    assert!(!pack.text.contains("最新反思报告摘录"), "None 报告节省略");
    // 空白串同样省略（filter 非 empty 语义）。
    let pack2 = build_evidence_pack(None, &[], &[], None, Some("  "), &[], Some("  "), None);
    assert!(!pack2.text.contains("监控闭环模式高亮"));
    assert!(!pack2.text.contains("最新反思报告摘录"));
}

#[test]
fn test_pack_report_excerpt_head_capped() {
    let big = "报".repeat(crate::session_evidence::REPORT_EXCERPT_MAX_CHARS + 500);
    let pack = build_evidence_pack(None, &[], &[], None, None, &[], Some(&big), None);
    let starts = pack.text.find("## 最新反思报告摘录").unwrap();
    let body_len = pack.text[starts..].chars().count();
    assert!(
        body_len
            <= crate::session_evidence::REPORT_EXCERPT_MAX_CHARS
                + "## 最新反思报告摘录\n\n".chars().count()
                + 10,
        "报告摘录头截断：{body_len}"
    );
}

#[test]
fn test_pack_empty_candidates_is_valid_pack() {
    let pack = build_evidence_pack(None, &[], &[], None, None, &[], None, None);
    assert_eq!(pack.candidate_count, 0);
    assert!(!pack.truncated);
    assert!(
        pack.text.contains("无候选"),
        "「没有值得学的」一等答案的原料：{}",
        pack.text
    );
}

#[test]
fn test_pack_experience_digest_tail_capped() {
    let mut exps = Vec::new();
    for i in 0..(EXPERIENCE_DIGEST_MAX_ITEMS + 5) {
        exps.push(experience(false, "exec", &format!("cmd{i}"), "fail"));
    }
    let pack = build_evidence_pack(None, &[], &[], None, None, &exps, None, None);
    assert!(
        pack.text
            .contains(&format!("cmd{}", EXPERIENCE_DIGEST_MAX_ITEMS + 4)),
        "取尾部"
    );
    assert!(!pack.text.contains("cmd0\n"), "头部溢出丢弃");
    assert!(
        pack.text.contains(&format!(
            "{} / {}",
            EXPERIENCE_DIGEST_MAX_ITEMS,
            EXPERIENCE_DIGEST_MAX_ITEMS + 5
        )),
        "计数诚实：截 N / 总 M"
    );
}

#[test]
fn test_pack_budget_cap_truncates_and_flags() {
    // 大量候选 + 超长技能摘要 → 技能节装箱失败
    let cands: Vec<CorrectionCandidate> = (0..40)
        .map(|i| pack_candidate(&format!("cand-20261124-{i:03}")))
        .collect();
    let big_skills = "技".repeat(EVIDENCE_PACK_MAX_CHARS);
    let pack = build_evidence_pack(None, &cands, &[], None, None, &[], None, Some(&big_skills));
    assert!(pack.truncated, "超预算诚实标记");
    assert!(
        pack.text.chars().count() <= EVIDENCE_PACK_MAX_CHARS,
        "预算内：{}",
        pack.text.chars().count()
    );
    assert!(
        pack.text.contains("cand-20261124-000"),
        "高优先节（候选）先进包"
    );
    assert_eq!(
        pack.candidate_count, CANDIDATE_PACK_MAX,
        "计数=实际进包条数（节帽修剪，超出不消费）——旧口径「输入全量」正是 BUG-1 游标整批推进的帮凶"
    );
    assert!(pack.text.contains("cand-20261124-011"), "节帽内末条进包");
    assert!(!pack.text.contains("cand-20261124-012"), "第 13 条不进包");
    assert!(
        pack.text.contains("另有 28 条候选超出本包容量"),
        "溢出注记诚实：{}",
        pack.text
    );
}

#[test]
fn test_pack_candidate_cap_prunes_without_truncation() {
    // 节帽修剪 ≠ 截断：15 条短候选 → 进 12 条，truncated 恒 false
    let cands: Vec<CorrectionCandidate> = (0..15)
        .map(|i| pack_candidate(&format!("cand-20261124-{i:03}")))
        .collect();
    let pack = build_evidence_pack(None, &cands, &[], None, None, &[], None, None);
    assert_eq!(pack.candidate_count, CANDIDATE_PACK_MAX);
    assert!(!pack.truncated, "节帽致停不置截断标记");
    assert!(pack.text.contains("（12 / 15 条）"), "计数诚实");
    assert!(pack.text.contains("另有 3 条候选超出本包容量"));
    assert!(
        pack.text.contains("留待下一轮，本轮不标记消费"),
        "游标不推进的承诺写进包文本"
    );
}

#[test]
fn test_pack_candidate_budget_stop_prunes_and_flags() {
    // 病态长字段：每条候选 ~2100 字符 → 总预算装 2 条后停（BUG-1 整节
    // drop 的残余口子：逐条装箱后 candidate_count 只数真进包的）
    let mut cands: Vec<CorrectionCandidate> = Vec::new();
    for i in 0..3 {
        let mut c = pack_candidate(&format!("cand-20261124-{i:03}"));
        c.draft.goal = "长".repeat(2000);
        cands.push(c);
    }
    let pack = build_evidence_pack(None, &cands, &[], None, None, &[], None, None);
    assert_eq!(pack.candidate_count, 2, "只数装得下的");
    assert!(pack.truncated, "预算致停诚实标记");
    assert!(
        pack.text.chars().count() <= EVIDENCE_PACK_MAX_CHARS,
        "预算内：{}",
        pack.text.chars().count()
    );
    assert!(pack.text.contains("（2 / 3 条）"));
    assert!(pack.text.contains("cand-20261124-000"));
    assert!(pack.text.contains("cand-20261124-001"));
    assert!(!pack.text.contains("cand-20261124-002"), "装不下的不进包");
    assert!(pack.text.contains("另有 1 条候选超出本包容量"));
    // 不变量对质：candidate_count ≡ 文本中真实出现的候选条数
    let in_text = ["000", "001", "002"]
        .iter()
        .filter(|s| pack.text.contains(&format!("cand-20261124-{s}")))
        .count();
    assert_eq!(pack.candidate_count, in_text, "计数≡进包数（消费游标安全）");
}

#[test]
fn test_pack_active_insights_cap() {
    // BUG-2：active 无上限会挤占后续节预算——封顶 8 条 + 溢出注记
    let insights: Vec<InsightEntry> = (0..10)
        .map(|i| {
            let mut e = insight_entry(
                &format!("洞察内容第{i:02}条"),
                crate::insights::InsightStatus::Active,
            );
            e.id = format!("ins-x-{i:03}");
            e
        })
        .collect();
    let pack = build_evidence_pack(None, &[], &[], Some(&insights), None, &[], None, None);
    assert!(
        pack.text.contains("（8 / 10 条）"),
        "active 节帽计数诚实：{}",
        pack.text
    );
    assert!(pack.text.contains("洞察内容第07条"), "节帽内末条进包");
    assert!(!pack.text.contains("洞察内容第08条"), "第 9 条不进包");
    assert!(pack.text.contains("另有 2 条 active 未列入本包"));
    assert!(!pack.truncated, "active 修剪不置截断");
    // 恰好在帽内：全部进包无注记
    let insights9: Vec<InsightEntry> = insights.into_iter().take(8).collect();
    let pack2 = build_evidence_pack(None, &[], &[], Some(&insights9), None, &[], None, None);
    assert!(pack2.text.contains("（8 / 8 条）"));
    assert!(!pack2.text.contains("另有"), "帽内不出现溢出注记");
}

// ── 教训节（双缝互通缝一，2026-11-25）────────────────────────────────

fn lesson(
    id: &str,
    category: &str,
    content: &str,
    confidence: f64,
    evidence: &[&str],
) -> LessonEntry {
    LessonEntry {
        id: id.into(),
        ts_ms: 0,
        kind: "lesson".into(),
        category: category.into(),
        content: content.into(),
        confidence,
        evidence: evidence.iter().map(|s| s.to_string()).collect(),
        session_count: 0,
        status: "pending".into(),
    }
}

/// lesson_ids ≡ 文本真实出现的教训条目（BUG-1 同款不变量对质）。
fn lessons_in_text(pack: &EvidencePack) -> Vec<String> {
    pack.lesson_ids
        .iter()
        .filter(|id| pack.text.contains(&format!("### {id} ")))
        .cloned()
        .collect()
}

#[test]
fn test_pack_lessons_section_packs_and_records_ids() {
    let lessons = vec![
        lesson("L1", "workflow", "先跑检查再汇报", 0.9, &["web_1"]),
        lesson("L2", "tool_preference", "偏好 ripgrep", 0.8, &[]),
        lesson("L3", "style", "回复用中文", 0.75, &["web_2", "web_3"]),
    ];
    let pack = build_evidence_pack(None, &[], &lessons, None, None, &[], None, None);
    assert!(
        pack.text.contains("## 用户会话教训（3 / 3 条）"),
        "节头计数诚实：{}",
        pack.text
    );
    for (id, cat, conf) in [
        ("L1", "workflow", "0.90"),
        ("L2", "tool_preference", "0.80"),
        ("L3", "style", "0.75"),
    ] {
        assert!(
            pack.text.contains(&format!("### {id} [{cat}] 置信 {conf}")),
            "条目格式（id/类别/置信）：{id}"
        );
    }
    assert_eq!(
        pack.lesson_ids,
        vec!["L1", "L2", "L3"],
        "lesson_ids ≡ 实际进包条目（ack 凭证）"
    );
    assert!(pack.text.contains("- 教训：先跑检查再汇报"));
    assert!(
        pack.text.contains("- 依据：web_1"),
        "非空 evidence 出依据行"
    );
    assert!(!pack.text.contains("另有"), "帽内无溢出注记");
    assert!(!pack.truncated);
    assert_eq!(lessons_in_text(&pack), pack.lesson_ids, "ids ≡ 文本");
}

#[test]
fn test_pack_lesson_without_evidence_omits_evidence_line() {
    let lessons = vec![lesson("L1", "style", "回复用中文", 0.8, &[])];
    let pack = build_evidence_pack(None, &[], &lessons, None, None, &[], None, None);
    assert!(!pack.text.contains("- 依据："), "空 evidence 不产依据行");
    assert!(pack.text.contains("- 教训：回复用中文"));
}

#[test]
fn test_pack_lesson_cap_excludes_beyond_max_unacked() {
    let lessons: Vec<LessonEntry> = (0..10)
        .map(|i| {
            lesson(
                &format!("L{i:02}"),
                "workflow",
                &format!("教训{i}"),
                0.8,
                &[],
            )
        })
        .collect();
    let pack = build_evidence_pack(None, &[], &lessons, None, None, &[], None, None);
    assert_eq!(pack.lesson_ids.len(), LESSON_PACK_MAX);
    assert_eq!(
        pack.lesson_ids,
        (0..8).map(|i| format!("L{i:02}")).collect::<Vec<_>>(),
        "取节帽内前 8 条"
    );
    assert!(pack.text.contains("（8 / 10 条）"));
    assert!(pack.text.contains("另有 2 条教训超出本包容量"));
    assert!(
        pack.text.contains("本轮不确认消费"),
        "不 ack 的承诺写进包文本"
    );
    assert!(!pack.text.contains("### L08"), "第 9 条不进包");
    assert!(!pack.truncated, "节帽致停不置截断");
    assert_eq!(lessons_in_text(&pack), pack.lesson_ids, "ids ≡ 文本");
}

#[test]
fn test_pack_lesson_budget_stop_marks_truncated_and_unpacked_absent() {
    // 教训条目字段都有截断上限（content 200 / evidence 120），单条不超
    // 预算；教训节预算致停的入口 = 候选节先吃掉预算 → 教训节装箱停。
    let cands: Vec<CorrectionCandidate> = (0..CANDIDATE_PACK_MAX)
        .map(|i| {
            let mut c = pack_candidate(&format!("cand-20261124-{i:03}"));
            c.draft.goal = "长".repeat(900);
            c
        })
        .collect();
    let lessons: Vec<LessonEntry> = (0..8)
        .map(|i| {
            lesson(
                &format!("L{i:02}"),
                "workflow",
                &format!("教训{}{}", i, "长".repeat(180)),
                0.8,
                &[],
            )
        })
        .collect();
    let pack = build_evidence_pack(None, &cands, &lessons, None, None, &[], None, None);
    assert!(pack.truncated, "预算致停诚实标记");
    assert!(
        pack.lesson_ids.len() < lessons.len(),
        "预算吃紧时教训部分装箱：{} / {}",
        pack.lesson_ids.len(),
        lessons.len()
    );
    assert!(
        pack.text.chars().count() <= EVIDENCE_PACK_MAX_CHARS,
        "预算内：{}",
        pack.text.chars().count()
    );
    assert_eq!(lessons_in_text(&pack), pack.lesson_ids, "ids ≡ 文本");
    assert!(
        pack.text.contains("另有") && pack.text.contains("本轮不确认消费"),
        "教训节溢出注记在场"
    );
}

#[test]
fn test_pack_lesson_content_capped_at_max_chars() {
    let long = "长".repeat(LESSON_CONTENT_MAX_CHARS + 100);
    let lessons = vec![lesson("L1", "style", &long, 0.8, &[])];
    let pack = build_evidence_pack(None, &[], &lessons, None, None, &[], None, None);
    let line = pack
        .text
        .split("- 教训：")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    assert_eq!(
        line.chars().count(),
        LESSON_CONTENT_MAX_CHARS,
        "进包教训截断到上限"
    );
    assert!(pack.lesson_ids == vec!["L1"], "截断不碍装箱记账");
}

#[test]
fn test_pack_no_lessons_omits_section_entirely() {
    let pack = build_evidence_pack(None, &[], &[], None, None, &[], None, None);
    assert!(
        !pack.text.contains("用户会话教训"),
        "空队列 = 节整体省略（非一等信号）：{}",
        pack.text
    );
    assert!(pack.lesson_ids.is_empty());
}

#[test]
fn test_pack_joint_budget_keeps_both_packed_sections_intact() {
    // 联合预算窗回归锁：候选节与教训节都满装 + 尾部大节（报告/技能）→
    // 总装配预算超限时牺牲的是尾部节，已装箱的两节**不丢**——lesson_ids
    // 恒 ≡ 文本（若两节独立对全额预算预留，累计预留超支会让教训节在
    // 装配期被丢而 ids 已记账 = 未进包即 ack 的 BUG-1 变体）。
    let cands: Vec<CorrectionCandidate> = (0..12)
        .map(|i| pack_candidate(&format!("cand-20261124-{i:03}")))
        .collect();
    let lessons: Vec<LessonEntry> = (0..8)
        .map(|i| {
            lesson(
                &format!("L{i:02}"),
                "workflow",
                &format!("教训{i}"),
                0.8,
                &[],
            )
        })
        .collect();
    let big = "报".repeat(EVIDENCE_PACK_MAX_CHARS);
    let pack = build_evidence_pack(
        None,
        &cands,
        &lessons,
        None,
        None,
        &[],
        Some(&big),
        Some(&big),
    );
    assert_eq!(pack.candidate_count, CANDIDATE_PACK_MAX);
    assert_eq!(pack.lesson_ids.len(), LESSON_PACK_MAX);
    assert!(pack.truncated, "尾部大节装不下诚实标记");
    assert!(
        pack.text.contains("## 用户会话教训"),
        "教训节不被总装配丢弃"
    );
    assert!(pack.text.contains("## 纠正候选"));
    assert_eq!(
        lessons_in_text(&pack).len(),
        pack.lesson_ids.len(),
        "ids ≡ 文本（进包才可 ack）"
    );
    assert!(
        pack.text.chars().count() <= EVIDENCE_PACK_MAX_CHARS,
        "预算内：{}",
        pack.text.chars().count()
    );
}

// ── 漂移锁 ────────────────────────────────────────────────────────────

#[test]
fn test_answered_prefixes_match_interactive_contract() {
    // interactive.rs 返回文本形态漂移锁：前缀表与工具返回契约同步变更，
    // 否则扫描器静默漏抓。这里钉死已知形态全集。
    assert!(answered_reply("User selected: pnpm").is_some());
    assert!(answered_reply("User selected 2 option(s): a; b").is_some());
    assert!(answered_reply("User answered form: {\"env\":\"prod\"}").is_some());
    assert!(
        answered_reply("No answer: user did not answer, proceed with your best judgment.")
            .is_none()
    );
    assert!(answered_reply("").is_none());
    assert!(
        answered_reply("User task failed: {}").is_none(),
        "非答复形态不误抓"
    );
}

// ── v2 文本纠正形状（2026-11-27，真实数据实测后补）────────────────────

#[test]
fn test_scan_correction_shape_extracts_candidate() {
    let rows = [
        user_row("帮我确认接口数量"),
        plain_assistant_row("已确认，共 48 个 Native 接口，全部测试通过。"),
        user_row(
            "不对，接口应该是49个 Native 接口，除此之外有12个云端接口做受控 mock。你需要重新核对。",
        ),
        plain_assistant_row("收到，已按 49 个 Native + 12 个云端 mock 重新核对，结论已修正。"),
    ];
    let drafts = scan_chat_log("sdk_1", None, &log_bytes(&rows));
    assert_eq!(drafts.len(), 1, "只有纠正行触发：{} 条", drafts.len());
    let d = &drafts[0];
    assert_eq!(d.kind, CandidateKind::Correction);
    assert_eq!(
        d.ask, "已确认，共 48 个 Native 接口，全部测试通过。",
        "ask = 此前最近 assistant 尾段（被纠正的上下文）"
    );
    assert!(
        d.reply.contains("49个"),
        "reply = 用户纠正原文：{}",
        d.reply
    );
    assert!(
        d.result.contains("重新核对"),
        "result = 纠正后第一条 assistant 尾段：{}",
        d.result
    );
    assert_eq!(d.goal, "帮我确认接口数量");
    assert!(!d.fp.is_empty());
}

#[test]
fn test_scan_correction_without_context_and_without_reply() {
    // 首行纠正：无前文 = 空 ask；会话末尾纠正：无后续 = 空 result（诚实缺省）
    let rows = [user_row("不对，这个方向从一开始就错了，应该走 BLE。")];
    let d = &scan_chat_log("s", None, &log_bytes(&rows))[0];
    assert_eq!(d.kind, CandidateKind::Correction);
    assert!(d.ask.is_empty(), "无前文 = 空 ask");
    assert!(d.result.is_empty(), "无后续 = 空 result");
    assert_eq!(d.goal, d.reply, "首行纠正同时是任务目标");
}

#[test]
fn test_scan_correction_steer_triggers_notice_does_not() {
    // BUG-20261128-042：steer 行 content 就是用户原话（chat_log 字段注释：
    // role 仍 "user"，steer 标记只是 rewind/fork 轮边界语义）——运行中实时
    // 纠偏（默认并发模式即 steer）是自由文本纠正主通道，粗筛必须纳入；
    // system_notice 注入行内容是系统文本，照旧排除。steer 行不当任务目标
    // （goal 只认轮首行）。
    let steer_row = serde_json::json!({
        "role": "user",
        "content": "不对，你要重新想，我说的是真机测试。",
        "timestamp": "2026-11-24T10:01:00+08:00",
        "steer": true,
    })
    .to_string();
    let rows = [
        system_notice_row("（不对——system_notice 注入行不触发）"),
        plain_assistant_row("我正在用模拟器测试接口。"),
        steer_row,
        user_row("请把测试跑完并汇总结果给我。"),
        plain_assistant_row("好的，改用真机重测接口。"),
    ];
    let drafts = scan_chat_log("s", None, &log_bytes(&rows));
    assert_eq!(drafts.len(), 1, "仅 steer 纠正触发；system_notice 不触发");
    let d = &drafts[0];
    assert_eq!(d.kind, CandidateKind::Correction);
    assert!(
        d.ask.contains("模拟器测试"),
        "ask = steer 前最近 assistant 尾段: {}",
        d.ask
    );
    assert_eq!(
        d.goal, "请把测试跑完并汇总结果给我。",
        "steer 行不当任务目标，goal = 首条轮首 user 行"
    );
    assert!(
        d.result.contains("真机重测"),
        "result = 纠正行之后第一条 assistant 尾段: {}",
        d.result
    );
}

#[test]
fn test_scan_correction_skips_notice_and_plain() {
    // system_notice 注入行不触发；普通指令与短应答（无纠正词）不触发
    let rows = [
        system_notice_row("（不对——system_notice 注入行不触发）"),
        user_row("请把测试跑完并汇总结果给我。"),
        user_row("好的，继续。"),
        plain_assistant_row("好的。"),
    ];
    assert!(
        scan_chat_log("s", None, &log_bytes(&rows)).is_empty(),
        "注入行/普通指令/短应答全不触发"
    );
}

#[test]
fn test_correction_marker_table_drift_lock() {
    // 词表漂移锁：真实数据五条纠正样本（forge-eval 实测提取）必须全部
    // 命中（宁滥勿缺的「勿缺」半边）；普通指令/卡片应答文本不命中。
    for sample in [
        "不对，接口应该是49个 Native 接口。你需要重新核对。",
        "你不需要管那么多，我让你做测试。我说的是真机测试，懂了么",
        "所以这个你先确认是不是你测试的问题。",
        ".104 设备，你就别用了，你用当前设备做 windows 吧。",
        "为什么你前面就测了48个接口，这是不正确的",
    ] {
        assert!(correction_marker_hit(sample), "真实纠正样本漏检：{sample}");
    }
    for normal in [
        "帮我跑测试并修复失败",
        "User selected: 需要",
        "好的，继续。",
        "请把测试跑完并汇总结果给我。",
    ] {
        assert!(!correction_marker_hit(normal), "普通文本误检：{normal}");
    }
}

#[test]
fn test_pack_renders_both_shape_labels() {
    let mut corr = pack_candidate("cand-20261127-002");
    corr.draft.kind = CandidateKind::Correction;
    corr.draft.ask = "已确认共 48 个接口".into();
    corr.draft.reply = "不对，应该是 49 个".into();
    let cands = vec![pack_candidate("cand-20261127-001"), corr];
    let pack = build_evidence_pack(None, &cands, &[], None, None, &[], None, None);
    assert!(
        pack.text.contains("[2026-11-24T10:05:00+08:00 提问应答]"),
        "应答形状标签进包：{}",
        pack.text
    );
    assert!(pack.text.contains("- agent 问：需要授权吗？"));
    assert!(
        pack.text.contains("[2026-11-24T10:05:00+08:00 文本纠正]"),
        "纠正形状标签进包"
    );
    assert!(pack.text.contains("- 用户纠正：不对，应该是 49 个"));
    assert!(pack.text.contains("- 纠正后回应：全部通过"));
    assert_eq!(pack.candidate_count, 2, "形状不影响装箱记账");
}

#[test]
fn test_ledger_old_row_without_kind_backcompat() {
    // 旧台账行（无 kind 字段）反序列化 = QuestionAnswer（serde default
    // 零迁移）；新行 kind 按 snake_case 往返。
    let old_row = r#"{"id":"cand-20261124-001","session_key":"web_1","ts":"2026-11-24T10:05:00+08:00","ask":"问","reply":"User selected: 需要","goal":"目标","result":"结果","fp":"abc"}"#;
    let c: CorrectionCandidate = serde_json::from_str(old_row).unwrap();
    assert_eq!(c.draft.kind, CandidateKind::QuestionAnswer);
    let row = CorrectionCandidate {
        id: "x".into(),
        draft: sample_draft("s1", "问"),
    };
    let back: CorrectionCandidate =
        serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
    assert_eq!(back.draft.kind, CandidateKind::QuestionAnswer);
    let mut corr = sample_draft("s1", "问");
    corr.kind = CandidateKind::Correction;
    let jc = serde_json::to_string(&CorrectionCandidate {
        id: "y".into(),
        draft: corr,
    })
    .unwrap();
    assert!(jc.contains("\"correction\""), "snake_case 序列化：{jc}");
}

// BUG-20261205-053 回归锁：当日序号 u32::MAX 手放候选行 → ingest 诚实 Err
// （旧形态 max+1 debug panic / release 回绕 000，与既有低序号撞车）。
#[test]
fn ingest_overflow_id_errs() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path());
    let today = chrono::Local::now().format("%Y%m%d");
    let row = pack_candidate(&format!("cand-{today}-4294967295"));
    std::fs::create_dir_all(store.candidates_path().parent().unwrap()).unwrap();
    std::fs::write(
        store.candidates_path(),
        format!("{}\n", serde_json::to_string(&row).unwrap()),
    )
    .unwrap();
    let err = store
        .ingest(vec![sample_draft("s9", "问")])
        .expect_err("耗尽必须诚实 Err");
    assert!(err.contains("耗尽"), "{err}");
}

/// BUG-20261222-019：写侧不逐条补尾（BUG-20261222-012 同判据——多写者
/// 热路径补尾竞态）。崩溃残留尾行使其后第一批候选粘行：该物理行 parse
/// 失败由读端逐行隔离丢弃（只损失粘住的一条），其后候选全部完好。
#[test]
fn test_ingest_torn_tail_glue_loss_is_bounded_to_one_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path());
    store.ingest(vec![sample_draft("web_1", "问题甲")]).unwrap();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(store.candidates_path())
            .unwrap();
        f.write_all(&[0xE5]).unwrap();
    }
    store.ingest(vec![sample_draft("web_2", "问题乙")]).unwrap();
    store.ingest(vec![sample_draft("web_3", "问题丙")]).unwrap();
    let all = store.read_all();
    assert_eq!(all.len(), 2, "粘行只损失粘住的一条，其余候选完好");
    let keys: Vec<&str> = all.iter().map(|c| c.draft.session_key.as_str()).collect();
    assert!(
        keys.contains(&"web_1"),
        "撕裂尾之前的候选完好（keys={keys:?}）"
    );
    assert!(
        keys.contains(&"web_3"),
        "粘行之后的候选完好（keys={keys:?}）"
    );
}
