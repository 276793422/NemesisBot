//! compact 域测试。
//!
//! -token 预算尾巴（`token_budget_boundary` + fresh-read 配置 +
//!   `maybe_update_summary` 接线 + 0=旧按条数回退 + tool 对安全）；
//! -七节 schema 指令/解析/回退 + UPDATE 迭代语义（前缀形状不破）；
//! -文件/命令台账聚合与 finalize 摘要侧追加/累积/上限；
//! -增量路径单发 + overflow 截断降级重试（2026-12-23 减法手术）；
//! -全量路径先估后发 + 逐级降级（同批：grounding 轮超可行域降级增量 /
//! 首次折叠裁到预算 / 级联 token 质量对半 / 裁到预算纯函数）；
//! -裁到预算有下限 + 舍弃最旧轮 + 产物侧舍弃注记、wire 估算含思维链
//!   （2026-12-23 减法手术二次加固）；
//! -降级梯（三次加固，规则 R）：Clipped 入口零原样首发、裁剪请求逐档
//!   收缩（目标 ÷4、≤3 档）、非超限文案同样按体积性失败处理、同一请求
//!   不重发；机制类用例的玩具窗口退役见 `test_support.rs`（可行窗口 +
//!   钉住触发点）。
//!
//! 独立测试文件（生产文件只保留声明行，仓库 2026-08-25 纪律）。本文件自建
//! 捕获型 mock provider 与 turn 构造器——`loop/tests.rs` 的同名辅助是模块
//! 私有，跨文件不可复用。

use super::test_support::{PINNED_TRIGGER, SUMMARY_WINDOW};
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

/// 按队列依次返回 Ok/Err 的 mock provider（overflow 截断降级重试测试用）。
/// 队空后 panic——测试必须精确计数调用次数（with_one_retry 会把每个 Err
/// 变成两次调用，队列按调用序而非按逻辑尝试排）。
struct SequenceProvider {
    captured: std::sync::Mutex<Vec<Vec<LlmMessage>>>,
    outcomes: std::sync::Mutex<Vec<Result<String, String>>>,
}

impl SequenceProvider {
    fn new(outcomes: Vec<Result<String, String>>) -> Self {
        Self {
            captured: std::sync::Mutex::new(Vec::new()),
            outcomes: std::sync::Mutex::new(outcomes),
        }
    }

    fn call_count(&self) -> usize {
        self.captured.lock().unwrap().len()
    }
}

#[async_trait]
impl LlmProvider for SequenceProvider {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.captured.lock().unwrap().push(messages);
        let mut q = self.outcomes.lock().unwrap();
        if q.is_empty() {
            panic!("SequenceProvider 队列耗尽（调用次数超出预期）");
        }
        match q.remove(0) {
            Ok(content) => Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content,
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            }),
            Err(e) => Err(e),
        }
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
        // 条目带 context_window + compact_context_tokens=PINNED_TRIGGER——
        // 窗口已知才不禁自动压缩；触发点钉 75（可行窗口 SUMMARY_WINDOW，
        // 玩具窗口 100 恒落降级带，见 test_support.rs）。
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": 0}},
            "model_list": [{"model_name": "test-model", "context_window": SUMMARY_WINDOW, "compact_context_tokens": PINNED_TRIGGER}]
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
    instance.set_context_window(SUMMARY_WINDOW); // trigger = 75（PINNED_TRIGGER 钉住）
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
    // 窗口 100 下覆盖段 ≈ 400 tok > 2×窗口 → 首次折叠走降级梯（先估后发
    // 零全量请求；裁到预算饱和 0 → 下限裁剪只留最新 1 轮）：回复原样采用
    // + 产物侧舍弃注记（2026-12-23 减法手术二次加固）。
    assert!(cache.text.starts_with("SUMMARY"), "{}", cache.text);
    assert!(
        cache.text.contains("were left out of this summary"),
        "{}",
        cache.text
    );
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

