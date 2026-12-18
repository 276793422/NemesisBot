//! compact 域测试。
//!
//! -token 预算尾巴（`token_budget_boundary` + fresh-read 配置 +
//!   `maybe_update_summary` 接线 + 0=旧按条数回退 + tool 对安全）；
//! -七节 schema 指令/解析/回退 + UPDATE 迭代语义（前缀形状不破）；
//! -文件操作台账聚合/注入/累积/上限。
//!
//! 独立测试文件（生产文件只保留声明行，仓库 2026-08-25 纪律）。本文件自建
//! 捕获型 mock provider 与 turn 构造器——`loop/tests.rs` 的同名辅助是模块
//! 私有，跨文件不可复用。

use super::*;
use async_trait::async_trait;

// ---------------------------------------------------------------------------
// 本地辅助：turn 构造器 + 捕获型 LLM provider
// ---------------------------------------------------------------------------

/// 与 `loop/tests.rs` 的 `test_config()` 同形态（那份是模块私有，此处自建）。
fn test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec!["calculator".to_string()],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn turn(role: &str, content: &str) -> crate::types::ConversationTurn {
    crate::types::ConversationTurn {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

/// 带 tool_calls 的 assistant 轮（`arguments` 是 JSON 字符串，同线上形态）。
fn assistant_tool_call(name: &str, arguments: &str) -> crate::types::ConversationTurn {
    let mut t = turn("assistant", "");
    t.tool_calls = vec![crate::types::ToolCallInfo {
        id: format!("tc-{}", name),
        name: name.to_string(),
        arguments: arguments.to_string(),
    }];
    t
}

/// 捕获请求消息 + 固定回复的 mock provider（测试断言请求形态用）。
struct CaptureProvider {
    captured: std::sync::Mutex<Vec<Vec<LlmMessage>>>,
    reply: String,
}

impl CaptureProvider {
    fn new(reply: &str) -> Self {
        Self {
            captured: std::sync::Mutex::new(Vec::new()),
            reply: reply.to_string(),
        }
    }
}

#[async_trait]
impl LlmProvider for CaptureProvider {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.captured.lock().unwrap().push(messages);
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: self.reply.clone(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 一次性回复 "SUMMARY" 的 provider（loop 级接线测试用）。
struct OnceProvider {
    reply: String,
}

#[async_trait]
impl LlmProvider for OnceProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: self.reply.clone(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 七节 schema 合法回复（可带前导客套话）。
fn schema_reply() -> String {
    "## Goal\n实现登录功能\n## Constraints\n（无）\n## Progress\n完成一半\n## Decisions\n用 OAuth\n## Files\n（无）\n## Key Results\n（无）\n## Next Steps\n继续联调\n".to_string()
}

// ---------------------------------------------------------------------------
// token 预算尾巴
// ---------------------------------------------------------------------------

/// 纯函数：预算内尾巴 ≤ 预算；最后一条消息超预算也无条件保留（pi 语义）。
#[test]
fn p5_token_budget_boundary_respects_budget() {
    // 每条 "x".repeat(160) → 160/4 = 40 tokens。
    let mk = || turn("user", &"x".repeat(160));
    let history = vec![mk(), mk(), mk()]; // 3 × 40 tok

    // 预算 100：装下两条（80 ≤ 100），第三条会超 → 边界 1。
    assert_eq!(token_budget_boundary(&history, 100), 1);
    // 预算 70：只装得下最后一条（第二条会到 80 > 70）→ 边界 2。
    assert_eq!(token_budget_boundary(&history, 70), 2);
    // 预算 30：最后一条（40）单独就超预算，仍无条件保留 → 边界 2（异常豁免）。
    assert_eq!(token_budget_boundary(&history, 30), 2);
    // 预算大到吞下全部 → 边界 0（无可摘前缀，不触发）。
    assert_eq!(token_budget_boundary(&history, 100_000), 0);
}

/// 纯函数：预算边界落在 tool 结果上时 tool_safe_boundary 退回父 assistant。
#[test]
fn p5_boundary_backs_off_tool_pair() {
    let mut a_tc = turn("assistant", &"x".repeat(100)); // 25 tok
    a_tc.tool_calls = vec![crate::types::ToolCallInfo {
        id: "c1".to_string(),
        name: "t".to_string(),
        arguments: "{}".to_string(),
    }];
    let history = vec![
        turn("system", "s"),            // 0（1 char → 1 tok）
        turn("user", &"x".repeat(100)), // 1（25 tok）
        a_tc,                           // 2（父 assistant，25 tok）
        turn("tool", &"x".repeat(5)),   // 3（5 chars → 2 tok）
    ];
    // 预算 2：从尾装下 tool(2)，再试父 assistant(25) 会超 → raw=3 恰好落在
    // tool 结果上 → tool_safe 退到父 assistant（2）。
    assert_eq!(token_budget_boundary(&history, 2), 3);
    assert_eq!(tool_safe_boundary(&history, 3), 2);
    // 尾巴不再以孤儿 tool 结果开头。
    assert_ne!(history[tool_safe_boundary(&history, 3)].role, "tool");
}

/// fresh-read：无 config_path → 缺省 20000；有 config → 读盘值（运行中改键
/// 下一轮生效的语义锚点）。
#[test]
fn p5_fresh_read_config_default_and_override() {
    let agent_loop = AgentLoop::new(Box::new(OnceProvider { reply: "S".into() }), test_config());
    assert_eq!(
        agent_loop.current_compact_keep_recent_tokens(),
        20_000,
        "standalone（无 config_path）→ 缺省 20000"
    );

    let cfg_path = std::env::temp_dir().join(format!(
        "nemesis_test_ws2_fresh_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &cfg_path,
        serde_json::json!({"agents": {"defaults": {"compact_keep_recent_tokens": 1234}}})
            .to_string(),
    )
    .unwrap();
    let agent_loop = AgentLoop::new(Box::new(OnceProvider { reply: "S".into() }), test_config());
    agent_loop.set_config_path(cfg_path.clone());
    assert_eq!(
        agent_loop.current_compact_keep_recent_tokens(),
        1234,
        "fresh-read config.json（唯一真相源）"
    );
    // 改盘即生效（无缓存/无重启）。
    std::fs::write(
        &cfg_path,
        // 条目带 context_window=100——窗口已知才不禁自动压缩。
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": 0}},
            "model_list": [{"model_name": "test-model", "context_window": 100}]
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(agent_loop.current_compact_keep_recent_tokens(), 0);
    let _ = std::fs::remove_file(&cfg_path);
}

/// `compact_keep_recent_tokens = 0` → 旧按条数回退（covers = len - K_TARGET）。
#[tokio::test]
async fn p5_zero_budget_falls_back_to_count_semantics() {
    let cfg_path =
        std::env::temp_dir().join(format!("nemesis_test_ws2_zero_{}.json", std::process::id()));
    std::fs::write(
        &cfg_path,
        // 条目带 context_window=100——窗口已知才不禁自动压缩。
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": 0}},
            "model_list": [{"model_name": "test-model", "context_window": 100}]
        })
        .to_string(),
    )
    .unwrap();

    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(OnceProvider {
            reply: "SUMMARY".into(),
        }),
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_config_path(cfg_path.clone());
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(100); // threshold = 75 tokens
    for i in 0..6 {
        instance.add_user_message(&format!("user msg {} with padding to add tokens", i));
        instance.add_assistant_message(
            &format!("assistant reply {} with padding", i),
            Vec::new(),
            None,
        );
    }
    // history = [sys, 6u, 6a] = 13；旧语义边界 = 13 - 6 = 7。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    let cache = instance.get_summary_cache().expect("cache should be set");
    assert_eq!(
        cache.covers_up_to,
        instance.get_history().len() - K_TARGET,
        "0 = 显式回退旧按条数（K_TARGET）路径"
    );
    assert_eq!(cache.text, "SUMMARY");
    let _ = std::fs::remove_file(&cfg_path);
}

/// 默认路径：预算尾巴决定 covers；尾巴不以 tool 结果开头。
#[tokio::test]
async fn p5_maybe_update_summary_token_budget_tail() {
    let cfg_path = std::env::temp_dir().join(format!(
        "nemesis_test_ws2_budget_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &cfg_path,
        // 条目带 context_window=100——窗口已知才不禁自动压缩。
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": 60}},
            "model_list": [{"model_name": "test-model", "context_window": 100}]
        })
        .to_string(),
    )
    .unwrap();

    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(OnceProvider {
            reply: "SUMMARY".into(),
        }),
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_config_path(cfg_path.clone());
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(100); // threshold = 75 tokens
    // 每条 "x".repeat(125) → 50 tokens。预算 60 只装最后 1 条（第二条 100 > 60）
    // → raw = 8（history = [sys + 4u + 4a]），covers 8。
    for _ in 0..4 {
        instance.add_user_message(&"x".repeat(125));
        instance.add_assistant_message(&"x".repeat(125), Vec::new(), None);
    }
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    let cache = instance.get_summary_cache().expect("cache should be set");
    let history = instance.get_history();
    // 预算 60 < 两条 50tok → raw = 8（只装 a8）；F2（钳制删除）后 8 就是
    // 最终边界：尾段以 assistant 开头合法（wire 首条非 system 消息 = 摘要
    // user turn，见 project_history_for_request），比旧语义多折 u7。
    assert_eq!(
        cache.covers_up_to,
        history.len() - 1,
        "预算 60 只装最后一条，钳制删除后 raw 边界直接采纳"
    );
    assert_ne!(
        history[cache.covers_up_to].role, "tool",
        "尾首不得是孤儿 tool 结果（tool_safe_boundary 保留）"
    );
    assert_eq!(cache.text, "SUMMARY");
    let _ = std::fs::remove_file(&cfg_path);
}

// ---------------------------------------------------------------------------
// 结构化 schema + UPDATE 迭代
// ---------------------------------------------------------------------------

/// schema 解析：七节齐 → Some（剥前导客套）；缺一节 / 无标题 → None。
#[test]
fn p6_parse_structured_summary_valid_and_fallback() {
    let reply = format!("好的，以下是摘要：\n{}", schema_reply());
    let parsed = parse_structured_summary(&reply).expect("七节齐 → Some");
    assert!(parsed.starts_with("## Goal"), "从首个 schema 标题截起");
    assert!(!parsed.contains("好的"), "前导客套剥离");
    assert!(parsed.ends_with("继续联调"));

    // 缺一节 → None（调用方回退自由文本）。
    let missing = "## Goal\ng\n## Constraints\nc\n## Progress\np\n## Decisions\nd\n## Files\nf\n## Key Results\nkr\n";
    assert_eq!(parse_structured_summary(missing), None);
    // 纯自由文本 → None。
    assert_eq!(parse_structured_summary("plain text"), None);
}

/// 指令构建：fresh vs UPDATE（旧摘要 + 新增条数嵌入），台账块注入。
#[test]
fn p6_build_summary_instruction_fresh_vs_update() {
    let empty: Vec<FileOp> = Vec::new();
    let no_exec: Vec<String> = Vec::new();

    let fresh = build_summary_instruction(&SummaryUpdate {
        existing: "",
        new_segment_turns: 0,
        ledger: &empty,
        exec_ledger: &no_exec,
    });
    assert!(fresh.contains("简明摘要"));
    for s in SUMMARY_SCHEMA_SECTIONS {
        assert!(fresh.contains(&format!("## {s}")), "schema 节 {s} 必须列出");
    }
    assert!(!fresh.contains("上一版摘要"), "fresh 无旧摘要块");
    assert!(!fresh.contains("UPDATE"));

    let update = build_summary_instruction(&SummaryUpdate {
        existing: "OLD SUMMARY",
        new_segment_turns: 7,
        ledger: &empty,
        exec_ledger: &no_exec,
    });
    assert!(update.contains("UPDATE"), "迭代语义标记");
    assert!(update.contains("约 7 条"), "新增段条数告知模型");
    assert!(update.contains("OLD SUMMARY"), "旧摘要原文嵌入");
    assert!(update.contains("简明摘要"), "UPDATE 同样要求简明");

    let with_ledger = build_summary_instruction(&SummaryUpdate {
        existing: "OLD",
        new_segment_turns: 1,
        ledger: &[FileOp {
            path: "/a.rs".to_string(),
            kind: "write",
        }],
        exec_ledger: &["cargo test".to_string()],
    });
    assert!(with_ledger.contains(FILE_LEDGER_HEADING));
    assert!(with_ledger.contains("- [write] /a.rs"));
    // B51：命令台账块与 Key Results 配套句同现。
    assert!(with_ledger.contains(EXEC_LEDGER_HEADING));
    assert!(with_ledger.contains("- cargo test"));
}

/// UPDATE 走线：existing 非空 → 尾部指令携带旧摘要 + 新增条数；schema 回复
/// 被原样采信。前缀形状不破：覆盖段消息仍是原样结构（指令是最后一条）。
#[tokio::test]
async fn p6_iterative_update_carries_existing_summary() {
    let provider = CaptureProvider::new(&schema_reply());
    let turns = [
        turn("system", "SYS"),
        turn("user", "older question"),
        turn("assistant", "older answer"),
        turn("user", "new question"),
        turn("assistant", "new answer"),
    ];
    let refs: Vec<&crate::types::ConversationTurn> = turns.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD SUMMARY",
        2,
        32_000,
        true,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("LLM 失败不应发生")
    .expect("schema 回复必须被采信");
    assert!(out.summary.contains("## Next Steps"));

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let msgs = &captured[0];
    // 形状：system + 原样覆盖段 + 尾部指令（5 轮）。
    assert_eq!(msgs.len(), 6);
    assert_eq!(msgs[0].role, "system");
    assert_eq!(msgs[0].content, "SYS");
    assert_eq!(msgs[1].content, "older question", "覆盖段原样字节");
    // 指令在最后一条：UPDATE 语义 + 旧摘要 + 新增条数（指令不在 warm 前缀，
    // 改文本不破前缀字节不变纪律）。
    let ins = &msgs.last().unwrap().content;
    assert_eq!(msgs.last().unwrap().role, "user");
    assert!(ins.contains("UPDATE"));
    assert!(ins.contains("OLD SUMMARY"));
    assert!(ins.contains("约 2 条"));
}

/// schema 解析失败 → 自由文本原样采信（不是 None、不 panic、不丢摘要）。
#[tokio::test]
async fn p6_schema_failure_falls_back_to_free_text() {
    let provider = CaptureProvider::new("plain free-form summary");
    let turns = [turn("user", "q"), turn("assistant", "a")];
    let refs: Vec<&crate::types::ConversationTurn> = turns.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "",
        0,
        32_000,
        true,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("LLM 失败不应发生")
    .expect("回退不是 None");
    assert_eq!(out.summary, "plain free-form summary");

    // 收尾函数直测：无台账无省略 → 原样。
    assert_eq!(finalize_summary_text("free", &[], &[], false), "free");
}

// ---------------------------------------------------------------------------
// 文件操作台账
// ---------------------------------------------------------------------------

/// 工具名 → kind 映射 + 忽略面 + 去重（同 path 后声明 kind 覆盖、首现顺序）。
#[test]
fn p7_ledger_tool_mappings_and_dedup() {
    let msgs = vec![
        turn("system", "s"),
        assistant_tool_call("write_file", r#"{"path":"/a.rs"}"#),
        assistant_tool_call("edit_file", r#"{"path":"/b.rs"}"#),
        // 2026-11-06：append_file 并入 edit_file——追加（action=append）
        // 路径由 edit_file 臂记 kind=edit。
        assistant_tool_call("edit_file", r#"{"path":"/c.log","action":"append"}"#),
        assistant_tool_call("delete_file", r#"{"path":"/d.tmp"}"#),
        assistant_tool_call(
            "multiedit",
            r#"{"edits":[{"path":"/e1.rs","old_text":"x","new_text":"y"},{"path":"/e2.rs"}]}"#,
        ),
        // 忽略面：读工具 / 非文件工具 / 空路径 / 坏 JSON / 非 assistant 轮。
        assistant_tool_call("read_file", r#"{"path":"/f.rs"}"#),
        assistant_tool_call("exec", r#"{"command":"rm -rf /"}"#),
        assistant_tool_call("write_file", r#"{"path":""}"#),
        assistant_tool_call("write_file", "not-json"),
        {
            let mut u = turn("user", "hi");
            u.tool_calls = vec![crate::types::ToolCallInfo {
                id: "tc-user".to_string(),
                name: "write_file".to_string(),
                arguments: r#"{"path":"/should-not-count"}"#.to_string(),
            }];
            u
        },
    ];
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();
    let ledger = collect_file_ops_ledger(&refs);
    assert_eq!(
        ledger,
        vec![
            FileOp {
                path: "/a.rs".to_string(),
                kind: "write"
            },
            FileOp {
                path: "/b.rs".to_string(),
                kind: "edit"
            },
            FileOp {
                path: "/c.log".to_string(),
                kind: "edit"
            },
            FileOp {
                path: "/d.tmp".to_string(),
                kind: "delete"
            },
            FileOp {
                path: "/e1.rs".to_string(),
                kind: "edit"
            },
            FileOp {
                path: "/e2.rs".to_string(),
                kind: "edit"
            },
        ]
    );

    // 去重：同 path 后声明 kind 覆盖，首次出现顺序保留。
    let dedup = [
        assistant_tool_call("write_file", r#"{"path":"/x"}"#),
        assistant_tool_call("edit_file", r#"{"path":"/x"}"#),
        assistant_tool_call("edit_file", r#"{"path":"/y"}"#),
        assistant_tool_call("write_file", r#"{"path":"/y"}"#),
    ];
    let drefs: Vec<&crate::types::ConversationTurn> = dedup.iter().collect();
    assert_eq!(
        collect_file_ops_ledger(&drefs),
        vec![
            FileOp {
                path: "/x".to_string(),
                kind: "edit"
            },
            FileOp {
                path: "/y".to_string(),
                kind: "write"
            },
        ]
    );
}

/// 压缩产物含台账节：模型回复没写 Files 细目时，宿主确定性追加
/// （不依赖模型自觉）。
#[tokio::test]
async fn p7_summary_contains_ledger_section() {
    let provider = CaptureProvider::new("plain summary");
    let msgs = [
        turn("system", "SYS"),
        turn("user", "fix the bug"),
        assistant_tool_call("write_file", r#"{"path":"/a.rs"}"#),
        turn("user", "thanks"),
    ];
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "",
        0,
        32_000,
        true,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("LLM 失败不应发生")
    .expect("summary produced");
    assert!(
        out.summary.contains(FILE_LEDGER_HEADING),
        "宿主追加台账节：{}",
        out.summary
    );
    assert!(out.summary.contains("- [write] /a.rs"));

    // 指令里同样有台账块（模型侧引导 + 宿主兜底双保险）。
    let captured = provider.captured.lock().unwrap();
    let ins = &captured[0].last().unwrap().content;
    assert!(ins.contains(FILE_LEDGER_HEADING));
}

/// 台账累积：前缀全量重算——旧摘要已覆盖段的操作随迭代保留在新台账里。
#[tokio::test]
async fn p7_ledger_accumulates_across_iterations() {
    let provider = CaptureProvider::new("S");
    let old_op = assistant_tool_call("write_file", r#"{"path":"/old.rs"}"#);
    let new_op = assistant_tool_call("write_file", r#"{"path":"/new.rs"}"#);

    // 第一次压缩：只覆盖旧段。
    let first = [turn("system", "SYS"), old_op.clone(), turn("user", "u1")];
    let frefs: Vec<&crate::types::ConversationTurn> = first.iter().collect();
    let out1 = summarize_prefix_owned(
        &frefs,
        "",
        0,
        32_000,
        true,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(out1.summary.contains("/old.rs"));
    assert!(!out1.summary.contains("/new.rs"));

    // 第二次压缩（UPDATE）：前缀 = 旧段 + 新段，台账同时含两段操作。
    let second = [
        turn("system", "SYS"),
        old_op,
        turn("user", "u1"),
        new_op,
        turn("user", "u2"),
    ];
    let srefs: Vec<&crate::types::ConversationTurn> = second.iter().collect();
    let out2 = summarize_prefix_owned(
        &srefs,
        "OLD SUMMARY",
        2,
        32_000,
        true,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        out2.summary.contains("/old.rs") && out2.summary.contains("/new.rs"),
        "台账随迭代单调累积（旧段操作不丢）：{}",
        out2.summary
    );
}

/// 台账节渲染：空 → None；超上限截断 + 诚实注记；摘要已含标题不重复追加。
#[test]
fn p7_ledger_section_cap_and_no_duplicate() {
    assert_eq!(format_file_ledger_section(&[]), None);

    let ledger: Vec<FileOp> = (0..55)
        .map(|i| FileOp {
            path: format!("/f{i}.rs"),
            kind: "write",
        })
        .collect();
    let section = format_file_ledger_section(&ledger).unwrap();
    assert!(section.contains("- [write] /f49.rs"));
    assert!(!section.contains("/f50.rs"), "超上限截断");
    assert!(section.contains("（另有 5 个文件操作未逐一列出）"));

    // finalize：摘要已含台账标题 → 不二次追加。
    let reply_with_ledger = format!("{}\n- [write] /a.rs", FILE_LEDGER_HEADING);
    let done = finalize_summary_text(&reply_with_ledger, &ledger, &[], false);
    assert_eq!(done.matches(FILE_LEDGER_HEADING).count(), 1);
}

/// B51 命令台账：提取复用 checks_capture（exec=command 原文 / run_checks=
/// scope/filter 渲染）；非检查类工具 / 空 command / 坏 JSON 不入账；
/// 完全相同命令去重保首现；节渲染超上限截断 + 注记；finalize 按标题
/// 去重兜底；压缩产物端到端含命令台账节。
#[test]
fn p8_exec_ledger_extract_dedup_and_cap() {
    let msgs = vec![
        turn("system", "s"),
        assistant_tool_call("exec", r#"{"command":"cargo test -p nemesis-agent"}"#),
        assistant_tool_call("exec", r#"{"command":"cargo fmt --all --check"}"#),
        // run_checks：scope/filter 渲染形态（与 checks 交付证据同源）。
        assistant_tool_call("run_checks", r#"{"scope":"all"}"#),
        assistant_tool_call("run_checks", r#"{"scope":"changed","filter":"*.rs"}"#),
        // 完全相同命令去重（构建/测试循环高频重复）。
        assistant_tool_call("exec", r#"{"command":"cargo test -p nemesis-agent"}"#),
        // 忽略面：非检查类工具 / 空 command / 坏 JSON / 非 assistant 轮。
        assistant_tool_call("write_file", r#"{"path":"/a.rs"}"#),
        assistant_tool_call("exec", r#"{"command":"  "}"#),
        assistant_tool_call("exec", "not-json"),
        {
            let mut u = turn("user", "hi");
            u.tool_calls = vec![crate::types::ToolCallInfo {
                id: "tc-user".to_string(),
                name: "exec".to_string(),
                arguments: r#"{"command":"should-not-count"}"#.to_string(),
            }];
            u
        },
    ];
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();
    let exec = collect_exec_ledger(&refs);
    assert_eq!(
        exec,
        vec![
            "cargo test -p nemesis-agent".to_string(),
            "cargo fmt --all --check".to_string(),
            "run_checks scope=all".to_string(),
            "run_checks scope=changed filter=*.rs".to_string(),
        ]
    );

    // 节渲染：空 → None；超上限截断 + 诚实注记。
    assert_eq!(format_exec_ledger_section(&[]), None);
    let big: Vec<String> = (0..25).map(|i| format!("cmd{i}")).collect();
    let section = format_exec_ledger_section(&big).unwrap();
    assert!(section.contains("- cmd19"));
    assert!(!section.contains("cmd20"), "超上限截断");
    assert!(section.contains("（另有 5 条已执行命令未逐一列出）"));

    // finalize：摘要已含命令台账标题 → 不二次追加。
    let reply_with_exec = format!("{}\n- cargo test", EXEC_LEDGER_HEADING);
    let done = finalize_summary_text(&reply_with_exec, &[], &exec, false);
    assert_eq!(done.matches(EXEC_LEDGER_HEADING).count(), 1);
    // 两类台账并存：文件在前、命令在后，互不挤掉。
    let both = finalize_summary_text(
        "plain summary",
        &[FileOp {
            path: "/a.rs".to_string(),
            kind: "write",
        }],
        &exec,
        false,
    );
    let f = both.find(FILE_LEDGER_HEADING).unwrap();
    let e = both.find(EXEC_LEDGER_HEADING).unwrap();
    assert!(f < e, "文件台账先于命令台账");
}

/// B51 端到端：覆盖段带 exec 调用 → 摘要产物含命令台账节（宿主追加守卫，
/// 不依赖模型自觉）。
#[tokio::test]
async fn p8_summary_contains_exec_ledger_section() {
    let provider = CaptureProvider::new("plain summary");
    let msgs = [
        turn("system", "SYS"),
        turn("user", "run the tests"),
        assistant_tool_call("exec", r#"{"command":"cargo test"}"#),
        turn("user", "thanks"),
    ];
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();
    let out = summarize_prefix_owned(
        &refs,
        "",
        0,
        32_000,
        true,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("LLM 失败不应发生")
    .expect("free-text 回退不是 None");
    assert!(
        out.summary.contains(EXEC_LEDGER_HEADING) && out.summary.contains("- cargo test"),
        "压缩产物必须含命令台账节：{}",
        out.summary
    );
}

// ---------------------------------------------------------------------------
// G1 修复批：①增量段预算打包 pack_incremental_segment /
// ③降级形态 degraded_turn_content / SummarizeOutcome.consumed 消费边界
// （切片永不单调增长的钉子）。
// 测试文本全部用 "word " 重复 + 短标记——避开 dense_form_extra_tokens
// 的三类加成（≥16 b64ish 连段 / ≥4 位数字组 / JSON 结构符），让
// estimate_tokens 恒等于 len/4，预算断言可精确推导。
// ---------------------------------------------------------------------------

/// 普通句子形态的填充文本（无密集形态加成）。
fn filler(words: usize) -> String {
    "word ".repeat(words)
}

/// 带头尾标记的大轮次：HEAD{i}START 在头部、TAIL{i}END 在尾部、
/// MIDDLE{i}MARK 在约 3000 字符处（clip=2000 时必落被截区）。
fn marked_turn(role: &str, i: usize, words: usize) -> crate::types::ConversationTurn {
    let mut t = turn(role, &format!("HEAD{i}START "));
    let body = filler(words);
    let mid = body.len() / 2;
    t.content
        .push_str(&format!("{}MIDDLE{i}MARK{}", &body[..mid], &body[mid..]));
    t.content.push_str(&format!(" TAIL{i}END"));
    t
}

/// 小轮次（约 words*5 字符）。
fn small_turn(role: &str, i: usize, words: usize) -> crate::types::ConversationTurn {
    turn(role, &format!("MARK{i} {}", filler(words)))
}

#[test]
fn pack_incremental_segment_fits_all_within_budget() {
    let turns: Vec<crate::types::ConversationTurn> =
        (0..3).map(|i| small_turn("user", i, 80)).collect(); // 每条 ~405 字符 ≈ 101 tok
    let valid: Vec<(&crate::types::ConversationTurn, usize)> =
        turns.iter().enumerate().map(|(i, t)| (t, i)).collect();

    let (seg, consumed) = pack_incremental_segment(&valid, 100, 1000); // avail 900
    assert_eq!(seg.len(), 3, "全装下");
    assert_eq!(consumed, Some(3));
}

#[test]
fn pack_incremental_segment_partial_stops_before_overflow() {
    let turns: Vec<crate::types::ConversationTurn> =
        (0..5).map(|i| small_turn("user", i, 320)).collect(); // 每条 ~1605 字符 ≈ 402 tok
    let valid: Vec<(&crate::types::ConversationTurn, usize)> =
        turns.iter().enumerate().map(|(i, t)| (t, i)).collect();

    let (seg, consumed) = pack_incremental_segment(&valid, 500, 2000); // avail 1500 → 3 条（1206）第 4 条超
    assert_eq!(seg.len(), 3, "从旧侧装 3 条");
    assert!(seg[0].content.contains("MARK0"), "首条（最旧）在内");
    assert_eq!(consumed, Some(3));
}

#[test]
fn pack_incremental_segment_first_turn_unconditional() {
    let turns = [marked_turn("user", 0, 2000)]; // ~10000 字符 ≈ 2500 tok
    let valid: Vec<(&crate::types::ConversationTurn, usize)> =
        turns.iter().enumerate().map(|(i, t)| (t, i)).collect();

    // avail 1100 << 单条 2500——首条仍无条件收（真超限由上层处理）。
    let (seg, consumed) = pack_incremental_segment(&valid, 100, 1200);
    assert_eq!(seg.len(), 1);
    assert_eq!(consumed, Some(1));
}

#[test]
fn pack_incremental_segment_never_empty_on_nonempty_valid() {
    let turns: Vec<crate::types::ConversationTurn> =
        (0..2).map(|i| small_turn("user", i, 80)).collect();
    let valid: Vec<(&crate::types::ConversationTurn, usize)> =
        turns.iter().enumerate().map(|(i, t)| (t, i)).collect();

    // instruction ≥ budget → avail 0——首条仍无条件收（永不空段 =
    // 防零折叠卡死防线；旧摘要膨胀的自压兜底在上层按骨架占预算过半
    // 触发，不由 pack 层的空段信号）。
    let (seg, consumed) = pack_incremental_segment(&valid, 1500, 1200);
    assert_eq!(seg.len(), 1);
    assert_eq!(consumed, Some(1));
}

#[test]
fn degraded_turn_content_short_verbatim() {
    assert_eq!(degraded_turn_content("hello world", 2000), "hello world");

    // 恰好 2×clip → 原样（字节不变边界）。
    let exact = filler(800); // 4000 字符 = 2×2000
    assert_eq!(degraded_turn_content(&exact, 2000), exact);
}

#[test]
fn degraded_turn_content_clips_head_tail_with_note() {
    // 中段插唯一标记（filler 是 "word " 循环，任意 10 字符窗口同形，
    // 子串断言必须用唯一标记）。
    let body = filler(2000); // 10000 字符
    let mid = body.len() / 2;
    let content = format!("A{}MIDDLEUNIQUEMARK{}Z", &body[..mid], &body[mid..]);
    // total = 10018 chars → 截断量 10018 - 4000 = 6018。

    let out = degraded_turn_content(&content, 2000);
    // 头 2000 字符（'A' 开头）+ 尾 2000 字符（'Z' 结尾）+ 注记含截断量。
    assert!(out.starts_with('A'));
    assert!(out.ends_with('Z'));
    assert!(out.contains("中间已截断 6018 字符（降级摘要形态）"));
    // 总长有界：头尾 4000 + 注记。
    assert!(out.chars().count() < 4200);
    // 中段唯一标记被截掉。
    assert!(
        !out.contains("MIDDLEUNIQUEMARK"),
        "中段标记必落被截区（head 2000 / tail 2000 之外）"
    );
}

#[test]
fn degraded_turn_content_cjk_counts_by_chars() {
    // 4096 个汉字：clip=2000 → 头尾各 2000 字符（CJK 按 chars 计不按字节）。
    let content: String = "语".repeat(4096);
    let out = degraded_turn_content(&content, 2000);
    assert!(
        out.contains("中间已截断 96 字符（降级摘要形态）"),
        "4096-2×2000=96 字符截断量"
    );
    // 头尾各 2000 字符 + 注记壳（\n[… …]\n 共 6 字符 + 注记 19 字符）。
    assert!(
        (4000..4050).contains(&out.chars().count()),
        "头尾 2000+2000 加注记壳：{}",
        out.chars().count()
    );
}

/// 增量路径单段单发：切片全部装得下 → 恰好 1 次 LLM 调用（旧对半链
/// 是 2 段 2 次）、wire 单条 user bare 形态、consumed = 全切片。
#[tokio::test]
async fn incremental_single_segment_request_and_consumed() {
    let provider = CaptureProvider::new("INC SUMMARY");
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..10 {
        msgs.push(small_turn("user", i, 160)); // 每条 ~805 字符 ≈ 202 tok
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        10,
        32_000,
        true,
        false,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("增量路径成功")
    .expect("增量路径应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1, "预算分段后单段单发（旧对半链 2 次）");
    assert_eq!(captured[0].len(), 1, "bare wire：单条 user 消息");
    assert_eq!(captured[0][0].role, "user");
    let wire = &captured[0][0].content;
    assert!(wire.contains("user: MARK0"), "切片首条在请求里");
    assert!(wire.contains("MARK9"), "切片末条在请求里");
    assert!(wire.contains("OLD"), "UPDATE 指令携带旧摘要");
    assert_eq!(out.consumed, 11, "全切片消费（system 1 + 切片 10）");
    assert!(out.summary.contains("INC SUMMARY"));
}

/// 预算装不下全部切片：从旧侧装满段、新侧留观（consumed < messages.len()
/// ——下轮接力的钉子）；请求只含已消费轮次。
#[tokio::test]
async fn incremental_partial_pack_leaves_tail_observing() {
    let provider = CaptureProvider::new("PARTIAL SUMMARY");
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..6 {
        msgs.push(marked_turn("user", i, 2400)); // 每条 ~12010 字符 ≈ 3003 tok
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        6,
        32_000,
        true,
        false,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("部分打包成功")
    .expect("部分打包应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let wire = &captured[0][0].content;
    assert!(wire.contains("HEAD0START"), "最旧轮先折");
    assert!(wire.contains("HEAD2START"));
    assert!(!wire.contains("HEAD4START"), "装不下的新侧轮留观不进请求");
    // 每条 ~12031 字符 ≈ 3008 tok：4 条 12032 > 段预算 12000 恒装不下
    // → 恒装 3 条，consumed = slice_start(1) + 3 = 4（精确，与骨架无关）。
    assert_eq!(out.consumed, 4, "3 条消费 + 3 条留观");
}

/// ③ 降级形态：degrade=true 段内每轮头尾截断（请求体积有界）；
/// degrade=false 原样（字节不变）。
#[tokio::test]
async fn incremental_degrade_clips_and_non_degrade_verbatim() {
    // degrade=true：MIDDLE 落被截区、注记在、头尾标记在。
    let mut msgs = vec![turn("system", "SYS")];
    msgs.push(marked_turn("user", 0, 1200)); // ~6010 字符
    msgs.push(marked_turn("user", 1, 1200));
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();
    let p_on = CaptureProvider::new("D");
    let out_on = summarize_prefix_owned(
        &refs,
        "OLD",
        2,
        32_000,
        true,
        false,
        true,
        &p_on,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("降级形态成功")
    .expect("降级形态应有产出");
    {
        let wire = &p_on.captured.lock().unwrap()[0][0].content;
        assert!(wire.contains("中间已截断"), "降级注记进请求：{wire}");
        assert!(wire.contains("HEAD0START"), "头部保留");
        assert!(wire.contains("TAIL1END"), "尾部保留");
        assert!(!wire.contains("MIDDLE0MARK"), "中段被截");
    }
    assert_eq!(out_on.consumed, 3);

    // degrade=false：原样字节（MIDDLE 标记在请求里）。
    let mut msgs2 = vec![turn("system", "SYS")];
    msgs2.push(marked_turn("user", 0, 1200));
    msgs2.push(marked_turn("user", 1, 1200));
    let refs2: Vec<&crate::types::ConversationTurn> = msgs2.iter().collect();
    let p_off = CaptureProvider::new("V");
    summarize_prefix_owned(
        &refs2,
        "OLD",
        2,
        32_000,
        true,
        false,
        false,
        &p_off,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("非降级成功");
    let wire = &p_off.captured.lock().unwrap()[0][0].content;
    assert!(wire.contains("MIDDLE0MARK"), "非降级原样");
    assert!(!wire.contains("中间已截断"));
}

/// 超限轮在留观区（未消费范围）→ 不注记省略（只有实际消费的轮次才
/// 可能被省略）。
#[tokio::test]
async fn incremental_oversized_tail_left_observing_no_note() {
    let provider = CaptureProvider::new("S");
    let mut msgs = vec![turn("system", "SYS")];
    msgs.push(small_turn("user", 0, 160));
    msgs.push(small_turn("user", 1, 160));
    msgs.push(turn("user", format!("H {}", filler(14000)).as_str())); // ~70005 字符 ≈ 17502 tok > 16000
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        3,
        32_000,
        true,
        false,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("成功")
    .expect("增量路径应有产出");

    assert_eq!(out.consumed, 3, "两条小轮消费，巨轮留观");
    assert!(
        !out.summary.contains("oversized messages were omitted"),
        "留观巨轮未折叠不该注记省略：{}",
        out.summary
    );
}

/// 超限轮在已消费范围 → 注记省略（诚实化）。
#[tokio::test]
async fn incremental_oversized_within_consumed_noted() {
    let provider = CaptureProvider::new("S");
    let mut msgs = vec![turn("system", "SYS")];
    msgs.push(turn("user", format!("H {}", filler(14000)).as_str()));
    msgs.push(small_turn("user", 1, 160));
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        2,
        32_000,
        true,
        false,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("成功")
    .expect("增量路径应有产出");

    assert_eq!(out.consumed, 3);
    assert!(
        out.summary.contains("oversized messages were omitted"),
        "消费范围内的超限轮注记省略：{}",
        out.summary
    );
}

/// G1 重放 fixture：88K 字符级切片（30 条 × 3000 字符 ≈ 90K）在预算分段
/// 下不再整段进请求——单段 ≤12000 tok、装多少折多少、其余留观。
/// 事故形态（对半两段链：88.6K tail 恒死 → 整链丢弃 → 切片单调增长）
/// 的回归钉。
#[tokio::test]
async fn g1_replay_88k_slice_packed_into_budget() {
    let provider = CaptureProvider::new("G1 SUMMARY");
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..30 {
        msgs.push(small_turn("user", i, 600)); // 每条 ~3005 字符 ≈ 752 tok，总 ~90K
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        30,
        32_000,
        true,
        false,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("预算分段下必须成功（G1 形态回归）")
    .expect("预算分段应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1, "单段单发");
    let wire = &captured[0][0].content;
    assert!(
        wire.len() < 90_000,
        "请求体必须远小于全量切片（预算内）：{}",
        wire.len()
    );
    assert!(wire.contains("MARK0"), "从旧侧打包");
    // 至少消费 8 条（752×8=6016 tok，骨架再大也装得下）、未全消费。
    assert!(out.consumed >= 9, "至少折 8 条切片：got {}", out.consumed);
    assert!(out.consumed < 31, "剩余留观：got {}", out.consumed);
    assert!(out.summary.contains("G1 SUMMARY"));
}

// ---------------------------------------------------------------------------
// 失败注记组装（2026-12-18 全量优先改造配套）：放弃必须说清为什么
// ---------------------------------------------------------------------------

/// 注记正文点明因果链「失败 → 已自动重试仍失败 → 本轮放弃」，原因原文
/// 完整携带（短原因不截断）。
#[test]
fn failed_note_with_reason_carries_chain_and_reason() {
    let note = compaction_failed_note_with_reason("network down");
    assert!(note.contains(COMPACT_FAILED_NOTE.trim_end_matches('。')));
    assert!(note.contains("已自动重试仍失败"), "点明重试已发生：{note}");
    assert!(note.contains("network down"), "原因原文进注记：{note}");
    assert!(note.contains("本轮放弃"), "点明弃用决策：{note}");
}

/// 超长原因 200 字符钳位 + 省略号——上游错误文本千字刷屏不进回执。
#[test]
fn failed_note_truncates_long_reason() {
    let long_reason = "x".repeat(500);
    let note = compaction_failed_note_with_reason(&long_reason);
    let reason_part = note
        .split("已自动重试仍失败：")
        .nth(1)
        .expect("注记必含原因段")
        .trim_end_matches("；本轮放弃。");
    assert!(
        reason_part.chars().count() <= 201,
        "原因段钳位 200 正文 + 省略号：{}",
        reason_part.chars().count()
    );
    assert!(
        reason_part.ends_with('…'),
        "超长加省略号收尾：{reason_part}"
    );
}

/// truncate_reason_for_note 边界：恰 200 不截（逐字节不变）、超长输出
/// 200 正文 + '…'（合计 201）。
#[test]
fn truncate_reason_boundary() {
    let exact = "y".repeat(200);
    assert_eq!(truncate_reason_for_note(&exact), exact, "恰 200 不截");
    let over = "z".repeat(201);
    let t = truncate_reason_for_note(&over);
    assert_eq!(t.chars().count(), 201, "200 正文 + 省略号");
    assert!(t.starts_with(&"z".repeat(200)), "正文 = 头 200 字符");
    assert!(t.ends_with('…'));
}