/// 指令构建：fresh vs UPDATE（旧摘要 + 新增条数嵌入）。台账不进指令
/// （2026-12-23 减法手术：指令内嵌无上限台账曾顶爆内部预算闸；宿主改为
/// finalize 时在摘要侧确定性追加）——回归锁见
/// `summary_instruction_never_embeds_ledgers`（nemesis-prompts tests.rs）。
#[test]
fn p6_build_summary_instruction_fresh_vs_update() {
    let fresh = build_summary_instruction(&SummaryUpdate {
        existing: "",
        new_segment_turns: 0,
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
    });
    assert!(update.contains("UPDATE"), "迭代语义标记");
    assert!(update.contains("约 7 条"), "新增段条数告知模型");
    assert!(update.contains("OLD SUMMARY"), "旧摘要原文嵌入");
    assert!(update.contains("简明摘要"), "UPDATE 同样要求简明");
    assert!(
        !update.contains(FILE_LEDGER_HEADING) && !update.contains(EXEC_LEDGER_HEADING),
        "指令不携带台账块（宿主 finalize 侧追加）"
    );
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
    assert_eq!(finalize_summary_text("free", &[], &[], false, 0), "free");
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

    // 指令不携带台账块（2026-12-23 减法手术）：台账只进 finalize 摘要侧，
    // 请求指令体积与台账规模解耦。
    let captured = provider.captured.lock().unwrap();
    let ins = &captured[0].last().unwrap().content;
    assert!(!ins.contains(FILE_LEDGER_HEADING));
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

/// BUG-20261223-034 回归钉：UPDATE 回复照抄上一版摘要尾部旧台账节时，
/// 不得挡掉宿主追加的当前台账——剥离照抄节 + 追加宿主重算（旧条目由
/// 宿主全前缀重算天然保留，照抄面整体不可信）。旧 contains 守卫会把
/// 持久化台账钉在上一版的形态（缺最新覆盖段，每次迭代都缺）。
#[test]
fn p7_stale_copied_ledger_replaced_by_host_ledger() {
    // 模型回复：正文 + 照抄上一版摘要尾部的旧文件/命令台账（/old.rs、
    // old-cmd——都是上一版覆盖段的东西，本次新增段不在其中）。
    let stale = format!(
        "## Goal\n修完登录 bug\n\n{}\n- [write] /old.rs\n\n{}\n- old-cmd",
        FILE_LEDGER_HEADING, EXEC_LEDGER_HEADING
    );
    // 宿主对完整前缀重算：旧条目 + 新条目都在。
    let ledger = vec![
        FileOp {
            path: "/old.rs".to_string(),
            kind: "write",
        },
        FileOp {
            path: "/new.rs".to_string(),
            kind: "edit",
        },
    ];
    let exec = vec!["old-cmd".to_string(), "new-cmd".to_string()];

    let done = finalize_summary_text(&stale, &ledger, &exec, false, 0);
    assert_eq!(done.matches(FILE_LEDGER_HEADING).count(), 1, "{}", done);
    assert_eq!(done.matches(EXEC_LEDGER_HEADING).count(), 1, "{}", done);
    // 新条目必须在场（旧守卫下这正是会缺的东西）。
    assert!(done.contains("- [edit] /new.rs"), "{}", done);
    assert!(done.contains("- new-cmd"), "{}", done);
    // 旧条目由宿主重算保留（不是照抄面幸存）。
    assert!(done.contains("- [write] /old.rs"), "{}", done);
    assert!(done.contains("- old-cmd"), "{}", done);
    // 条目顺序 = 宿主渲染形态（文件在前命令在后，旧条目在前新条目在后）。
    let f = done.find(FILE_LEDGER_HEADING).unwrap();
    let e = done.find(EXEC_LEDGER_HEADING).unwrap();
    assert!(f < e);
    assert!(done.find("- [write] /old.rs").unwrap() < done.find("- [edit] /new.rs").unwrap());
}

/// BUG-20261223-034 schema 解析路径变体：七节齐的 UPDATE 回复（照抄整个
/// 上一版摘要的典型形态）尾部拖旧台账节——schema 切割后剥掉台账尾，
/// 宿主当前台账追加。
#[test]
fn p7_stale_copied_ledger_schema_parse_path() {
    let stale = format!(
        "前言废话\n\n## Goal\n做完了\n## Constraints\n（无）\n## Progress\n三轮\n## Decisions\n（无）\n## Files\n（无）\n## Key Results\n（无）\n## Next Steps\n继续\n\n{}\n- [write] /old.rs\n\n{}\n- old-cmd",
        FILE_LEDGER_HEADING, EXEC_LEDGER_HEADING
    );
    let ledger = vec![FileOp {
        path: "/new.rs".to_string(),
        kind: "edit",
    }];
    let exec = vec!["new-cmd".to_string()];
    let done = finalize_summary_text(&stale, &ledger, &exec, false, 0);
    // schema 切割生效（前言废话被切掉）+ 照抄台账尾剥离 + 宿主台账追加。
    assert_eq!(done.matches(FILE_LEDGER_HEADING).count(), 1, "{}", done);
    assert_eq!(done.matches(EXEC_LEDGER_HEADING).count(), 1, "{}", done);
    assert!(
        done.contains("- [edit] /new.rs") && done.contains("- new-cmd"),
        "{}",
        done
    );
    assert!(
        !done.contains("/old.rs") && !done.contains("old-cmd"),
        "{}",
        done
    );
    assert!(done.starts_with("## Goal"), "前言被 schema 切割：{}", done);
}

/// 台账节渲染：空 → None；超上限截断 + 诚实注记；finalize 对模型照抄的
/// 台账节剥离 + 宿主重算追加（BUG-20261223-034 契约）。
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

    // finalize：模型照抄的台账节剥掉（BUG-20261223-034），宿主重算的
    // 当前台账追加（本例 /a.rs 不在宿主台账里，照抄节剥离后消失）。
    let reply_with_ledger = format!("{}\n- [write] /a.rs", FILE_LEDGER_HEADING);
    let done = finalize_summary_text(&reply_with_ledger, &ledger, &[], false, 0);
    assert_eq!(done.matches(FILE_LEDGER_HEADING).count(), 1);
    assert!(
        !done.lines().any(|l| l == "- [write] /a.rs"),
        "照抄的陈旧条目被剥离：{}",
        done
    );
    assert!(done.contains("- [write] /f49.rs"), "宿主台账在场：{}", done);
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

    // finalize：模型照抄的命令台账节剥掉（BUG-20261223-034），宿主重算的
    // 当前命令台账追加（照抄的裸 `- cargo test` 不在宿主台账里，被剥离）。
    let reply_with_exec = format!("{}\n- cargo test", EXEC_LEDGER_HEADING);
    let done = finalize_summary_text(&reply_with_exec, &[], &exec, false, 0);
    assert_eq!(done.matches(EXEC_LEDGER_HEADING).count(), 1);
    assert!(
        !done.lines().any(|l| l == "- cargo test"),
        "照抄的陈旧条目被剥离（宿主条目是完整命令串）：{}",
        done
    );
    assert!(
        done.contains("- cargo test -p nemesis-agent"),
        "宿主命令台账在场：{}",
        done
    );
    // 模型照抄但宿主台账为空：照抄节剥掉后命令台账节整节缺席（不保留
    // 未经宿主核对的条目）。
    let done_empty = finalize_summary_text(&reply_with_exec, &[], &[], false, 0);
    assert_eq!(done_empty.matches(EXEC_LEDGER_HEADING).count(), 0);
    assert!(!done_empty.contains("cargo test"), "照抄条目不残留");
    // 两类台账并存：文件在前、命令在后，互不挤掉。
    let both = finalize_summary_text(
        "plain summary",
        &[FileOp {
            path: "/a.rs".to_string(),
            kind: "write",
        }],
        &exec,
        false,
        0,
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
// G1 修复批（2026-12-23 减法手术后口径）：增量路径单发 /
// overflow 截断降级 degraded_turn_content / SummarizeOutcome.consumed
// 消费边界（切片永不单调增长的钉子）。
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

/// 大切片不再预算分段（2026-12-23 减法手术）：超段预算的切片整段一次
/// 单发（装不装得下只有上游知道，超限走 overflow 截断降级重试），成功即
/// 全消费——旧「从旧侧装满段、新侧留观」的打包语义退役。
#[tokio::test]
async fn incremental_oversized_slice_single_call_full_consumption() {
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
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("单发成功")
    .expect("单发应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1, "无打包：整切片一次单发");
    let wire = &captured[0][0].content;
    assert!(wire.contains("HEAD0START"), "最旧轮在内");
    assert!(wire.contains("HEAD5START"), "最末轮也在内（无留观截断）");
    assert_eq!(out.consumed, 7, "全切片消费（system 1 + 6 条）");
}

/// ③ overflow 反应式降级（2026-12-23 减法手术）：整段单发撞 overflow
/// 形态错误 → 每轮头尾截断重试一次成功。with_one_retry 把首个 Err 变成
/// 两次调用，队列按调用序排：[overflow, overflow, clip 后成功]。
#[tokio::test]
async fn incremental_overflow_error_triggers_clip_retry() {
    const OVERFLOW: &str = "prompt is too long: 32768 tokens > 16000 maximum";
    let provider = SequenceProvider::new(vec![
        Err(OVERFLOW.to_string()),
        Err(OVERFLOW.to_string()),
        Ok("CLIP SUMMARY".to_string()),
    ]);
    let mut msgs = vec![turn("system", "SYS")];
    msgs.push(marked_turn("user", 0, 1200)); // ~6010 字符 ≈ 1503 tok
    msgs.push(marked_turn("user", 1, 1200));
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        2,
        32_000,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("截断降级重试成功")
    .expect("截断降级应有产出");

    assert_eq!(provider.call_count(), 3, "2 发原样 overflow + 1 发截断重试");
    let captured = provider.captured.lock().unwrap();
    // 前两发原样（MIDDLE 标记在）。
    assert!(captured[0][0].content.contains("MIDDLE0MARK"), "首发原样");
    assert!(captured[1][0].content.contains("MIDDLE0MARK"), "重试仍原样");
    // 第三发截断形态：头尾在、中段被截、注记在。
    let clipped_wire = &captured[2][0].content;
    assert!(clipped_wire.contains("HEAD0START"), "头部保留");
    assert!(clipped_wire.contains("TAIL1END"), "尾部保留");
    assert!(!clipped_wire.contains("MIDDLE0MARK"), "中段被截");
    assert!(clipped_wire.contains("中间已截断"), "截断注记进请求");
    assert_eq!(out.summary, "CLIP SUMMARY");
    assert_eq!(out.consumed, 3, "全切片消费（system 1 + 2 条）");
}

/// 非 overflow 错误不触发截断降级：with_one_retry 两次同败后原样上抛
/// （失败退避语义由调用方处置）。
#[tokio::test]
async fn incremental_non_overflow_error_propagates_without_clip() {
    let provider = SequenceProvider::new(vec![
        Err("quota exceeded".to_string()),
        Err("quota exceeded again".to_string()),
    ]);
    let mut msgs = vec![turn("system", "SYS")];
    msgs.push(marked_turn("user", 0, 1200));
    msgs.push(marked_turn("user", 1, 1200));
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let reason = summarize_prefix_owned(
        &refs,
        "OLD",
        2,
        32_000,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect_err("非 overflow 失败必须原样上抛");
    assert!(
        reason.contains("quota exceeded again"),
        "第二次错误文本透传：{reason}"
    );
    assert_eq!(
        provider.call_count(),
        2,
        "with_one_retry 两发即止，无截断第三发"
    );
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

/// G1 重放 fixture：88K 字符级切片（30 条 × 3000 字符 ≈ 90K）整段一次
/// 单发（2026-12-23 减法手术：无预算分段、无内部闸——装不装得下只有上游
/// 知道，超限走 overflow 截断降级）。事故形态（对半两段链：88.6K tail
/// 恒死 → 整链丢弃 → 切片单调增长）的回归钉：任何形态下切片必须推进、
/// 永不单调增长。
#[tokio::test]
async fn g1_replay_88k_slice_single_call_full_consumption() {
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
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("单发必须成功（G1 形态回归）")
    .expect("单发应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1, "单段单发（无预算分段）");
    let wire = &captured[0][0].content;
    assert!(wire.contains("MARK0"), "切片首条在请求里");
    assert!(wire.contains("MARK29"), "切片末条也在（整段直发）");
    assert_eq!(out.consumed, 31, "全切片消费（system 1 + 30 条）");
    assert!(out.summary.contains("G1 SUMMARY"));
}

// ---------------------------------------------------------------------------
// 失败注记组装（2026-12-18 全量优先改造配套）：放弃必须说清为什么
// ---------------------------------------------------------------------------

/// 注记正文点明因果链「失败 → 已自动重试仍失败 → 本轮放弃」，原因原文
/// 完整携带（短原因不截断），并交代退避去向（2026-12-23 减法手术：600s
/// 有界退避替代旧「稍后重试」空话——多久后自动重试、手动可立即重试）。
#[test]
fn failed_note_with_reason_carries_chain_and_reason() {
    let note = compaction_failed_note_with_reason("network down");
    assert!(note.contains("摘要未能生成"), "点明失败：{note}");
    assert!(note.contains("已自动重试仍失败"), "点明重试已发生：{note}");
    assert!(note.contains("network down"), "原因原文进注记：{note}");
    assert!(note.contains("本轮放弃"), "点明弃用决策：{note}");
    assert!(
        note.contains(&compaction_backoff_hint()),
        "退避去向进注记：{note}"
    );
}

/// 退避去向说明与退避常量同源：分钟数由 `COMPACT_FAILURE_BACKOFF_SECS`
/// 推导（改常量文案自动跟随——钉死「说明与实际等待不一致」），并指明
/// 手动 /compact 可立即重试。
#[test]
fn failed_note_interval_matches_backoff_constant() {
    assert_eq!(
        COMPACT_FAILURE_BACKOFF_SECS / 60,
        10,
        "退避 10 分钟（每会话至多每 10 分钟一次摘要尝试的成本上界）"
    );
    let hint = compaction_backoff_hint();
    assert!(hint.contains("约 10 分钟后自动重试"), "{hint}");
    assert!(hint.contains("/compact"), "{hint}");
    assert!(compaction_failed_note_with_reason("x").contains(&hint));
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
        .split("；本轮放弃")
        .next()
        .expect("原因段以「；本轮放弃」收界");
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

// ---------------------------------------------------------------------------
// 全量路径「先估后发 + 逐级降级」（2026-12-23 减法手术 · grounding 漏洞
// 补丁）：全前缀请求体积随会话长度无界增长，旧形态在超可行域处 Err →
// 失败退避 → 计数不动 → 每次触发重走同一条必败路径 = 永久失败。现在
// 每一级请求体积都有构造上界，产物以 `SummarizeOutcome::grounded`
// 自报实际走成的那条。
// 巨轮 marked_turn(_, 2400) ≈ 3009 tok；窗口 32K 下：≤ 10 条 = 单请求带
// （≤ 32K）、11-21 条 = 直接级联带（≤ 64K）、≥ 22 条 = 不可行带。
// ---------------------------------------------------------------------------

const OVERFLOW_ERR: &str = "prompt is too long: 45000 tokens > 32000 maximum";

/// 带宽（覆盖段估算）→ 级联前半被上游判超限 → 转降级梯 → 增量折叠成功。
/// 队列按调用序：级联前半 attempt + retry 两发 overflow，降级增量一发。
#[tokio::test]
async fn grounding_cascade_overflow_degrades_to_incremental() {
    let provider = SequenceProvider::new(vec![
        Err(OVERFLOW_ERR.to_string()),
        Err(OVERFLOW_ERR.to_string()),
        Ok("FALLBACK INC".to_string()),
    ]);
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..15 {
        msgs.push(marked_turn("user", i, 2400)); // 15 条 ≈ 45K ∈ (32K, 64K]
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        4,
        32_000,
        true,
        true,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("级联超限后降级不是失败")
    .expect("降级增量应有产出");

    assert_eq!(
        provider.call_count(),
        3,
        "跳过单请求：级联前半 2（attempt + retry）+ 降级增量 1"
    );
    let captured = provider.captured.lock().unwrap();
    // 调用 1/2 = 级联前半（结构化 batch wire：system + 前半原文 + 指令）。
    assert!(captured[0].len() > 1, "级联 = 结构化多消息 wire");
    assert_eq!(
        captured[0][0].role, "system",
        "batch wire 以 system 锚定前缀"
    );
    let part1 = captured[0]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<String>();
    assert!(
        part1.contains("HEAD0START") && !part1.contains("HEAD8START"),
        "前半 = 前 8 条（token 质量对半）：{part1}"
    );
    // 调用 3 = 降级增量（单条 user bare，只含新增段）。
    assert_eq!(captured[2].len(), 1, "降级增量 = bare wire 单条 user");
    let wire = &captured[2][0].content;
    assert!(wire.contains("OLD"), "UPDATE 指令携带旧摘要");
    assert!(
        wire.contains("HEAD11START") && wire.contains("HEAD14START"),
        "只摘新增段（末 4 条）"
    );
    assert!(!wire.contains("HEAD10START"), "已覆盖段不进请求");
    assert!(out.summary.contains("FALLBACK INC"));
    assert_eq!(out.consumed, refs.len(), "增量折叠全切片消费");
    assert!(!out.grounded, "降级轮自报未校准（调用方计数 +1，不归零）");
}

/// grounding 轮覆盖段按估算 > 2×窗口（级联也装不下）→ **零全量/级联
/// 请求**直接降级为增量折叠（默认配置下第 8 次采纳后的稳态：每周期折叠
/// 量约占窗口六成，前缀早已超可行域）。
#[tokio::test]
async fn grounding_prefix_beyond_feasible_degrades_to_incremental() {
    let provider = CaptureProvider::new("DEGRADED SUMMARY");
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..24 {
        msgs.push(marked_turn("user", i, 2400)); // 24 条 ≈ 72K > 2×32K
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD GROUNDING",
        4,
        32_000,
        true,
        true,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("grounding 降级不是失败")
    .expect("降级增量应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(
        captured.len(),
        1,
        "全量/级联按估算不可行一次都不发 + 增量 1 发"
    );
    assert_eq!(captured[0].len(), 1, "降级增量 = bare wire 单条 user");
    let wire = &captured[0][0].content;
    assert!(wire.contains("OLD GROUNDING"), "UPDATE 指令携带旧摘要");
    assert!(
        wire.contains("HEAD20START") && wire.contains("HEAD23START"),
        "只摘新增段（末 4 条）"
    );
    assert!(!wire.contains("HEAD19START"), "已覆盖段不进请求");
    assert!(!wire.contains("HEAD0START"), "全前缀不进请求");
    assert!(out.summary.contains("DEGRADED SUMMARY"));
    assert_eq!(out.consumed, refs.len(), "增量折叠全切片消费");
    assert!(!out.grounded, "降级轮自报未校准");
}

/// grounding 轮非超限失败**不降级**（估算 ≤ 窗口 → 单请求；超时/网络类
/// 错误内层重试后原文本上抛——服务器忙/网络断时换形态重发照样失败，
/// 还多烧调用；退避由调用方处置）。
#[tokio::test]
async fn grounding_non_overflow_failure_propagates_without_degrade() {
    let provider = SequenceProvider::new(vec![
        Err("upstream 500".to_string()),
        Err("upstream 500 again".to_string()),
    ]);
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..4 {
        msgs.push(marked_turn("user", i, 2400)); // 4 条 ≈ 12K ≤ 32K → 单请求
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let reason = summarize_prefix_owned(
        &refs,
        "OLD",
        4,
        32_000,
        true,
        true,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect_err("非超限失败必须原样上抛");
    assert!(
        reason.contains("upstream 500 again"),
        "第二次错误文本透传：{reason}"
    );
    assert_eq!(
        provider.call_count(),
        2,
        "单请求 attempt + retry 即止——不降级增量"
    );
}

/// 覆盖段按估算落在 (窗口, 2×窗口]：全量单请求注定超限 → 不发，直接
/// 级联（2 次调用：前半 fresh + 后半带前半摘要），成功 = 全前缀重摘。
#[tokio::test]
async fn over_window_estimate_cascades_directly_and_succeeds() {
    let provider = CaptureProvider::new("CASCADE FINAL");
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..15 {
        msgs.push(marked_turn("user", i, 2400)); // 15 条 ≈ 45K ∈ (32K, 64K]
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        4,
        32_000,
        true,
        true,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("级联成功")
    .expect("级联应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 2, "跳过单请求：级联恰好 2 发");
    let part1 = captured[0]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<String>();
    assert!(
        part1.contains("HEAD0START") && !part1.contains("HEAD8START"),
        "前半原文（fresh，无旧摘要）：{part1}"
    );
    assert!(!part1.contains("OLD"), "第一次保持 fresh 常规摘要");
    let part2 = captured[1]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<String>();
    assert!(
        part2.contains("CASCADE FINAL"),
        "前半摘要作为 preamble 进第二次级联请求"
    );
    assert!(
        part2.contains("HEAD14START") && !part2.contains("HEAD7START"),
        "后半原文（不重复前半）"
    );
    assert!(part2.contains("OLD"), "UPDATE 旧摘要挂第二次调用");
    assert_eq!(out.consumed, refs.len(), "级联全量 = 整个前缀消费");
    assert!(out.grounded, "级联成功 = 全前缀重摘（计数归零）");
}

/// 首次折叠（existing 空）级联仍超限 → 裁到预算 bare-concat 重发一次
/// 成功（有损摘要换会话存活——会话恢复丢摘要缓存/切到小窗口模型后的
/// 活性兜底）。队列按调用序：级联前半 Ok，后半 attempt + retry 两发
/// overflow，裁后一发 Ok。
#[tokio::test]
async fn first_fold_cascade_overflow_falls_back_to_clipped() {
    let provider = SequenceProvider::new(vec![
        Ok("P1 SUMMARY".to_string()),
        Err(OVERFLOW_ERR.to_string()),
        Err(OVERFLOW_ERR.to_string()),
        Ok("CLIPPED FULL".to_string()),
    ]);
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..12 {
        msgs.push(marked_turn("user", i, 2400)); // 12 条 ≈ 36K ∈ (32K, 64K]
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "",
        12,
        32_000,
        true,
        true,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("级联超限后裁到预算不是失败")
    .expect("裁后重发应有产出");

    assert_eq!(
        provider.call_count(),
        4,
        "级联前半 1 + 后半 2（attempt + retry）+ 裁后 1"
    );
    let captured = provider.captured.lock().unwrap();
    // 调用 2 = 级联第二次：前半摘要 preamble + 后半原文。
    let part2 = captured[1]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<String>();
    assert!(
        part2.contains("P1 SUMMARY"),
        "前半摘要作为 preamble 进第二次级联请求"
    );
    // 调用 4 = 裁到预算：单条 user bare，每轮头尾保留、中段截断注记。
    assert_eq!(captured[3].len(), 1, "裁到预算 = bare wire 单条 user");
    let wire = &captured[3][0].content;
    assert!(wire.contains("中间已截断"), "截断注记进请求");
    assert!(
        wire.contains("HEAD0START") && wire.contains("TAIL11END"),
        "头尾保留"
    );
    assert!(
        !wire.contains("MIDDLE0MARK") && !wire.contains("MIDDLE6MARK"),
        "中段被截"
    );
    assert!(
        wire.chars().count() < 40_000,
        "裁后请求体积有界（原文 ≈ 144K 字符）：{}",
        wire.chars().count()
    );
    assert!(out.summary.contains("CLIPPED FULL"));
    assert_eq!(out.consumed, refs.len(), "裁到预算全量 = 整个前缀消费");
    assert!(out.grounded, "裁到预算全量按全前缀重摘计（归零）");
}

/// 首次折叠覆盖段按估算 > 2×窗口且旧摘要为空（无增量可降）→ 同样零
/// 全量/级联请求，直接裁到预算。
#[tokio::test]
async fn first_fold_beyond_feasible_clips_without_any_full_request() {
    let provider = CaptureProvider::new("CLIPPED");
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..24 {
        msgs.push(marked_turn("user", i, 2400)); // 24 条 ≈ 72K > 2×32K
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "",
        24,
        32_000,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("裁到预算不是失败")
    .expect("裁后重发应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1, "全量/级联一次都不发 + 裁后 1 发");
    assert_eq!(captured[0].len(), 1, "bare wire 单条 user");
    let wire = &captured[0][0].content;
    assert!(wire.contains("中间已截断"), "截断注记进请求");
    assert!(
        wire.contains("HEAD0START") && wire.contains("TAIL23END"),
        "头尾保留"
    );
    assert!(
        !wire.contains("MIDDLE12MARK"),
        "中段被截（裁到预算 ≤ 11392 tok）"
    );
    assert!(out.summary.contains("CLIPPED"));
    assert_eq!(out.consumed, refs.len());
    assert!(out.grounded);
}

/// 首次折叠 + 大量短轮（会话恢复丢了摘要缓存的典型形态，2026-12-23
/// 二次加固）：覆盖段 400×≈202 ≈ 81K > 2×32K → 零全量/级联请求；裁到
/// 预算时均裁到下限（每轮 ≈ 92 tok）仍装不下 11K 预算 → 从最旧一侧
/// 舍弃直到装下。旧形态在这里一路减半到 clip=0：400 行截断注记 + 零
/// 对话内容照样超预算，或窗口稍大时被采纳为「摘要」。现在保留轮恒有
/// 实内容、被舍弃轮数在产物侧如实注记、消费边界越过被舍弃轮（covers
/// 推进，不卡在缝里）。
#[tokio::test]
async fn first_fold_many_short_turns_drops_oldest_and_notes() {
    let provider = CaptureProvider::new("CLIPPED MANY");
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..400 {
        msgs.push(small_turn("user", i, 160)); // 400 条 ≈ 81K > 2×32K
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "",
        400,
        32_000,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("裁到预算不是失败")
    .expect("裁后重发应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1, "全量/级联一次都不发 + 裁后 1 发");
    assert_eq!(captured[0].len(), 1, "bare wire 单条 user");
    let wire = &captured[0][0].content;
    // 请求里实际保留的轮（按唯一头部标记计数）：最新轮在、最旧轮不在、
    // 保留的是连续后缀。
    let kept: Vec<usize> = (0..400)
        .filter(|&i| wire.contains(&format!("MARK{i} ")))
        .collect();
    assert_eq!(kept.last(), Some(&399), "最新轮保留");
    assert!(kept[0] > 100, "最旧轮被舍弃：首留 MARK{}", kept[0]);
    assert!(
        kept.windows(2).all(|w| w[1] == w[0] + 1),
        "保留的是连续后缀"
    );
    assert!(wire.contains("中间已截断"), "保留轮均已裁");
    // 裁后请求体积有界：≈ 预算 + 指令骨架（原文 ≈ 81K tok）。
    let target = degrade_target_tokens(32_000, "");
    let wire_tokens = crate::session::estimate_tokens(wire);
    assert!(
        wire_tokens <= target + SUMMARY_INSTRUCTION_RESERVE_TOKENS + 4 * kept.len(),
        "裁后请求 ≤ 目标 + 指令余量 + 行框架：{wire_tokens} vs {target}"
    );
    let dropped = 400 - kept.len();
    assert!(dropped > 100, "确实走了舍弃最旧轮：dropped={dropped}");
    assert!(out.summary.contains("CLIPPED MANY"));
    assert!(
        out.summary.contains(&format!(
            "The oldest {dropped} messages were left out of this summary"
        )),
        "被舍弃轮数在产物侧如实注记：{}",
        out.summary
    );
    assert_eq!(out.consumed, refs.len(), "消费边界越过被舍弃轮");
    assert!(out.grounded);
}

/// 增量新增段按估算 > 2×窗口（规则 R）→ 原样首发零调用，直接进降级梯：
/// 裁到预算（保留连续后缀、舍弃最旧轮）一发成功即采纳。指令里的「末尾约
/// N 条新增」按**实际请求轮数**，产物侧注记被舍弃轮数，consumed 仍越过
/// 被舍弃轮。
#[tokio::test]
async fn incremental_beyond_feasible_ladder_drops_oldest_and_notes() {
    let provider = SequenceProvider::new(vec![Ok("INC CLIPPED".to_string())]);
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..400 {
        msgs.push(small_turn("user", i, 160)); // 新增段 400 条 ≈ 81K > 2×窗口
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        400,
        32_000,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("按估算超窗不是失败：降级梯兜底")
    .expect("梯第 1 档应有产出");

    assert_eq!(
        provider.call_count(),
        1,
        "est > 2×窗口 → Clipped 入口零原样首发，梯第 1 档一发成功"
    );
    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured[0].len(), 1, "梯 = bare 单条 wire");
    // 裁剪请求：舍弃最旧轮的连续后缀。
    let wire = &captured[0][0].content;
    let kept: Vec<usize> = (0..400)
        .filter(|&i| wire.contains(&format!("MARK{i} ")))
        .collect();
    assert_eq!(kept.last(), Some(&399), "最新轮保留");
    let dropped = 400 - kept.len();
    assert!(dropped > 100, "确实走了舍弃最旧轮：dropped={dropped}");
    assert_eq!(kept[0], dropped, "保留的是连续后缀");
    assert!(
        wire.contains(&format!("末尾约 {} 条消息", kept.len())),
        "指令 N 与实际请求轮数一致：{}",
        kept.len()
    );
    assert!(wire.contains("OLD"), "UPDATE 指令携带旧摘要");
    assert!(out.summary.contains("INC CLIPPED"));
    assert!(
        out.summary.contains(&format!(
            "The oldest {dropped} messages were left out of this summary"
        )),
        "被舍弃轮数在产物侧如实注记：{}",
        out.summary
    );
    assert_eq!(out.consumed, refs.len(), "消费边界越过被舍弃轮");
    assert!(!out.grounded);
}

/// 增量切片全是 tool 往返（零 valid 轮）→ 携带旧摘要零调用前进到
/// `messages.len()`。坐标系修正：旧值 `slice.len()` 在切片起点 > 0 时会让
/// covers **倒退**（已折叠内容重新落回逐字区）。
#[tokio::test]
async fn incremental_all_tool_slice_advances_to_full_length() {
    let provider = CaptureProvider::new("NEVER USED");
    let msgs = [
        turn("system", "SYS"),
        small_turn("user", 0, 160),
        small_turn("user", 1, 160),
        turn("tool", "result 0"),
        turn("tool", "result 1"),
    ];
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        2,
        32_000,
        true,
        false,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("零调用诚实折叠")
    .expect("携带旧摘要前进");

    assert_eq!(provider.captured.lock().unwrap().len(), 0, "零 LLM 调用");
    assert_eq!(out.summary, "OLD");
    assert_eq!(
        out.consumed,
        msgs.len(),
        "covers 前进到整个 messages（切片起点 3 + 切片 2，不倒退）"
    );
    assert!(!out.grounded);
}

/// 「裁到预算」目标 token：窗口扣除摘要输出预算/旧摘要/指令余量后对半
/// （另一半留给估算误差与上游窗口余量）；输出预算 = min(8192, 半窗)——
/// 窗口 ≥ 16K 是固定 8192，小窗口按半窗计（固定 8192 会把 8K/4K 窗口的
/// 预算压到 0，裁到预算退化成只留最新 1 轮），16K 处连续；窗口极小时
/// 饱和到 0。
#[test]
fn degrade_target_tokens_formula_and_saturation() {
    assert_eq!(degrade_target_tokens(32_000, ""), 11_392);
    // 旧摘要（UPDATE 指令内嵌一份）计入扣除项：20000 字符 = 5000 tok。
    assert_eq!(degrade_target_tokens(32_000, &filler(4000)), 8_892);

    // 输出预算封顶半窗：16K 处两式同为 3584（连续）；8K = (8192−4096−1024)/2。
    assert_eq!(degrade_target_tokens(16_384, ""), 3_584);
    assert_eq!(degrade_target_tokens(8_192, ""), 1_536);
    // 4K 窗口 + 旧摘要 "old"（1 tok）：(4000 − 2000 − 1 − 1024)/2 = 487。
    assert_eq!(degrade_target_tokens(4_000, "old"), 487, "小窗口不再饱和 0");
    // 窗口扣除半窗输出预算后不够指令余量 → 饱和 0（裁剪退到只留最新轮）。
    assert_eq!(degrade_target_tokens(1_000, ""), 0);
    assert_eq!(degrade_target_tokens(100, ""), 0);
}

/// 裁到预算第一段：clip 自起始值逐次减半直到裁后估算 ≤ 预算（构造保证，
/// 与轮次长短无关——旧「固定 2000 截断重试一次」在全是中等轮的切片上
/// 等于原样重发）；预算够 = 条数不变、不丢轮。
#[test]
fn clip_turns_to_budget_halves_until_fit() {
    let turns: Vec<crate::types::ConversationTurn> =
        (0..10).map(|i| marked_turn("user", i, 1200)).collect(); // 每条 ≈ 1509 tok
    let refs: Vec<&crate::types::ConversationTurn> = turns.iter().collect();

    let clipped = clip_turns_to_budget(&refs, 3_000);
    assert_eq!(clipped.turns.len(), 10, "条数不变（只裁内容不丢轮）");
    assert_eq!(clipped.dropped_oldest, 0, "预算够 = 不舍弃");
    assert!(
        estimate_bare_wire_tokens(&clipped.turns) <= 3_000,
        "裁后估算 ≤ 预算：{}",
        estimate_bare_wire_tokens(&clipped.turns)
    );
    // clip=2000（10×1011）/1000（10×511）都装不下 → 500（10×261）：
    // 头尾各 500 字符保留、中段标记被截。
    for (i, t) in clipped.turns.iter().enumerate() {
        assert!(
            t.content.starts_with(&format!("HEAD{i}START")),
            "头部保留：{}",
            &t.content[..40]
        );
        assert!(t.content.ends_with(&format!("TAIL{i}END")), "尾部保留");
        assert!(!t.content.contains("MIDDLE"), "中段标记被截");
        assert!(
            (1_000..1_100).contains(&t.content.chars().count()),
            "停在 clip=500（未多裁）：{}",
            t.content.chars().count()
        );
    }

    // 全是短轮（每条短于 2×起始 clip → 原样保留）：预算够 = 原样。
    let shorts: Vec<crate::types::ConversationTurn> =
        (0..10).map(|i| small_turn("user", i, 160)).collect(); // 每条 ≈ 202 tok
    let srefs: Vec<&crate::types::ConversationTurn> = shorts.iter().collect();
    let kept = clip_turns_to_budget(&srefs, 3_000);
    assert_eq!(kept.dropped_oldest, 0);
    assert!(
        kept.turns
            .iter()
            .zip(shorts.iter())
            .all(|(a, b)| a.content == b.content),
        "10×206 ≤ 3000：起始 clip 下短轮逐字不变"
    );
}

/// 裁到预算第二段（2026-12-23 二次加固）：clip 已到下限仍超预算 → 保持
/// 下限裁剪、从最旧一侧整条舍弃直到装下；预算 0 也**至少保留最新 1 条**
/// ——旧形态一路减半到 clip=0，条数多/窗口小时每轮只剩一行截断注记，
/// 零对话内容的请求被采纳为摘要并把 covers 推过整段前缀。现在保留轮
/// 恒有头尾各 ≥ 下限字符的实内容，被舍弃轮数如实回报（调用方产物侧
/// 注记）。
#[test]
fn clip_turns_to_budget_drops_oldest_at_floor() {
    let turns: Vec<crate::types::ConversationTurn> =
        (0..10).map(|i| marked_turn("user", i, 2400)).collect();
    let refs: Vec<&crate::types::ConversationTurn> = turns.iter().collect();

    // 预算 0：下限裁剪后仍 > 0 → 舍弃最旧 9 条，只留最新 1 条。
    let one = clip_turns_to_budget(&refs, 0);
    assert_eq!(one.dropped_oldest, 9);
    assert_eq!(one.turns.len(), 1, "至少保留最新 1 条");
    let kept = &one.turns[0];
    assert!(kept.content.starts_with("HEAD9START"), "留的是最新轮");
    assert!(kept.content.ends_with("TAIL9END"));
    assert!(kept.content.contains("中间已截断"), "下限裁剪生效");
    assert!(!kept.content.contains("MIDDLE9MARK"), "中段被截");
    assert!(
        kept.content.chars().count() >= 2 * COMPACT_DEGRADE_CLIP_FLOOR_CHARS,
        "保留轮恒有头尾各 ≥ 下限字符的实内容（不发零对话内容的请求）：{}",
        kept.content.chars().count()
    );

    // 短轮同理（内容短于 2×clip 的轮在高位 clip 原样保留，到下限才裁）：
    // 预算 0 → 只留最新 1 条，头部实内容仍在。
    let shorts: Vec<crate::types::ConversationTurn> =
        (0..10).map(|i| small_turn("user", i, 160)).collect();
    let srefs: Vec<&crate::types::ConversationTurn> = shorts.iter().collect();
    let one_short = clip_turns_to_budget(&srefs, 0);
    assert_eq!(one_short.dropped_oldest, 9);
    assert_eq!(one_short.turns.len(), 1);
    assert!(one_short.turns[0].content.starts_with("MARK9 "));
    assert!(one_short.turns[0].content.contains("中间已截断"));

    // 下限处单轮体积 → 预算 = 5 轮体积：恰好留最新 5 条（第 6 条装不下）。
    let unit = estimate_bare_wire_tokens(&one.turns);
    let five = clip_turns_to_budget(&refs, unit * 5);
    assert_eq!(five.dropped_oldest, 5, "舍弃最旧 5 条");
    assert_eq!(five.turns.len(), 5);
    assert!(
        estimate_bare_wire_tokens(&five.turns) <= unit * 5,
        "裁后估算 ≤ 预算：{}",
        estimate_bare_wire_tokens(&five.turns)
    );
    for (t, i) in five.turns.iter().zip(5..10) {
        assert!(t.content.starts_with(&format!("HEAD{i}START")));
        assert!(t.content.ends_with(&format!("TAIL{i}END")));
        assert!(t.content.contains("中间已截断"));
    }
}

/// 舍弃最旧轮的产物侧注记（2026-12-23 二次加固）：dropped > 0 才追加，
/// 点明条数与「摘要不覆盖、原文仍在会话历史」；0 不留痕；空摘要不追加。
#[test]
fn finalize_summary_text_notes_dropped_oldest() {
    let plain = finalize_summary_text("SUM", &[], &[], false, 0);
    assert_eq!(plain, "SUM", "dropped=0 原样");

    let noted = finalize_summary_text("SUM", &[], &[], false, 3);
    assert!(
        noted.starts_with("SUM\n[Note: The oldest 3 messages were left out of this summary"),
        "{noted}"
    );
    assert!(noted.contains("this summary does not cover them"));
    assert!(noted.contains("The full transcript is still in the session history"));

    // 省略注记与舍弃注记并存：各自独立追加（不同成因，不互相吞并）。
    let both = finalize_summary_text("SUM", &[], &[], true, 2);
    assert!(both.contains("oversized messages were omitted"));
    assert!(both.contains("The oldest 2 messages were left out"));

    assert_eq!(finalize_summary_text("", &[], &[], false, 3), "");
}

/// wire 估算口径含 `reasoning_content`：batch wire 原样携带思维链
/// （HttpCompat 思考模型要求历史轮回传），只算 content 会把思考模型会话
/// 的分带系统性估低；级联切分同口径（思维链在哪半，质量就记在哪半）。
#[test]
fn wire_tokens_of_counts_reasoning_content() {
    let mut t = turn("assistant", &"x".repeat(400)); // 100 tok
    t.reasoning_content = Some("y".repeat(1000)); // 250 tok
    assert_eq!(wire_tokens_of(&t), 350);
    assert_eq!(wire_tokens_of(&turn("user", &"x".repeat(400))), 100);

    // 6 条同 content（各 100 tok），思维链 1000 tok 在首条 → 前两条即占
    // 半量以上 → 切在 1（只算 content = 条数对半的 3）。
    let mut turns: Vec<crate::types::ConversationTurn> = (0..6)
        .map(|_| turn("assistant", &"x".repeat(400)))
        .collect();
    turns[0].reasoning_content = Some("y".repeat(4000));
    let refs: Vec<&crate::types::ConversationTurn> = turns.iter().collect();
    assert_eq!(cascade_split_index(&refs), 1);
}

/// 思考模型会话（正文小、思维链大）的 grounding 轮：按 wire 口径估算
/// （正文 24×≈202 ≈ 4.8K + 思维链 24×3500 ≈ 84K > 2×32K）→ 零全量/级联
/// 请求直接降级增量折叠（只算 content = 4.8K ≤ 窗口，会走单请求全量 →
/// 带着思维链上行被上游判超限，白烧调用）。降级梯的 bare wire 只上行
/// content——思维链巨大的轮照常可摘要（超大轮闸也只看 content，不被闸掉）。
#[tokio::test]
async fn grounding_reasoning_heavy_prefix_degrades_by_wire_estimate() {
    let provider = CaptureProvider::new("THINK DEGRADED");
    let mut msgs = vec![turn("system", "SYS")];
    for i in 0..24 {
        let mut t = small_turn("assistant", i, 160); // 正文 ≈ 202 tok
        t.reasoning_content = Some("zzchainzz ".repeat(1400)); // 14000 字符 = 3500 tok
        msgs.push(t);
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        4,
        32_000,
        true,
        true,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("grounding 降级不是失败")
    .expect("降级增量应有产出");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(
        captured.len(),
        1,
        "wire 估算 > 2×窗口：全量/级联一次都不发 + 增量 1 发"
    );
    assert_eq!(captured[0].len(), 1, "降级增量 = bare wire 单条 user");
    let wire = &captured[0][0].content;
    assert!(
        wire.contains("MARK23 ") && wire.contains("MARK20 "),
        "只摘新增段（末 4 条），正文进 bare wire"
    );
    assert!(!wire.contains("zzchainzz"), "bare wire 不携带思维链");
    assert!(out.summary.contains("THINK DEGRADED"));
    assert!(!out.grounded);
}

/// 级联切分点按 **token 质量对半**（非条数对半）：「8 短轮 + 4 巨轮」的
/// 切片，条数对半会把 4 条巨轮全压进后半（那一半照样超限，级联白烧）；
/// 质量对半切在 2 巨轮之后（前 ≈ 7632 / 后 ≈ 6018）。等长切片退化为条数
/// 对半；不足 2 条 → 0。
#[test]
fn cascade_split_index_balances_by_tokens() {
    let mut tail_heavy: Vec<crate::types::ConversationTurn> =
        (0..8).map(|i| small_turn("user", i, 160)).collect(); // 各 ≈ 202 tok
    tail_heavy.extend((0..4).map(|i| marked_turn("user", i, 2400))); // 各 ≈ 3009 tok
    let th: Vec<&crate::types::ConversationTurn> = tail_heavy.iter().collect();
    assert_eq!(
        cascade_split_index(&th),
        10,
        "条数对半会给 6（后半 = 2 短 + 4 巨）"
    );

    let mut head_heavy: Vec<crate::types::ConversationTurn> =
        (0..4).map(|i| marked_turn("user", i, 2400)).collect();
    head_heavy.extend((0..8).map(|i| small_turn("user", i, 160)));
    let hh: Vec<&crate::types::ConversationTurn> = head_heavy.iter().collect();
    assert_eq!(cascade_split_index(&hh), 3, "累计 3 巨 ≈ 9027 ≥ 半量 6825");

    let equal: Vec<crate::types::ConversationTurn> =
        (0..6).map(|i| small_turn("user", i, 160)).collect();
    let eq: Vec<&crate::types::ConversationTurn> = equal.iter().collect();
    assert_eq!(cascade_split_index(&eq), 3, "等长 = 条数对半");
    assert_eq!(cascade_split_index(&eq[..1]), 0);
    assert_eq!(cascade_split_index(&[]), 0);
}

// ---------------------------------------------------------------------------
// 降级梯（2026-12-23 三次加固，规则 R）：直接驱动
// `summarize_clipped_ladder_owned`（入口语义见 `LadderEntry`）。梯内每档 =
// 单发（无内部重试）；`LadderEntry::Clipped` 入口不带 strict 臂——非超限
// 文案（HTTP 413/500/502 都不在 is_context_overflow 词表）同样按「体积性
// 失败」逐档收缩。
// ---------------------------------------------------------------------------

/// 梯体收缩：Clipped 入口 → 每档裁剪请求 bare 单条 wire，非超限失败逐档
/// 缩（目标 ÷4），第 3 档成功即采纳；产物 = 成功档原文，舍弃最旧轮数如实
/// 返回。同一请求不重发：各档体积严格递减（互不相同）。
#[tokio::test]
async fn ladder_shrinks_on_non_overflow_failure_until_success() {
    // 梯内每档经 emit_observer_events_around_llm 的 with_one_retry 同窗
    // 重试一发：档 = 2 次 provider 调用（成功首 发即止）。队列按
    // 「R1 两连败 → R2 两连败 → R3 首发」编排——成功档是第 3 档（下限
    // 仍超预算 → 舍弃最旧保最新 8 轮，dropped ≈ 16）。
    let valid: Vec<crate::types::ConversationTurn> =
        (0..24).map(|i| marked_turn("user", i, 2400)).collect(); // 各 ≈ 3006 tok
    let refs: Vec<&crate::types::ConversationTurn> = valid.iter().collect();
    let provider = SequenceProvider::new(vec![
        Err("HTTP 413 Payload Too Large".to_string()),
        Err("HTTP 500 relay".to_string()),
        Err("HTTP 502 Bad Gateway".to_string()),
        Err("HTTP 502 Bad Gateway".to_string()),
        Ok("LADDER WIN".to_string()),
    ]);

    let (reply, dropped) = summarize_clipped_ladder_owned(
        "ladder-shrink-test",
        &refs,
        "",
        32_000,
        LadderEntry::Clipped {
            reason: "test: full prefix infeasible by estimate".to_string(),
        },
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("第 3 档成功，不得 Err");

    assert_eq!(reply, "LADDER WIN");
    assert!(
        dropped >= 10,
        "末档下限仍超预算 → 舍弃最旧：dropped={dropped}"
    );
    assert_eq!(provider.call_count(), 5, "3 档；前两档各含同窗重试一发");
    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured[0].len(), 1, "梯 = bare 单条 wire");
    let size = |i: usize| captured[i][0].content.len();
    assert!(
        size(0) > size(2) && size(2) > size(4),
        "逐档收缩：{} > {} > {}",
        size(0),
        size(2),
        size(4)
    );
    // 同窗重试 = 同一请求重发（前两档的成对内容一致）。
    assert_eq!(
        captured[1][0].content, captured[0][0].content,
        "第 1 档重试同内容"
    );
    assert_eq!(
        captured[3][0].content, captured[2][0].content,
        "第 2 档重试同内容"
    );
    // 首档 = 满目标（≈ 半窗 ≈ 11.4K）：全体均裁即装下（24 轮全保留，
    // dropped=0——「整体降级优先于舍弃」的两段式第一段）；中档 = 目标 ÷4
    // 装不下 → 下限均裁仍 24 轮全保留；末档 = 下限仍超 → 舍弃最旧、只保
    // 最新几轮（尾部标记在、最旧标记不在）。
    assert!(
        captured[0][0].content.contains("HEAD0START")
            && captured[0][0].content.contains("TAIL23END"),
        "首档满目标下全体均裁、24 轮全保留"
    );
    assert!(
        captured[2][0].content.contains("HEAD0START")
            && captured[2][0].content.contains("TAIL23END"),
        "中档下限均裁仍全保留"
    );
    assert!(
        captured[4][0].content.contains("TAIL23END")
            && !captured[4][0].content.contains("HEAD0START"),
        "末档保底最新轮（下限形态含尾部标记），最旧轮不在"
    );
}

/// 梯穷尽：3 档全败 → 最后一个错误原文本上抛（调用方决定退避/注记）。
/// 每档内层带 with_one_retry 同窗重试一发 → 3 档 × 2 发 = 6 次 provider
/// 调用，与「最后错误」判定一致（重试也败 → 该档败）。
#[tokio::test]
async fn ladder_exhausts_rounds_and_propagates_last_error() {
    let valid: Vec<crate::types::ConversationTurn> =
        (0..24).map(|i| marked_turn("user", i, 2400)).collect();
    let refs: Vec<&crate::types::ConversationTurn> = valid.iter().collect();
    let provider = SequenceProvider::new(vec![
        Err("HTTP 413 Payload Too Large".to_string()),
        Err("HTTP 500 relay".to_string()),
        Err("HTTP 502 Bad Gateway".to_string()),
        Err("HTTP 502 Bad Gateway".to_string()),
        Err("HTTP 500 relay".to_string()),
        Err("HTTP 502 Bad Gateway".to_string()),
    ]);

    let reason = summarize_clipped_ladder_owned(
        "ladder-exhaust-test",
        &refs,
        "",
        32_000,
        LadderEntry::Clipped {
            reason: "test: full prefix infeasible by estimate".to_string(),
        },
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect_err("3 档全败必须 Err");

    assert!(
        reason.contains("HTTP 502 Bad Gateway"),
        "最后一个错误原文本上抛：{reason:?}"
    );
    assert_eq!(
        provider.call_count(),
        6,
        "3 档 × 每档 2 发（同窗重试对）全败"
    );
}

/// 增量估算 > 2×窗口（`Full { strict: false }` 前置：前缀 est_batch 也超
/// 2×窗口）→ grounding 轮按规则 R 零调用直落降级增量；增量原样首发带
/// with_one_retry 同窗重试，两连败 → 降级梯第 1 档（裁剪）首发即采纳。
/// 首发 = 新增段整段、裁剪档舍最旧保最新连续后缀——wire 内容差异可断言。
#[tokio::test]
async fn incremental_over_window_non_overflow_failure_enters_ladder() {
    let mut msgs = vec![turn("system", "SYS")];
    // 已覆盖段：10 × ≈308 tok，全部 ≤ max_msg_tokens（窗口/2 = 2500）——
    // 全部进 est_batch；est_batch ≈ 指令骨架 + 3 + 10×308 + 24×308 ≈ 10.8K
    // > 2×窗口 10K → 前缀按估算装不下 → 零调用直落增量降级（不先发级联）。
    for i in 1..=10 {
        msgs.push(marked_turn("user", i, 240));
    }
    // 新增段 24 条 ≈ 7.4K ∈ (5K, 10K] → 增量仍按 `Full { strict: false }`
    // 发原样首发（带同窗重试）。
    for i in 11..35 {
        msgs.push(marked_turn("user", i, 240));
    }
    let refs: Vec<&crate::types::ConversationTurn> = msgs.iter().collect();

    let provider = SequenceProvider::new(vec![
        Err("HTTP 502 Bad Gateway".to_string()),
        Err("HTTP 502 Bad Gateway".to_string()),
        Ok("LADDER INC".to_string()),
    ]);

    let out = summarize_prefix_owned(
        &refs,
        "OLD",
        24,
        5_000,
        true,
        true,
        &provider,
        "m",
        "test-session",
        None,
    )
    .await
    .expect("梯内第 1 档成功，不得 Err")
    .expect("应有产出");

    assert_eq!(
        provider.call_count(),
        3,
        "前缀 > 2×窗口零调用降增量；增量原样首发 + 同窗重试两连败 + 梯 R1 成功"
    );
    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured[0].len(), 1, "增量链 = bare 单条 wire");
    let first = &captured[0][0].content;
    assert!(
        first.contains("HEAD11START") && first.contains("TAIL34END"),
        "首发 = 新增段整段原样"
    );
    assert_eq!(
        captured[1][0].content, captured[0][0].content,
        "同窗重试 = 同一请求重发，内容一致"
    );
    let clipped = &captured[2][0].content;
    assert!(
        clipped.contains("TAIL34END") && !clipped.contains("HEAD11START"),
        "裁剪档舍最旧、保最新连续后缀"
    );
    assert!(out.summary.contains("LADDER INC"));
    assert_eq!(out.consumed, refs.len(), "消费边界越过被舍弃轮");
    assert!(!out.grounded);
}
