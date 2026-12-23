//! 覆盖率批次（Batch D：loop.rs 可直测的辅助方法与纯函数）。
//! - 7011 textwise_similar 纯函数（空/非空/相同分支）。
//! - 6862-6925 resolve_route（#[cfg(test)] 兼容函数：peer 带/不带 kind、
//!   parent_peer 两种形态）。
//! - 5610 set_snapshot_role（system/未知归 user）。
//! - 5641-5660 refresh_active_tier + 5767-5782 check_config_reload（config
//!   路径注入 + mtime 变化触发重解析）。
//! - 6127-6135 handle_command_with_context（/help、/model 无参、非命令）。
//! - 5303-5314 wait_estop_engaged（None=永挂 / 已 engaged=立即返回 / false→true）。
//! - 3001-3060 force_compression（mock provider 出摘要 → cache 推进）。
//! - 5891-6041 build_messages_with_memory_annotated（摘要 cache + memory 注入
//!   合并 system-reminder）。
//! - 6686-6775 emit_observer_events_around_llm（None / Some(manager)）。
//! - emit_observer_events_records_request_messages_and_honest_failures
//!   （2026-11-04 记录面三缺陷回归锁：请求事件带消息 + 失败如实标注）。
//! - 5087-5117 precompute_parallel_batch（Valid/Fixed/Invalid 三臂）。
//! - 1260-1262 check_mcp_reload 的 mcp_manager=None 早退。
//! - 2810 maybe_update_summary 的超阈值推进（长历史 + mock 摘要）。

use super::*;
use crate::test_support::{capture_logs, capture_logs_to_buf};
use async_trait::async_trait;

// ---------- 本地 mock（与 loop/tests.rs 同构，模块私有不可共享） ----------

struct MockLlmProvider {
    responses: std::sync::Mutex<Vec<LlmResponse>>,
}

impl MockLlmProvider {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses),
        }
    }
}

#[async_trait]
impl LlmProvider for MockLlmProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let mut responses = self.responses.lock().unwrap();
        if responses.is_empty() {
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "No more responses".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        } else {
            Ok(responses.remove(0))
        }
    }
}

struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok(format!("echo:{}", args))
    }
    fn is_read_only(&self) -> bool {
        true
    }
}

/// 必填 path 字段的工具：驱动 args_validator 的 Invalid/Fixed 两臂。
struct StrictPathTool;

#[async_trait]
impl Tool for StrictPathTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("strict ok".to_string())
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"]
        })
    }
    fn is_read_only(&self) -> bool {
        true
    }
}

fn test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn resp(content: &str) -> LlmResponse {
    LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: content.to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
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

// ---------- 纯函数 ----------

#[test]
fn textwise_similar_branches() {
    assert_eq!(textwise_similar("", ""), 1.0);
    assert_eq!(textwise_similar("", "abc"), 0.0);
    assert_eq!(textwise_similar("abc", ""), 0.0);
    assert_eq!(textwise_similar("hello world", "hello world"), 1.0);
    assert!(textwise_similar("hello world", "hellp world") > 0.5);
    assert!(textwise_similar("alpha", "omega") < 0.5);
}

#[test]
fn resolve_route_peer_shapes() {
    let out = resolve_route(&RouteInput {
        channel: "web".to_string(),
        account_id: Some("acc1".to_string()),
        peer: "user:42".to_string(),
        parent_peer: Some("guild:7".to_string()),
        guild_id: Some("g1".to_string()),
        team_id: Some("t1".to_string()),
    });
    assert!(!out.agent_id.is_empty());
    assert!(!out.session_key.is_empty());
    assert!(!out.matched_by.is_empty());

    // peer 无 kind、parent None 的兜底形态。
    let out2 = resolve_route(&RouteInput {
        channel: "web".to_string(),
        account_id: None,
        peer: "just-an-id".to_string(),
        parent_peer: None,
        guild_id: None,
        team_id: None,
    });
    assert_eq!(out2.agent_id, "main");
}

// ---------- AgentLoop 方法 ----------

#[test]
fn set_snapshot_role_normalizes_unknown_to_user() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    agent_loop.set_snapshot_role("SYSTEM");
    assert_eq!(*agent_loop.snapshot_role.read(), "system");
    agent_loop.set_snapshot_role("bogus");
    assert_eq!(*agent_loop.snapshot_role.read(), "user");
}

#[test]
fn refresh_active_tier_reads_config_and_reload_detects_mtime() {
    let _logs = capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"model_list":[{"model":"test-model","model_tier":"mini"}]}"#,
    )
    .unwrap();

    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    // 未设路径 → 早退，无 panic。
    agent_loop.refresh_active_tier();

    agent_loop.set_config_path(cfg_path.clone());
    agent_loop.refresh_active_tier();
    assert!(
        matches!(
            *agent_loop.tier.read(),
            nemesis_types::capability::ModelTier::Mini
        ),
        "tier must be re-resolved to mini from config"
    );

    // 首次 check_config_reload：记录 mtime；同 mtime 再查 → 早退；mtime 变 → 重解析。
    std::fs::write(
        &cfg_path,
        r#"{"model_list":[{"model":"test-model","model_tier":"big"}]}"#,
    )
    .unwrap();
    agent_loop.check_config_reload();
    assert!(
        matches!(
            *agent_loop.tier.read(),
            nemesis_types::capability::ModelTier::Big
        ),
        "mtime change must re-resolve tier"
    );
    agent_loop.check_config_reload(); // unchanged → 早退分支
}

#[test]
fn handle_command_with_context_basic_arms() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    assert!(
        agent_loop
            .handle_command_with_context("hello", "web")
            .is_none()
    );
    let help = agent_loop
        .handle_command_with_context("  /help  ", "web")
        .expect("/help answers");
    // 2026-11-25 /model 切换暂时停用——帮助文本不再 advertise。
    assert!(!help.contains("/model"));
    let listing = agent_loop
        .handle_command_with_context("/model", "web")
        .expect("/model without arg still answers (查询当前模型)");
    assert!(!listing.is_empty());
}

#[tokio::test]
async fn wait_estop_engaged_three_shapes() {
    // None → 永挂。
    let never = tokio::time::timeout(
        std::time::Duration::from_millis(80),
        AgentLoop::wait_estop_engaged(None),
    )
    .await;
    assert!(never.is_err(), "None receiver must stay pending");

    // 已 engaged → 立即返回。
    let (tx_a, mut rx_a) = tokio::sync::watch::channel(true);
    let fast = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        AgentLoop::wait_estop_engaged(Some(&mut rx_a)),
    )
    .await;
    assert!(fast.is_ok(), "already-engaged must return at once");
    drop(tx_a);

    // false → true 变化 → 返回。
    let (tx_b, mut rx_b) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let _ = tx_b.send(true);
    });
    let flipped = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        AgentLoop::wait_estop_engaged(Some(&mut rx_b)),
    )
    .await;
    assert!(flipped.is_ok(), "false->true flip must return");
}

#[tokio::test]
async fn force_compression_advances_summary_cache() {
    let _logs = capture_logs();
    let instance = AgentInstance::new(test_config());
    let mut hist = vec![turn("system", "sys prompt")];
    for i in 0..12 {
        hist.push(turn(
            if i % 2 == 0 { "user" } else { "assistant" },
            &format!("message number {i} with some body text"),
        ));
    }
    instance.set_history(hist);

    let agent_loop = AgentLoop::new(
        Box::new(MockLlmProvider::new(vec![resp("S9 summary of the prefix")])),
        test_config(),
    );
    agent_loop
        .force_compression(&instance, "test-session")
        .await;
    let cache = instance.get_summary_cache();
    let cache = cache.expect("summary cache must be set by force_compression");
    assert!(
        cache.covers_up_to >= 1,
        "covers_up_to={}",
        cache.covers_up_to
    );
    assert!(cache.text.contains("S9 summary"));
}

#[tokio::test]
async fn build_messages_with_memory_annotation_merges_sections() {
    let instance = AgentInstance::new(test_config());
    let mut hist = vec![turn("system", "sys prompt")];
    for i in 0..8 {
        hist.push(turn(
            if i % 2 == 0 { "user" } else { "assistant" },
            &format!("history body {i}"),
        ));
    }
    instance.set_summary_cache(Some(crate::instance::SummaryCache {
        covers_up_to: 5,
        text: "covered prefix summary".to_string(),
    }));
    instance.set_history(hist);

    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    let (messages, _annot) = agent_loop.build_messages_with_memory_annotated(
        &instance,
        Some(&["memory hit one".to_string()]),
        None,
    );
    assert!(!messages.is_empty());
    // F1：摘要 = 独立 user turn（2026-12-13 起稳定块占 messages[1]，摘要
    // turn 在其后）——不再折进首条 system 消息。
    assert_eq!(messages[1].role, "system");
    assert_eq!(messages[2].role, "user");
    assert!(messages[2].content.contains("covered prefix summary"));
    assert!(!messages[0].content.contains("covered prefix summary"));
    // memory 命中注入成 system-reminder（6035-6041 合并臂）。
    let joined = messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("'");
    assert!(
        joined.contains("memory hit one"),
        "memory hit must be injected, got: {}",
        joined
    );
}

#[tokio::test]
async fn emit_observer_events_wraps_llm_call_both_ways() {
    // None manager：直接透传调用结果。（工厂闭包形态：空输出重试机制引入后
    // emit 助手收 Fn 闭包而非 future；升档重试引入后闭包带 max_tokens 入参。）
    let out =
        emit_observer_events_around_llm(None, "s9label", "test-session", "m", &[], |_max| async {
            Ok(resp("raw ok"))
        })
        .await;
    assert!(matches!(out, Some(Ok(r)) if r.content == "raw ok"));

    // Some(manager)：发 ConversationStart/End + LlmRequest/Response 事件。
    let mgr = std::sync::Arc::new(nemesis_observer::Manager::new());
    let out = emit_observer_events_around_llm(
        Some(&mgr),
        "s9label2",
        "test-session",
        "m",
        &[],
        |_max| async { Ok(resp("observed ok")) },
    )
    .await;
    assert!(matches!(out, Some(Ok(r)) if r.content == "observed ok"));

    // Err 路径同样透传（重试一次后仍失败 → 原样上抛；非空输出形态不升档）。
    let out = emit_observer_events_around_llm(
        Some(&mgr),
        "s9label3",
        "test-session",
        "m",
        &[],
        |_max| async { Err::<LlmResponse, _>("llm exploded".to_string()) },
    )
    .await;
    assert!(matches!(out, Some(Err(e)) if e.contains("exploded")));
}

/// 记录面三缺陷回归锁（docs/BUG 同名文档）：LlmRequest 事件
/// 必须携带真实请求消息（此前硬编码 `vec![]`，aux_ 日志请求侧永远空壳，
/// 查不到「摘了什么」）；失败时 LlmResponse 事件必须如实携带 Error 文本与
/// finish_reason=error（此前硬编码 stop 伪装成功、Err 文本丢弃，失败现场
/// 不可追）。
struct EventCaptureObserver {
    events: std::sync::Mutex<Vec<nemesis_observer::ConversationEvent>>,
}

#[async_trait]
impl nemesis_observer::Observer for EventCaptureObserver {
    fn name(&self) -> &str {
        "event-capture"
    }
    async fn on_event(&self, event: nemesis_observer::ConversationEvent) {
        self.events.lock().unwrap().push(event);
    }
}

#[tokio::test]
async fn emit_observer_events_records_request_messages_and_honest_failures() {
    let messages = vec![LlmMessage {
        role: "user".to_string(),
        content: "被压缩的历史 + 摘要指令".to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }];

    let mgr = std::sync::Arc::new(nemesis_observer::Manager::new());
    let capture = std::sync::Arc::new(EventCaptureObserver {
        events: std::sync::Mutex::new(Vec::new()),
    });
    assert!(
        mgr.try_register(capture.clone()),
        "observer 注册必须成功（try_write 快路，此处无竞争）"
    );

    // Ok 路径透传（内容非空是 attempt() 归一的硬保证，此处直接成功）。
    let out = emit_observer_events_around_llm(
        Some(&mgr),
        "s9record-ok",
        "test-session",
        "m",
        &messages,
        |_max| async { Ok(resp("summary text")) },
    )
    .await;
    assert!(matches!(out, Some(Ok(r)) if r.content == "summary text"));

    // 失败路径透传。
    let out = emit_observer_events_around_llm(
        Some(&mgr),
        "s9record-err",
        "test-session",
        "m",
        &messages,
        |_max| async { Err::<LlmResponse, _>("upstream boom".to_string()) },
    )
    .await;
    assert!(matches!(out, Some(Err(e)) if e.contains("upstream boom")));

    // Manager::emit 对每个 observer tokio::spawn 异步投递（fire-and-forget）
    // ——让出调度若干轮等 spawned 任务排空再断言。
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }

    let events = capture.events.lock().unwrap();
    let requests: Vec<_> = events
        .iter()
        .filter(|e| e.event_type == nemesis_observer::EventType::LlmRequest)
        .collect();
    assert_eq!(requests.len(), 2, "两次调用各一条 LlmRequest");
    for e in &requests {
        let nemesis_observer::EventData::LlmRequest(d) = &e.data else {
            panic!("事件类型与 data 不匹配");
        };
        assert_eq!(d.messages_count, 1, "请求事件必须记录真实消息数");
        assert_eq!(d.messages.len(), 1, "请求事件必须携带消息内容");
        assert!(
            d.messages[0]
                .get("content")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.contains("被压缩的历史")),
            "消息内容应可回查: {:?}",
            d.messages[0]
        );
    }

    let responses: Vec<_> = events
        .iter()
        .filter(|e| e.event_type == nemesis_observer::EventType::LlmResponse)
        .collect();
    assert_eq!(responses.len(), 2, "两次调用各一条 LlmResponse");
    let ok_resp = responses
        .iter()
        .find(|e| {
            matches!(&e.data, nemesis_observer::EventData::LlmResponse(d) if d.finish_reason.as_deref() == Some("stop"))
        })
        .expect("Ok 调用 finish=stop");
    let nemesis_observer::EventData::LlmResponse(ok_d) = &ok_resp.data else {
        unreachable!()
    };
    assert_eq!(ok_d.content, "summary text");
    let err_resp = responses
        .iter()
        .find(|e| {
            matches!(&e.data, nemesis_observer::EventData::LlmResponse(d) if d.finish_reason.as_deref() == Some("error"))
        })
        .expect("失败调用必须如实标 finish=error（此前硬编码 stop）");
    let nemesis_observer::EventData::LlmResponse(err_d) = &err_resp.data else {
        unreachable!()
    };
    assert!(
        err_d.content.starts_with("Error:") && err_d.content.contains("upstream boom"),
        "失败响应必须携带 Err 文本: {}",
        err_d.content
    );
}

/// 升档重试（空摘要根因兜底）回归锁：默认预算空输出两连
/// （with_one_retry 同预算重试一次）后按 4× 预算升档再试一次；工厂闭包
/// 收到的 max_tokens 序列钉死 [8192, 8192, 32768]；升档成功即产出摘要。
#[tokio::test]
async fn emit_observer_events_escalates_budget_after_double_empty() {
    let budgets = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
    let seen = budgets.clone();
    let out = emit_observer_events_around_llm(
        None,
        "s9escalate",
        "test-session",
        "m",
        &[],
        move |max_tokens| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(max_tokens);
                if max_tokens <= AUX_SUMMARY_MAX_TOKENS {
                    // 默认预算两连：thinking 烧穿形态（正文空）。
                    Ok(LlmResponse {
                        content: String::new(),
                        reasoning_content: Some("thinking...".to_string()),
                        ..resp("")
                    })
                } else {
                    Ok(resp("escalated summary"))
                }
            }
        },
    )
    .await;
    assert!(
        matches!(&out, Some(Ok(r)) if r.content == "escalated summary"),
        "升档后应成功: {:?}",
        out
    );
    assert_eq!(
        *budgets.lock().unwrap(),
        vec![
            AUX_SUMMARY_MAX_TOKENS,
            AUX_SUMMARY_MAX_TOKENS,
            AUX_SUMMARY_MAX_TOKENS * 4
        ],
        "预算序列应为 8192→8192→32768"
    );
}

#[tokio::test]
async fn precompute_parallel_batch_validation_arms() {
    let _logs = capture_logs();
    let mut agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    agent_loop.register_tool("s9echo".to_string(), Box::new(EchoTool));
    agent_loop.register_tool("s9strict".to_string(), Box::new(StrictPathTool));

    let ctx = RequestContext {
        channel: "web".to_string(),
        chat_id: "c1".to_string(),
        user: "u1".to_string(),
        session_key: "agent:test/s9d".to_string(),
        root_session_key: "agent:test/s9d".to_string(),
        correlation_id: None,
        async_callback: None,
        tool_path_base: None,
        approval_ref: None,
        secrets: std::sync::Arc::new(Vec::new()),
        tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        log_session_key: None,
    };

    let calls = vec![
        // Valid：直接执行。
        crate::types::ToolCallInfo {
            id: "t1".to_string(),
            name: "s9echo".to_string(),
            arguments: r#"{"a":1}"#.to_string(),
        },
        // Fixed：typo 近邻 "pth"→"path" 自动修。
        crate::types::ToolCallInfo {
            id: "t2".to_string(),
            name: "s9strict".to_string(),
            arguments: r#"{"pth":"x.rs"}"#.to_string(),
        },
        // Invalid：缺必填 → 回灌错误。
        crate::types::ToolCallInfo {
            id: "t3".to_string(),
            name: "s9strict".to_string(),
            arguments: r#"{"other":1}"#.to_string(),
        },
    ];
    let out = agent_loop
        .precompute_parallel_batch(&calls, &ctx, 0, false, None, None, Vec::new())
        .await;
    assert_eq!(out.len(), 3, "one PrecomputedTool per call");
    assert!(out[0].result.contains("echo:"), "valid arm executes");
    assert!(out[1].result.contains("strict ok"), "fixed arm executes");
    assert!(
        out[2].result.contains("Tool error:"),
        "invalid arm feeds back validation error: {}",
        out[2].result
    );
    assert!(out[2].validation_failed, "invalid marks validation_failed");
    assert!(!out[0].validation_failed);
}

#[test]
fn check_mcp_reload_without_manager_returns_early() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    agent_loop.check_mcp_reload(); // mcp_manager=None → 早退（1260-1262）
}

#[tokio::test]
async fn maybe_update_summary_long_history_entry_chain_no_panic() {
    let _logs = capture_logs();
    let instance = AgentInstance::new(test_config());
    let mut hist = vec![turn("system", "sys prompt")];
    let body = "x".repeat(400);
    for i in 0..140 {
        hist.push(turn(if i % 2 == 0 { "user" } else { "assistant" }, &body));
    }
    instance.set_history(hist);

    let agent_loop = AgentLoop::new(
        Box::new(MockLlmProvider::new(vec![
            resp("incremental summary s9"),
            resp("incremental summary s9"),
            resp("incremental summary s9"),
        ])),
        test_config(),
    );
    // 名字不再承诺 "advances"（BUG-20261127-002）：cache 是否推进由阈值
    // 决定，非确定性——只锁定「长历史走入口判定链不 panic」。
    agent_loop
        .maybe_update_summary(&instance, "agent:test/s9d", "web", "c1", true)
        .await;
}

// ---------- 补充批次：route_message 兜底 / cancel / MCP 禁用重载 / prefetch 早退 ----------

fn s9_inbound(
    session_key: &str,
    metadata: std::collections::HashMap<String, String>,
) -> nemesis_types::channel::InboundMessage {
    nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "user1".to_string(),
        "chat1".to_string(),
        "hi".to_string(),
    )
    .with_session_key(session_key.to_string())
    .with_metadata_map(metadata)
}

/// route_message 无 resolver 兜底臂（2116-2135）：session_key 空走
/// channel:peer 格式；agent: 前缀的预设 key 被保留。
#[test]
fn route_message_no_resolver_fallback_arms() {
    let _logs = capture_logs();
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());

    let (agent_id, session_key) =
        agent_loop.route_message(&s9_inbound("", std::collections::HashMap::new()));
    assert_eq!(agent_id, "main");
    assert!(!session_key.is_empty(), "channel:peer derived key");

    let (agent_id, session_key) = agent_loop.route_message(&s9_inbound(
        "agent:test/s9route",
        std::collections::HashMap::new(),
    ));
    assert_eq!(agent_id, "main");
    assert_eq!(
        session_key, "agent:test/s9route",
        "agent: prefixed key honored"
    );
}

/// cancel_session 命中/未命中 + cancel_all_sessions（2748-2775）。
#[test]
fn cancel_session_and_cancel_all_arms() {
    let _logs = capture_logs();
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    assert!(!agent_loop.cancel_session("ghost"), "no token -> false");

    agent_loop
        .cancel_tokens
        .insert("k1".to_string(), tokio_util::sync::CancellationToken::new());
    assert!(agent_loop.cancel_session("k1"), "token found -> cancelled");
    assert_eq!(agent_loop.cancel_all_sessions(), 1, "one token cancelled");
}

/// enable_mcp_reload 禁用配置分支（1250-1255）+ check_mcp_reload 变更路径
/// （1266-1346，find_new_servers 为空 → 不 spawn 任何 MCP 进程，符合纪律 3）
/// + refresh_mcp_snapshot/mcp_tool_snapshot。
#[test]
fn enable_mcp_reload_disabled_config_and_change_detection() {
    let _logs = capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.s9.json");

    let mut agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    // 初始路径不存在 → McpManager 默认 enabled=false → 禁用分支。
    agent_loop.enable_mcp_reload(cfg.clone());
    assert!(agent_loop.mcp_tool_snapshot().read().is_empty());

    // 未变化 → 早退。
    agent_loop.check_mcp_reload();

    // 写入合法但 enabled=false 的配置 → mtime 变化 → 变更路径（新服务器列表为空）。
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&cfg, r#"{"enabled":false,"servers":[],"timeout":30}"#).unwrap();
    agent_loop.check_mcp_reload();
    assert!(agent_loop.mcp_tool_snapshot().read().is_empty());
}

/// 注册表杂项：remove_tool_shared 两臂 + tool_count/tool_names。
#[test]
fn remove_tool_shared_and_registry_misc() {
    let _logs = capture_logs();
    let mut agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    agent_loop.register_tool("s9misc".to_string(), Box::new(EchoTool));
    assert_eq!(agent_loop.tool_count(), 1);
    assert_eq!(agent_loop.tool_names(), vec!["s9misc".to_string()]);
    assert!(agent_loop.remove_tool_shared("s9misc"));
    assert!(
        !agent_loop.remove_tool_shared("s9misc"),
        "second remove -> false"
    );
    assert_eq!(agent_loop.tool_count(), 0);
}

/// prefetch_memory_context 早退臂（5793-5807）：auto=false → None；
/// auto=true 但 manager=None → None。深检索臂需要真实向量管理器
/// （feature memory + 向量库）→ 环境依赖组，见报告。
#[cfg(feature = "memory")]
#[tokio::test]
async fn prefetch_memory_context_early_returns() {
    let instance = AgentInstance::new(test_config());
    let mut hist = vec![
        turn("system", "sys"),
        turn("user", "find memories about rust"),
    ];
    instance.set_history(std::mem::take(&mut hist));

    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    // auto=false（默认）→ None。
    assert!(
        agent_loop
            .prefetch_memory_context(&instance, "test:chat1")
            .await
            .is_none()
    );

    // auto=true、有 query，但 manager=None → None（5807 的 ? 臂）。
    agent_loop.set_memory_inject(None, true, 3);
    assert!(
        agent_loop
            .prefetch_memory_context(&instance, "test:chat1")
            .await
            .is_none()
    );
}

// ============================================================================
// 终批：总线流（run_bus_owned）+ setter 杂项 + 遗留直调
// ============================================================================

struct ErrProvider;

#[async_trait]
impl LlmProvider for ErrProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Err("s9 llm exploded".to_string())
    }
}

/// 可排 Result 的 provider（hook 重试 fail-open 臂需要 Err 响应）。
struct SeqResultProvider {
    responses: std::sync::Mutex<Vec<Result<LlmResponse, String>>>,
}

#[async_trait]
impl LlmProvider for SeqResultProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let mut q = self.responses.lock().unwrap();
        if q.is_empty() {
            Ok(resp("exhausted"))
        } else {
            q.remove(0)
        }
    }
}

/// 返回 __ASYNC__ 标记的工具（cluster_rpc 异步路径 4701-4766）。
struct AsyncMarkerTool;

#[async_trait]
impl Tool for AsyncMarkerTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("__ASYNC__:s9taskA:peer1:PeerNine".to_string())
    }
}

/// 巨型结果工具（spill 阈值 65536 触发，4854-4882）。
struct BigResultTool;

#[async_trait]
impl Tool for BigResultTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("s".repeat(70_000))
    }
}

/// 成功写类工具（⑤ 重复成功 guard，4756-4766）。
struct WriteOkTool;

#[async_trait]
impl Tool for WriteOkTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("write ok".to_string())
    }
}

fn s9_msg(
    channel: &str,
    sender_id: &str,
    chat_id: &str,
    session_key: &str,
    content: &str,
    metadata: std::collections::HashMap<String, String>,
) -> nemesis_types::channel::InboundMessage {
    nemesis_types::channel::InboundMessage::user_ingress(
        channel.to_string(),
        sender_id.to_string(),
        chat_id.to_string(),
        content.to_string(),
    )
    .with_session_key(session_key.to_string())
    .with_metadata_map(metadata)
}

fn plain_msg(content: &str) -> nemesis_types::channel::InboundMessage {
    s9_msg(
        "web",
        "user1",
        "chat1",
        "web:chat1",
        content,
        std::collections::HashMap::new(),
    )
}

fn tc_resp(calls: Vec<crate::types::ToolCallInfo>) -> LlmResponse {
    LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: String::new(),
        tool_calls: calls,
        finished: false,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }
}

fn s9_call(id: &str, name: &str, args: &str) -> crate::types::ToolCallInfo {
    crate::types::ToolCallInfo {
        id: id.to_string(),
        name: name.to_string(),
        arguments: args.to_string(),
    }
}

/// setter 杂项（909-914 / 1443-1461 / 1471-1483 / 5580-5589）。
#[test]
fn setters_roundtrip_part2() {
    let _logs = capture_logs();
    let mut agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());

    let (rein_tx, rein_rx) = tokio::sync::mpsc::channel(4);
    agent_loop.set_reinject_tx(rein_tx);
    drop(rein_rx);

    agent_loop.set_session_store(std::sync::Arc::new(
        crate::session::SessionStore::new_in_memory(),
    ));
    assert!(agent_loop.session_store().is_some());

    agent_loop.set_continuation_manager(std::sync::Arc::new(
        crate::loop_continuation::ContinuationManager::new(),
    ));
    assert!(agent_loop.continuation_manager.is_some());

    let db = tempfile::tempdir().unwrap();
    agent_loop.set_data_store(std::sync::Arc::new(
        nemesis_data::DataStore::open(&db.path().join("s9set.db")).unwrap(),
    ));
    assert!(agent_loop.data_store.is_some());

    agent_loop.set_provider_and_model(
        std::sync::Arc::new(MockLlmProvider::new(vec![])),
        "other-model".to_string(),
    );
    let _ = agent_loop.provider_arc();
    assert!(agent_loop.get_observer_manager().is_none());
    agent_loop.config_mut().max_turns = 7;
    assert_eq!(agent_loop.config.max_turns, 7);

    let spill_root = std::path::PathBuf::from("Z:/s9/spill");
    agent_loop.set_spill_root(spill_root.clone());
    assert_eq!(agent_loop.spill_root_path(), Some(spill_root));
    agent_loop.set_channel_manager(vec!["web".to_string()]);
}

/// stop() + clear_session_busy 非空 warn（1749-1759）。
#[test]
fn stop_and_clear_session_busy() {
    let _logs = capture_logs();
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    agent_loop.stop();
    assert!(!agent_loop.is_running());
    agent_loop.clear_session_busy(); // 空 map → 无 warn 分支

    agent_loop.session_busy.lock().insert(
        "s9busy".to_string(),
        SessionBusyState {
            busy: true,
            queue_length: 0,
        },
    );
    agent_loop.clear_session_busy(); // 非空 → warn 字段行
    assert!(!agent_loop.is_session_busy("s9busy"));
}

/// LLM 失败 → finish_message 错误漏斗（1530-1539）。
#[tokio::test]
async fn bus_flow_llm_error_funnels_to_error_message() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(ErrProvider),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    in_tx.send(plain_msg("hello")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let out = out_rx.recv().await.expect("error response published");
    assert!(
        out.content.contains("Error processing message"),
        "got: {}",
        out.content
    );
}

/// history 请求 JSON 解析失败 → 空 history 响应（2547-2558）。
#[tokio::test]
async fn bus_flow_history_request_parse_error() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let mut meta = std::collections::HashMap::new();
    meta.insert("request_type".to_string(), "history".to_string());
    let msg = s9_msg("web", "user1", "chat1", "web:chat1", "not-json{{", meta);
    in_tx.send(msg).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let out = out_rx
        .recv()
        .await
        .expect("history error response published");
    assert!(!out.content.is_empty());
}

/// Reject 模式 continuation 标记 + permits=0 内联派发（1093-1133 + 1638-1646）。
#[tokio::test]
async fn bus_flow_continuation_inline() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![resp("cont inline final")])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let mgr = std::sync::Arc::new(crate::loop_continuation::ContinuationManager::new());
    // 生产不变量（快照复活封堵 2026-11-24）：快照保存时 user 行恒已在
    // 轮首落盘——显式落 jsonl 行，测试不依赖其他用例的执行顺序残留。
    crate::chat_log::append_chat_log("s9sess", "user", "go");
    mgr.save_continuation(
        "s9taskI",
        vec![LlmMessage {
            role: "user".to_string(),
            content: "go".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        }],
        "tcI",
        "web",
        "chat9",
        "s9sess",
        "",
    )
    .await;
    agent_loop.set_continuation_manager(mgr);

    let prefix = nemesis_types::constants::CLUSTER_CONTINUATION_PREFIX;
    let msg = s9_msg(
        "system",
        &format!("{prefix}s9taskI"),
        "chat9",
        "",
        "task response body",
        std::collections::HashMap::new(),
    );
    in_tx.send(msg).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let out = out_rx.recv().await.expect("continuation final published");
    assert!(
        out.content.contains("cont inline final"),
        "got: {}",
        out.content
    );
}

/// permits=1 → spawn 派发臂（1134-1166）。
#[tokio::test]
async fn bus_flow_continuation_spawned() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![resp("cont spawned final")])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        1,
    );
    let mgr = std::sync::Arc::new(crate::loop_continuation::ContinuationManager::new());
    // 生产不变量（快照复活封堵 2026-11-24）：user 行恒已在轮首落盘。
    crate::chat_log::append_chat_log("s9sess", "user", "go");
    mgr.save_continuation(
        "s9taskS",
        vec![LlmMessage {
            role: "user".to_string(),
            content: "go".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        }],
        "tcS",
        "web",
        "chat9",
        "s9sess",
        "",
    )
    .await;
    agent_loop.set_continuation_manager(mgr);

    let prefix = nemesis_types::constants::CLUSTER_CONTINUATION_PREFIX;
    let msg = s9_msg(
        "system",
        &format!("{prefix}s9taskS"),
        "chat9",
        "",
        "task response body",
        std::collections::HashMap::new(),
    );
    in_tx.send(msg).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    // spawned 任务可能晚于 pump 结束 → 轮询等待。
    let mut got = None;
    for _ in 0..40 {
        if let Ok(o) = out_rx.try_recv() {
            got = Some(o);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let out = got.expect("spawned continuation final published");
    assert!(
        out.content.contains("cont spawned final"),
        "got: {}",
        out.content
    );
}

/// Queue 模式：slash → Immediate 内联回复（1665）+ 普通消息 → Admitted
/// spawn 任务（1675-1683）。
#[tokio::test]
async fn bus_flow_queue_mode_immediate_and_admitted() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![resp("queue admitted final")])),
        test_config(),
        out_tx,
        ConcurrentMode::Queue,
        8,
        0,
    );
    in_tx.send(plain_msg("/help")).await.unwrap();
    in_tx.send(plain_msg("hello queue")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let first = out_rx.recv().await.expect("slash immediate reply");
    assert!(!first.content.is_empty());
    let second = out_rx.recv().await.expect("admitted turn final");
    assert!(
        second.content.contains("queue admitted final"),
        "got: {}",
        second.content
    );
}

/// __ASYNC__ 标记 → 续行快照保存 + 中间回复（4701-4766）。
#[tokio::test]
async fn bus_flow_async_marker_intermediate_reply() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            tc_resp(vec![s9_call("a1", "s9async", "{}")]),
            resp("never reached"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9async".to_string(), Box::new(AsyncMarkerTool));
    let mgr = std::sync::Arc::new(crate::loop_continuation::ContinuationManager::new());
    agent_loop.set_continuation_manager(mgr.clone());

    in_tx.send(plain_msg("call the peer")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let out = out_rx.recv().await.expect("intermediate reply published");
    assert!(
        out.content.contains("已经联系") && out.content.contains("PeerNine"),
        "got: {}",
        out.content
    );
    // 4724-4734 的快照保存在 tokio::spawn 里 —— run_bus_owned 返回时任务
    // 可能还没被调度。轮询 mgr 直至快照落内存（否则 spawn 体永不执行）。
    // 用 async has_continuation：sync 版在 runtime 内阻塞会 panic。
    let mut saved = false;
    for _ in 0..200 {
        if mgr.has_continuation("s9taskA").await {
            saved = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(saved, "spawned continuation snapshot for s9taskA landed");
}

/// data_store 用量记录（4295-4322）。
#[tokio::test]
async fn bus_flow_data_store_records_usage() {
    let _logs = capture_logs();
    let db = tempfile::tempdir().unwrap();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "usage reply".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: Some(crate::loop_executor::ObserverUsageInfo {
                prompt_tokens: 11,
                completion_tokens: 7,
                total_tokens: 18,
                cached_tokens: Some(2),
                cache_creation_tokens: Some(0),
                cache_read_tokens: Some(1),
            }),
            raw_request_body: None,
            raw_response_body: None,
        }])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_data_store(std::sync::Arc::new(
        nemesis_data::DataStore::open(&db.path().join("s9bus.db")).unwrap(),
    ));
    in_tx.send(plain_msg("hi")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final with usage");
    assert_eq!(out.content, "usage reply");
}

/// 主 dispatch 的 args_validator Fixed 臂（4625-4641）：typo "pth" → "path"
/// 自动修后执行，预算不受影响。
#[tokio::test]
async fn bus_flow_validator_fixed_arm_repairs_typo() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            tc_resp(vec![s9_call("v1", "s9path", "{\"pth\":\"x.rs\"}")]),
            resp("fixed flow done"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9path".to_string(), Box::new(StrictPathTool));
    in_tx.send(plain_msg("validate args")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after fixed repair");
    assert_eq!(out.content, "fixed flow done");
}

/// Invalid 臂：缺必填回灌结构化错误，tier 预算（big=P2C 起 2）耗尽 → 停环
/// 消息。停止判定严格大于（BUG-20261220-003）：预算内**两**轮连续失败各
/// 换一次带回灌的自纠轮，第**三**轮连败才终局（P2C 前预算 1 一轮即停）。
#[tokio::test]
async fn bus_flow_validator_invalid_arm_exhausts_budget() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            tc_resp(vec![s9_call("v2", "s9path", "{\"other\":1}")]),
            tc_resp(vec![s9_call("v3", "s9path", "{\"other\":1}")]),
            tc_resp(vec![s9_call("v4", "s9path", "{\"other\":1}")]),
            resp("never reached"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9path".to_string(), Box::new(StrictPathTool));
    in_tx.send(plain_msg("validate args")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("budget stop message");
    assert!(
        out.content.contains("工具参数校验连续失败"),
        "got: {}",
        out.content
    );
}

/// 批内双畸形调用（单响应 2 个 Invalid）：budget=2 容忍 2 连败——两份
/// 结构化错误都回灌后仍要给一次自纠 LLM 轮（BUG-20261220-003：旧判定
/// `>=` 在批内第 2 败即停轮，P2C 承诺的「看到错误 → 下轮自纠」恰在其
/// 动机场景落空；严格大于后第 3 败才终局）。
#[tokio::test]
async fn bus_flow_validator_batch_two_invalid_still_gets_retry_round() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            tc_resp(vec![
                s9_call("b1", "s9path", "{\"other\":1}"),
                s9_call("b2", "s9path", "{\"other\":1}"),
            ]),
            resp("batch recovered"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9path".to_string(), Box::new(StrictPathTool));
    in_tx.send(plain_msg("validate args twice")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("retry-round final");
    assert_eq!(out.content, "batch recovered");
}

/// max_tokens 截断 → continue-generation（4338-4360 一带）。
#[tokio::test]
async fn bus_flow_hit_cap_continue_generation() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "partial output cut mid".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: Some(crate::loop_executor::ObserverUsageInfo {
                    prompt_tokens: 5,
                    // 顶满默认 cap（DEFAULT_MAX_TOKENS=64K）——截断信号。
                    completion_tokens: nemesis_types::capability::DEFAULT_MAX_TOKENS,
                    total_tokens: 5 + nemesis_types::capability::DEFAULT_MAX_TOKENS,
                    cached_tokens: None,
                    cache_creation_tokens: None,
                    cache_read_tokens: None,
                }),
                raw_request_body: None,
                raw_response_body: None,
            },
            resp("continued to the end"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    in_tx.send(plain_msg("write a huge file")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after continuation");
    assert!(
        out.content.contains("continued to the end"),
        "got: {}",
        out.content
    );
}

/// ⑤ 重复成功 guard：同 (tool,args) 连续两次成功 → nudge（4756-4766）。
#[tokio::test]
async fn bus_flow_repeat_success_guard_nudges() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            tc_resp(vec![s9_call("w1", "s9write", "{\"a\":1}")]),
            tc_resp(vec![s9_call("w2", "s9write", "{\"a\":1}")]),
            resp("guard flow done"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9write".to_string(), Box::new(WriteOkTool));
    in_tx.send(plain_msg("write twice")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after guard nudge");
    assert_eq!(out.content, "guard flow done");
}

/// 巨型工具结果 → spill 落盘（4854-4882）。
#[tokio::test]
async fn bus_flow_big_tool_result_spills() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            tc_resp(vec![s9_call("b1", "s9big", "{}")]),
            resp("spill flow done"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9big".to_string(), Box::new(BigResultTool));
    agent_loop.set_workspace_root(ws.path().to_path_buf());
    // 平面位回落槽照旧注入（归属解析未命中时仍需它在场）；本测试的
    // 真实路由键消息进入即定形 → spill 实际走 home/spill/（下方断言）。
    let spill_root = ws.path().join("spill");
    agent_loop.set_spill_root(spill_root.clone());
    in_tx.send(plain_msg("read something huge")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after spill");
    assert_eq!(out.content, "spill flow done");
    // spill 落归属会话 home/spill/<sanitized session>/（2026-12-01 批次 2
    // spill plumbing：真实消息流在进入时已 v3 定形（meta 绑定在单例 home、
    // 树在 workspace_root 下），工具溢出随归属会话收拢——`log_session_key
    // .unwrap_or(session_key)` 解析命中 home → 平面位 spill_root 不再用）。
    // 锚点解析走生产同源 `resolve_session_home`（类型段不硬编码）。
    let home = crate::session_home::resolve_session_home(ws.path(), "agent:main:main")
        .expect("消息定形后归属会话 home 应在场");
    // 文件名约定不变：sanitize 后的 session 子目录 + stamp_call_id。
    let session_dir = home.join("spill").join("agent_main_main");
    let entries: Vec<_> = std::fs::read_dir(&session_dir)
        .expect("spill session dir exists")
        .collect();
    assert!(
        !entries.is_empty(),
        "spill file written under {:?}",
        session_dir
    );
}

/// write_file 触到指令链文件 → digest 失效（4925-4980）。
#[tokio::test]
async fn bus_flow_instruction_chain_touch_invalidates() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("AGENTS.md"), "# s9 agent rules\n").unwrap();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            tc_resp(vec![s9_call(
                "c1",
                "write_file",
                &serde_json::json!({"path": ws.path().join("AGENTS.md").to_string_lossy()})
                    .to_string(),
            )]),
            resp("chain touch done"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("write_file".to_string(), Box::new(WriteOkTool));
    agent_loop.set_workspace_root(ws.path().to_path_buf());
    in_tx.send(plain_msg("edit the agent file")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after chain touch");
    assert_eq!(out.content, "chain touch done");
}

/// LLM hook Retry → 重呼成功臂（4247-4251）。
struct RetryOnceHook {
    fired: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl crate::hooks::LlmHook for RetryOnceHook {
    fn name(&self) -> String {
        "s9-retry-once".to_string()
    }
    async fn post_llm_call(
        &self,
        _call: &crate::hooks::HookLlmCall,
        _response: &LlmResponse,
    ) -> crate::hooks::LlmResponseDecision {
        if !self.fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
            crate::hooks::LlmResponseDecision::Retry {
                reason: "s9 needs regeneration".to_string(),
            }
        } else {
            crate::hooks::LlmResponseDecision::Allow
        }
    }
}

#[tokio::test]
async fn bus_flow_hook_retry_succeeds() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            resp("first attempt"),
            resp("regenerated answer"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.add_llm_hook(std::sync::Arc::new(RetryOnceHook {
        fired: std::sync::atomic::AtomicBool::new(false),
    }));
    in_tx.send(plain_msg("hook me")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after hook retry");
    assert_eq!(out.content, "regenerated answer");
}

/// LLM hook Retry → 重呼失败 → fail-open 保留原响应（4252-4255）。
struct AlwaysRetryHook;

#[async_trait]
impl crate::hooks::LlmHook for AlwaysRetryHook {
    fn name(&self) -> String {
        "s9-always-retry".to_string()
    }
    async fn post_llm_call(
        &self,
        _call: &crate::hooks::HookLlmCall,
        _response: &LlmResponse,
    ) -> crate::hooks::LlmResponseDecision {
        crate::hooks::LlmResponseDecision::Retry {
            reason: "again".to_string(),
        }
    }
}

#[tokio::test]
async fn bus_flow_hook_retry_fail_open() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(SeqResultProvider {
            responses: std::sync::Mutex::new(vec![
                Ok(resp("original answer")),
                Err("retry call failed".to_string()),
            ]),
        }),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.add_llm_hook(std::sync::Arc::new(AlwaysRetryHook));
    in_tx.send(plain_msg("hook fail open")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("fail-open keeps previous");
    assert_eq!(out.content, "original answer");
}

/// AgentLoop::handle_cluster_continuation 参考实现两臂（1794-1833，
/// #[allow(dead_code)]，主循环走自由函数；直调覆盖）。
#[tokio::test]
async fn handle_cluster_continuation_wrapper_both_arms() {
    let _logs = capture_logs();
    // 无 manager → warn 臂。
    {
        let agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
        let msg = plain_msg("wrapper body");
        agent_loop.handle_cluster_continuation("s9w1", &msg).await;
    }
    // 有 manager + 已存快照 → 内部调用臂。
    {
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
        let mut agent_loop = AgentLoop::new_bus(
            Box::new(MockLlmProvider::new(vec![resp("wrapper final")])),
            test_config(),
            out_tx,
            ConcurrentMode::Reject,
            8,
            0,
        );
        let mgr = std::sync::Arc::new(crate::loop_continuation::ContinuationManager::new());
        // 生产不变量（快照复活封堵 2026-11-24）：user 行恒已在轮首落盘。
        crate::chat_log::append_chat_log("s9sess", "user", "go");
        mgr.save_continuation(
            "s9w2",
            vec![LlmMessage {
                role: "user".to_string(),
                content: "go".to_string(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            }],
            "tcW",
            "web",
            "chat9",
            "s9sess",
            "",
        )
        .await;
        agent_loop.set_continuation_manager(mgr);
        let msg = plain_msg("wrapper body");
        agent_loop.handle_cluster_continuation("s9w2", &msg).await;
        let out = out_rx.recv().await.expect("wrapper final published");
        assert!(
            out.content.contains("wrapper final"),
            "got: {}",
            out.content
        );
    }
}

/// summarize_bare_concat_owned 的 Err 臂（6527-6535）。
#[tokio::test]
async fn summarize_bare_concat_owned_error_arm() {
    let _logs = capture_logs();
    let t1 = turn("user", "hello world");
    let t2 = turn("assistant", "hi there");
    let update = crate::r#loop::compact::SummaryUpdate {
        existing: "existing",
        new_segment_turns: 0,
        ledger: &[],
        exec_ledger: &[],
    };
    let out = summarize_bare_concat_owned(
        "summarize-bare-concat",
        &[&t1, &t2],
        &update,
        &ErrProvider,
        "m",
        "test-session",
        None,
    )
    .await;
    assert!(out.is_err(), "failed summary must yield Err");
}

/// maybe_update_summary 的 compaction stuck 计数（2882-2894）：预置
/// last_summary_tokens + consecutive_failures，摘要失败 → 计数到顶 →
/// stuck warn + paused。
#[tokio::test]
async fn maybe_update_summary_compaction_stuck_marks_paused() {
    let (_guard, buf) = capture_logs_to_buf();
    let instance = AgentInstance::new(test_config());
    // 空转前缀闸：单消息须在摘要上限内（window=100 → 50 tok →
    // ≤200 字符）——超限轮整段被闸门判「无事可做」，烧不到失败计数；stuck
    // 闩的真失败形态 = 有效尺寸轮 + LLM 失败（ErrProvider）。同时总 tail
    // 须超 keep_recent 预算（默认 20000）：600 轮 × 40 tok = 24000，边界
    // 才会推进（new_c > c），触发侧记账块才可达。
    let mut hist = vec![turn("system", "sys prompt")];
    let body = "y".repeat(160);
    for i in 0..600 {
        hist.push(turn(if i % 2 == 0 { "user" } else { "assistant" }, &body));
    }
    instance.set_history(hist);

    let agent_loop = AgentLoop::new(Box::new(ErrProvider), test_config());
    // 窗口未知时 auto-summarization 整体被抑制（实证：
    // 旧测试连 stuck 分支都没进过——capture 里只有 suppression warn）。挂
    // config 文件给 model_list 条目带 context_window=100 解除抑制
    // （loop/tests.rs keep_tokens_config_file 的注记）。
    let cfg_path = std::env::temp_dir().join(format!(
        "nemesis_test_s9_stuck_cfg_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &cfg_path,
        serde_json::json!({
            "model_list": [{"model_name": "test-model", "context_window": 100}]
        })
        .to_string(),
    )
    .unwrap();
    agent_loop.set_config_path(cfg_path.clone());
    {
        let mut states = agent_loop.compact_state.lock();
        let st = states.entry("agent:test/s9stuck".to_string()).or_default();
        st.last_summary_tokens = 1; // 任意 >0 → ineffective(1, 大 tail) = true
        st.consecutive_failures = 1; // ineffective 再 +1 即达 COMPACT_STUCK_LIMIT=2
    }
    // stuck 判定在 summarize LLM 调用**之前**（纯 token 数比较）：大 tail →
    // will_summarize → ineffective → 计数到顶 → warn + paused_stuck 提前
    // return，provider 永不被调。
    agent_loop
        .maybe_update_summary(&instance, "agent:test/s9stuck", "web", "chat1", true)
        .await;
    // 名字承诺 marks_paused——此前零断言，计数到顶的
    // warn + paused 闩回归（阈值比错/闩没置）测试照绿。
    let captured = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    assert!(
        !captured.contains("context window unknown"),
        "config 已提供窗口，不得再被 W2 抑制\n--- captured ---\n{captured}"
    );
    assert!(
        captured.contains("compaction stuck"),
        "计数到顶必须发出 compaction stuck 警告并暂停自动压缩\n--- captured ---\n{captured}"
    );
    let states = agent_loop.compact_state.lock();
    let st = states
        .get("agent:test/s9stuck")
        .expect("compact state entry");
    assert!(
        st.consecutive_failures >= 2,
        "失败计数必须到达 COMPACT_STUCK_LIMIT(2)，实际 {}",
        st.consecutive_failures
    );
    let _ = std::fs::remove_file(&cfg_path);
}

// ============================================================================
// 收尾批（94.2% → 95% 冲刺）：错误恢复梯 / hook 取消 / Queue 臂 / 摘要
// 成败两路 / spill 三臂 / 并行只读批重放 / reinject 双臂。
// ============================================================================

/// 首次调用可门控的 provider：chat 先 notify started，第 1 次调用额外等
/// release；测试用它把 turn 卡在 LLM 调用处，从外部 cancel_session。
struct GateProvider {
    started: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
    responses: std::sync::Mutex<Vec<LlmResponse>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl GateProvider {
    fn new(
        responses: Vec<LlmResponse>,
    ) -> (
        Self,
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let started = std::sync::Arc::new(tokio::sync::Notify::new());
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        (
            Self {
                started: started.clone(),
                release: release.clone(),
                responses: std::sync::Mutex::new(responses),
                calls: std::sync::atomic::AtomicUsize::new(0),
            },
            started,
            release,
        )
    }
}

#[async_trait]
impl LlmProvider for GateProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.started.notify_one();
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
            self.release.notified().await;
        }
        let mut q = self.responses.lock().unwrap();
        if q.is_empty() {
            Ok(resp("gate exhausted"))
        } else {
            Ok(q.remove(0))
        }
    }
}

/// 可门控的工具：execute 通知 started 后阻塞等 release —— 测试在工具执行
/// 期间从外部 cancel_session。
struct GatedTool {
    started: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Tool for GatedTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        self.started.notify_one();
        self.release.notified().await;
        Ok("gated tool ok".to_string())
    }
}

/// post_llm_call 里取消本 session 的 hook —— 确定性打中 4568 的
/// 「工具执行前取消」检查（chat 已返回、dispatch 未跑）。
struct CancelInHookHook {
    handle: std::sync::Arc<AgentLoop>,
    session: String,
}

#[async_trait]
impl crate::hooks::LlmHook for CancelInHookHook {
    fn name(&self) -> String {
        "s9-cancel-in-hook".to_string()
    }
    async fn post_llm_call(
        &self,
        _call: &crate::hooks::HookLlmCall,
        _response: &LlmResponse,
    ) -> crate::hooks::LlmResponseDecision {
        let _ = self.handle.cancel_session(&self.session);
        crate::hooks::LlmResponseDecision::Allow
    }
}

/// 事件驱动收帧（2026-11-16 flake 根修，与 cancel_linkage_tests 同族根因）：
/// Queue/Steer/摘要等模式的回合是 detached spawn——run_bus 返回不 join
/// 在飞轮，终局出站（finish_message 在 process_admitted 返回后才发布）
/// 结构性落在泵退出之后；旧「200ms 静默窗收口」是在赌墙钟，重负载下
/// 发布延迟超窗即空收口假红。改为 recv 循环直到全部期望子串齐活或
/// 10s 死线兜底（真丢帧时断言给出现场，不挂死）。
async fn wait_for_frames(
    out_rx: &mut tokio::sync::mpsc::Receiver<nemesis_types::channel::OutboundMessage>,
    needles: &[&str],
) -> Vec<String> {
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut seen = vec![false; needles.len()];
    while seen.iter().any(|s| !s) {
        let m = match tokio::time::timeout_at(deadline, out_rx.recv()).await {
            Ok(Some(m)) => m,
            _ => break, // 死线到（真丢帧）或通道关——断言给出现场
        };
        for (i, needle) in needles.iter().enumerate() {
            if m.content.contains(needle) {
                seen[i] = true;
            }
        }
        got.push(m.content);
    }
    got
}

/// 上下文错误 → 压缩重试成功（3887-3950），voice_playback=true 连带
/// 3912-3919 的重注入臂 + 重试路的 tool 定义重建闭包（3932-3938 ——
/// `self.tools` 非空才执行）。
#[tokio::test]
async fn bus_flow_context_error_compression_retry_recovers() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(SeqResultProvider {
            responses: std::sync::Mutex::new(vec![
                Err("context length exceeded".to_string()),
                // 压缩重试内部会再呼一次（恢复路消费），成功后主循环回到
                // chat 臂还要再呼一次 —— 共 3 次调用。
                Ok(resp("compressed ok")),
                Ok(resp("compressed ok")),
            ]),
        }),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    // 注册一个工具让重试路的 tool-defs 映射闭包真正迭代。
    agent_loop.register_tool("s9echo".to_string(), Box::new(EchoTool));
    let mut msg = plain_msg("way too long");
    msg.voice_playback = Some(true);
    in_tx.send(msg).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after compression retry");
    assert!(
        out.content.contains("compressed ok"),
        "got: {}",
        out.content
    );
}

/// 瞬时错误（503）→ 重试成功（4037-4078；重试路的 tool-defs 闭包
/// 4051-4057 需注册工具）。
#[tokio::test]
async fn bus_flow_transient_error_retry_recovers() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(SeqResultProvider {
            responses: std::sync::Mutex::new(vec![
                Err("HTTP 503: service unavailable".to_string()),
                Ok(resp("transient ok")),
            ]),
        }),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9echo".to_string(), Box::new(EchoTool));
    in_tx.send(plain_msg("flaky provider")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after transient retry");
    assert!(out.content.contains("transient ok"), "got: {}", out.content);
}

/// 连续空 final → RetryWithNudge ×2 后 GiveUp（4495-4503）。
#[tokio::test]
async fn bus_flow_empty_final_gives_up_after_budget() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![resp("   "), resp(""), resp("")])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    in_tx.send(plain_msg("say nothing")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("give-up notice");
    assert!(
        out.content.contains("模型多次未给出有效答复"),
        "got: {}",
        out.content
    );
}

/// ⑧ 跨轮文本重复 → repetition nudge 入队（4383-4388）→ 下一轮 LLM 调用
/// 前 build_messages 重注入（3713-3726）。重复必须发生在**非 final** 的
/// 响应上（带 tool_calls 且未 finished），轮次才会继续、nudge 才会被消费。
#[tokio::test]
async fn bus_flow_prose_repetition_sets_nudge() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "dup prose answer".to_string(),
                tool_calls: vec![s9_call("r1", "s9echo", "{}")],
                finished: false,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            },
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "dup prose answer".to_string(),
                tool_calls: vec![s9_call("r2", "s9echo", "{}")],
                finished: false,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            },
            resp("final after repetition nudge"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9echo".to_string(), Box::new(EchoTool));
    in_tx.send(plain_msg("repeat yourself")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;
    let out = out_rx.recv().await.expect("final after repetition nudge");
    assert!(
        out.content.contains("final after repetition nudge"),
        "got: {}",
        out.content
    );
}

/// Queue 模式 continuation 臂（1651-1656）。
#[tokio::test]
async fn bus_flow_queue_mode_continuation_arm() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![resp("cont queue final")])),
        test_config(),
        out_tx,
        ConcurrentMode::Queue,
        8,
        0,
    );
    let mgr = std::sync::Arc::new(crate::loop_continuation::ContinuationManager::new());
    // 生产不变量（快照复活封堵 2026-11-24）：user 行恒已在轮首落盘。
    crate::chat_log::append_chat_log("s9sess", "user", "go queue");
    mgr.save_continuation(
        "s9taskQ",
        vec![LlmMessage {
            role: "user".to_string(),
            content: "go queue".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        }],
        "tcQ",
        "web",
        "chat9",
        "s9sess",
        "",
    )
    .await;
    agent_loop.set_continuation_manager(mgr);

    let prefix = nemesis_types::constants::CLUSTER_CONTINUATION_PREFIX;
    let msg = s9_msg(
        "system",
        &format!("{prefix}s9taskQ"),
        "chat9",
        "",
        "queue task response",
        std::collections::HashMap::new(),
    );
    in_tx.send(msg).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let out = out_rx.recv().await.expect("queue continuation final");
    assert!(
        out.content.contains("cont queue final"),
        "got: {}",
        out.content
    );
}

/// Queue 模式 history 请求 → gate Ungated（2175-2176）→ spawn_turn_task
/// （1668-1673）→ process_ungated 的 history 分支（2289-2293）。
#[tokio::test]
async fn bus_flow_queue_mode_history_ungated_spawn() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![])),
        test_config(),
        out_tx,
        ConcurrentMode::Queue,
        8,
        0,
    );
    let mut meta = std::collections::HashMap::new();
    meta.insert("request_type".to_string(), "history".to_string());
    let msg = s9_msg("web", "user1", "chatQ", "web:chatQ", "not-json{{", meta);
    in_tx.send(msg).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let out = tokio::time::timeout(std::time::Duration::from_secs(3), out_rx.recv())
        .await
        .expect("spawned history handler replied in time")
        .expect("history error response published");
    assert!(!out.content.is_empty());
}

/// outbound 通道对端已关 → finish_message 发送失败 warn（1593-1594）。
#[tokio::test]
async fn bus_flow_outbound_send_fail_warns() {
    let _logs = capture_logs();
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(16);
    drop(out_rx); // 对端消失：所有 send 立刻 Err
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![])),
        test_config(),
        out_tx,
        ConcurrentMode::Queue,
        8,
        0,
    );
    in_tx.send(plain_msg("/help")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await; // 不 panic 即覆盖 warn 臂
}

/// 预置大历史的 session store。
/// 先 get_or_create 物化条目 —— set_history 的 `get_mut` 只改已存在的
/// session，条目缺失时是静默 no-op（曾导致大历史根本没写进 store，
/// get_or_create 反而走了全局 chat_log 自愈重放）。
fn big_history_store(
    dir: &std::path::Path,
    key: &str,
) -> std::sync::Arc<crate::session::SessionStore> {
    let store = crate::session::SessionStore::new_with_storage(dir);
    let _ = store.get_or_create(key); // 可能在 tempdir 里触发一次自愈落盘，无妨
    let mut turns = vec![turn("system", "sys prompt")];
    let body = "z".repeat(2400);
    // 50 条 × 2400 字符（2400/4 = 600 tok/条）≈ 30k tokens：超过 summarize
    // 阈值（32k 窗 × 75% = 24k）；50 条 >10 也走全量单请求（2026-12-18
    // 全量优先改造——分批只是超限备选），provider 队列备 1 份摘要即可。
    for i in 0..50 {
        turns.push(turn(if i % 2 == 0 { "user" } else { "assistant" }, &body));
    }
    let stored: Vec<crate::session::StoredMessage> = turns
        .iter()
        .map(crate::session::StoredMessage::from)
        .collect();
    store.set_history(key, stored);
    store.save(key).unwrap();
    assert!(
        !store.get_history(key).is_empty(),
        "big history actually landed in the store"
    );
    std::sync::Arc::new(store)
}

/// 摘要成功路（2026-11-27 轮顶压力闸后时序）：轮 1 顶部压缩先行（大历史
/// 夹具第一轮 LLM 调用前就超阈值）→ 注记外发 → cache 写回 → 主轮答复
/// （消费队列最后一份）→ 会话持久化。
#[tokio::test]
async fn bus_flow_summary_success_notice_and_persist() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    // new_bus 装了默认 route resolver：web 消息实际路由到
    // session_key "agent:main:main"（不是 "web:chat1"）——大历史必须写在
    // 真实路由键下，否则 get_or_create_instance 读不到（还会触发 chat_log
    // 自愈重建把历史换成全局测试日志的重放）。
    let store = big_history_store(ws.path(), "agent:main:main");
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            // 轮顶压力闸：压缩先行——全量单请求 1 次调用消费队列第一份；
            // 主轮答复拿第二份 "final ok"（turn 末尾部已落阈值之下，不再有
            // 第二次压缩调用）。
            resp("S9 SUMMARY TEXT"),
            resp("final ok"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_session_store(store.clone());
    // 后 fallback 窗口升到 128k（摘要阈值随之抬到 96k tokens），本测试
    // 固定走显式 context_window=32000（阈值 24k），让大历史夹具
    // （≈30k tokens）不依赖 fallback 默认值。
    let cfg_path = ws.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"model_list": [{"model_name": "test-model", "model": "test-model", "context_window": 32000}]}"#,
    )
    .unwrap();
    agent_loop.set_config_path(cfg_path);
    in_tx.send(plain_msg("summarize me")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    // "final ok" 是 turn 任务收尾（process_admitted 持久化完成之后）——
    // 见两帧 ⇒ store.set_summary 已落，下方 get_summary 断言无竞态。
    let outs = wait_for_frames(&mut out_rx, &["正在折叠较早历史为摘要", "final ok"]).await;
    assert!(
        outs.iter().any(|c| c.contains("正在折叠较早历史为摘要")),
        "压缩进行中徽标回执照发（2026-11-09 徽标化，原英文回执废除）, got: {:?}",
        outs
    );
    assert!(
        outs.iter().any(|c| c.contains("final ok")),
        "got: {:?}",
        outs
    );
    // 摘要写回 store（3239-3240 set_summary）。
    assert!(
        store
            .get_summary("agent:main:main")
            .contains("S9 SUMMARY TEXT"),
        "summary persisted"
    );
}

/// 摘要失败路：ErrProvider → summarize Err → None → loud warn（2975-2981），
/// cache 不推进。
#[tokio::test]
async fn bus_flow_summary_failure_warns_and_keeps_cache_empty() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    // 同上：真实路由键是 agent:main:main。
    let store = big_history_store(ws.path(), "agent:main:main");
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(ErrProvider),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_session_store(store.clone());
    // 同上：显式 32000 窗口，让夹具阈值断言不依赖的 128k fallback。
    let cfg_path = ws.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"model_list": [{"model_name": "test-model", "model": "test-model", "context_window": 32000}]}"#,
    )
    .unwrap();
    agent_loop.set_config_path(cfg_path);
    in_tx
        .send(plain_msg("summarize me but fail"))
        .await
        .unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let outs = wait_for_frames(&mut out_rx, &["正在折叠较早历史为摘要", "摘要未能生成"]).await;
    assert!(
        outs.iter().any(|c| c.contains("正在折叠较早历史为摘要")),
        "压缩进行中徽标回执照发（尝试前发出）, got: {:?}",
        outs
    );
    assert!(
        outs.iter().any(|c| c.contains("摘要未能生成")),
        "失败回执照发（仅实时，2026-11-09 徽标化）, got: {:?}",
        outs
    );
    assert!(
        store.get_summary("agent:main:main").is_empty(),
        "failed summarize must not advance the cache"
    );
}

/// 计数 provider：轮末停用回归钉（bus_flow_finalize_pressure_reply_not_blocked）
/// 专用——记录 provider 被调用总次数。轮末点若被还原（finalize 再调摘要器），
/// 同一夹具调用数 1→2，测试立即红。
struct CountingProvider {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    responses: std::sync::Mutex<Vec<LlmResponse>>,
}

impl CountingProvider {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            responses: std::sync::Mutex::new(responses),
        }
    }
}

#[async_trait]
impl LlmProvider for CountingProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut responses = self.responses.lock().unwrap();
        if responses.is_empty() {
            Ok(resp("No more responses"))
        } else {
            Ok(responses.remove(0))
        }
    }
}

/// 轮末停用回归钉（2026-11-27 第二批核心承诺）：turn 收尾时尾巴已超阈值
/// （30k 字符巨型 final 回复 ≈ 7.5k tokens > 触发 6000），finalize **不再
/// 调用摘要器**——最终回复即时出站、无压缩延迟、无摘要落盘。若有人还原
/// turn.rs 的轮末调用点：同一夹具下 finalize 会对折叠区 [sys,u1,a1]（含
/// user、worthwhile 成立）真实发起摘要 → 调用数 1→2，本测试红。
#[tokio::test]
async fn bus_flow_finalize_pressure_reply_not_blocked() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    let key = "agent:main:main";
    let inner = crate::session::SessionStore::new_with_storage(ws.path());
    let _ = inner.get_or_create(key);
    // 先前交换必须存在：折叠区 [sys,u1,a1] 含 user 才会让「还原后的轮末点」
    // 真的发摘要（fold 区只有 system 时空转闸会诚实 skip，判别失效）。
    let turns = [
        turn("system", "sys prompt"),
        turn("user", &"a".repeat(5000)),
        turn("assistant", &"b".repeat(5000)),
    ];
    let stored: Vec<crate::session::StoredMessage> = turns
        .iter()
        .map(crate::session::StoredMessage::from)
        .collect();
    inner.set_history(key, stored);
    inner.save(key).unwrap();
    let store = std::sync::Arc::new(inner);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let provider = CountingProvider::new(vec![
        // 唯一一次调用 = 主轮答复：30k 字符 final 回复落盘后 finalize 处
        // 尾巴超阈值（窗口 8000 → 触发 6000 = 75%）。
        resp(format!("{}huge answer done", "z".repeat(30_000)).as_str()),
    ]);
    let calls = provider.calls.clone();
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_session_store(store.clone());
    let cfg_path = ws.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"model_list": [{"model_name": "test-model", "model": "test-model", "context_window": 8000}], "agents": {"defaults": {"compact_keep_recent_tokens": 3000}}}"#,
    )
    .unwrap();
    agent_loop.set_config_path(cfg_path);
    in_tx
        .send(plain_msg("give me a huge answer"))
        .await
        .unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    // 注意：bus 泵是 gate+spawn——run_bus_owned 在 in_rx 关闭时即返回，
    // turn 任务在 current-thread runtime 上靠测试体 await 让路才被轮询。
    // 必须 await 等帧（同步 try_recv 会让 spawn 的 turn 永远不被调度，
    // calls/frames 恒空——GAP-1 首版夹具坑，2026-11-27）。
    let mut outs = wait_for_frames(&mut out_rx, &["huge answer done"]).await;
    // final 之后给 turn 收尾一个静默窗，排干残余帧再断言调用数/落盘。
    while let Ok(Some(m)) =
        tokio::time::timeout(std::time::Duration::from_millis(500), out_rx.recv()).await
    {
        outs.push(m.content);
    }

    // 最终回复在场且全程零压缩徽标/零摘要完成注记
    // （轮 1 顶低压 no-op + finalize 停用 ⇒ 两端都不压；若轮末点被还原，
    // finalize 徽标会先于 final 出现在 outs 里）。
    assert!(
        outs.iter().any(|c| c.contains("huge answer done")),
        "final reply must go out (轮末停用：回复不被压缩阻塞), got: {outs:?}"
    );
    assert!(
        outs.iter()
            .all(|c| !c.contains("正在折叠较早历史为摘要") && !c.contains("已折叠较早历史为摘要")),
        "轮顶 no-op + finalize 停用：全程零压缩徽标, got: {outs:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "轮末停用：finalize 不得再调 provider（还原 turn.rs 轮末调用点会变 2）"
    );
    assert!(
        store.get_summary(key).is_empty(),
        "无摘要落盘（压缩从未发生）"
    );
}

/// 轮顶边界轴接线回归钉（2026-11-27 第二批）：turns_used==0 + B17 开 →
/// 轮顶首回合用 soft 位（trigger×2/3）。夹具信号落 [soft, trigger) 区间
/// （≈7000 ∈ [6000, 9000)）：boundary 开 → 首轮顶压缩发生；不开/低于 soft
/// 不触发的语义由 compact_signal_tests（b17_boundary_off / b17_below_soft）
/// 钉住，此处钉 run_loop 接线臂。
#[tokio::test]
async fn bus_flow_boundary_axis_soft_band_first_round_top() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    let key = "agent:main:main";
    let inner = crate::session::SessionStore::new_with_storage(ws.path());
    let _ = inner.get_or_create(key);
    // sys + 4 交换 × 3500 字符（≈875 tok/条）= 8 条 ≈ 7000 tokens；
    // 入站消息极小。keep 3000 → covers 落在 u5（user-first 钳制），
    // 折叠区 [sys,u1,a2,u3,a4] 含 user、4 条 ≤ 10 → 单次摘要调用。
    let mut turns = vec![turn("system", "sys prompt")];
    for i in 0..8 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        turns.push(turn(role, &"w".repeat(3500)));
    }
    let stored: Vec<crate::session::StoredMessage> = turns
        .iter()
        .map(crate::session::StoredMessage::from)
        .collect();
    inner.set_history(key, stored);
    inner.save(key).unwrap();
    let store = std::sync::Arc::new(inner);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            resp("S9 SUMMARY TEXT"),
            resp("final ok"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_session_store(store.clone());
    let cfg_path = ws.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"model_list": [{"model_name": "test-model", "model": "test-model", "context_window": 12000}], "agents": {"defaults": {"compact_boundary": true, "compact_keep_recent_tokens": 3000}}}"#,
    )
    .unwrap();
    agent_loop.set_config_path(cfg_path);
    in_tx.send(plain_msg("go")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let outs = wait_for_frames(&mut out_rx, &["正在折叠较早历史为摘要", "final ok"]).await;
    assert!(
        outs.iter().any(|c| c.contains("正在折叠较早历史为摘要")),
        "边界轴 soft 位必须在轮顶首回合触发（turns_used==0 + compact_boundary）, got: {:?}",
        outs
    );
    assert!(
        outs.iter().any(|c| c.contains("final ok")),
        "got: {:?}",
        outs
    );
    assert!(
        store.get_summary(key).contains("S9 SUMMARY TEXT"),
        "summary persisted"
    );
}

/// 真·turn 中途压缩回归钉（2026-11-27 第一批原始需求）：turn 开始时低压
/// （轮 1 顶 no-op）→ 轮 1 响应带**两个并行工具调用**，B30 cap 裁剪后各
/// ≈8k 字符（≈2000 tok）落历史 → 轮 2 顶压力过线（≈7050 > 触发 6000）→
/// 压缩发生在**同一 turn 的轮与轮之间** → 折叠区含先前交换、当前 user
/// 留尾（user-first）→ turn 正常收口。
#[tokio::test]
async fn bus_flow_midturn_round_top_compression_after_tool_bloat() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    let key = "agent:main:main";
    let inner = crate::session::SessionStore::new_with_storage(ws.path());
    let _ = inner.get_or_create(key);
    // 先前交换一个（5000 字符 ≈1250 tok/条 → 先前总计 ≈2500 tok < 触发），
    // 保证轮 1 顶 no-op；工具载荷进来后才过线。
    let turns = [
        turn("system", "sys prompt"),
        turn("user", &"a".repeat(5000)),
        turn("assistant", &"b".repeat(5000)),
    ];
    let stored: Vec<crate::session::StoredMessage> = turns
        .iter()
        .map(crate::session::StoredMessage::from)
        .collect();
    inner.set_history(key, stored);
    inner.save(key).unwrap();
    let store = std::sync::Arc::new(inner);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![
            // 轮 1：非 final，带两个并行 s9big 调用（MidResultTool 40k，
            // cap 8000 → 各裁到 ≈8k 字符落历史）。
            LlmResponse {
                tool_calls: vec![s9_call("r1a", "s9big", "{}"), s9_call("r1b", "s9big", "{}")],
                finished: false,
                ..resp("reading big files")
            },
            // 轮 2 顶压缩：折叠区 [sys,u1,a1] 单次摘要调用。
            resp("S9 SUMMARY TEXT"),
            // 轮 2：收口。
            resp("final ok"),
        ])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9big".to_string(), Box::new(MidResultTool));
    agent_loop.set_session_store(store.clone());
    let cfg_path = ws.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"model_list": [{"model_name": "test-model", "model": "test-model", "context_window": 8000}], "agents": {"defaults": {"compact_keep_recent_tokens": 3000}}}"#,
    )
    .unwrap();
    agent_loop.set_config_path(cfg_path);
    in_tx.send(plain_msg("go big")).await.unwrap();
    drop(in_tx);
    agent_loop.run_bus_owned(in_rx).await;

    let outs = wait_for_frames(&mut out_rx, &["正在折叠较早历史为摘要", "final ok"]).await;
    assert!(
        outs.iter().any(|c| c.contains("正在折叠较早历史为摘要")),
        "压缩必须发生在 turn 中途（轮 2 顶，工具载荷撑破阈值）, got: {:?}",
        outs
    );
    assert!(
        outs.iter().any(|c| c.contains("final ok")),
        "中途压缩后 turn 照常收口, got: {:?}",
        outs
    );
    assert!(
        store.get_summary(key).contains("S9 SUMMARY TEXT"),
        "summary persisted"
    );
}

/// 40k 字符工具（spill 阈值之下、prune 阈值之上 → BelowThreshold 臂）。
struct MidResultTool;

#[async_trait]
impl Tool for MidResultTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("m".repeat(40_000))
    }
}

/// SpillFailed 臂（root 是文件 → create_dir_all 失败）+
/// BelowThreshold 臂（40k < 65536 → prune 档）。
#[tokio::test]
async fn bus_flow_spill_failed_and_below_threshold_both_prune() {
    let _logs = capture_logs();
    // 1) spill 根是已存在的文件 → SpillFailed → 回落 prune。走 detached
    //    轮 + 私有执行键：bus 流程的 "agent:main:main" 是全进程共享键
    //    （并行测试互相定形/读写同一份单例 meta，归属解析命中与否竞态
    //    不定），detached 轮不走消息定形、键私有 → 解析确定未命中 →
    //    消费根确定 = 平面位 blocker。与 bus 轮同一条 spill 管线
    //    （tool_batch gate），SpillFailed→prune 意图保真。
    {
        let ws = tempfile::tempdir().unwrap();
        let blocker = ws.path().join("spill");
        std::fs::write(&blocker, "i am a file").unwrap();
        let provider = MockLlmProvider::new(vec![
            tc_resp(vec![s9_call("f1", "s9big", "{}")]),
            resp("prune after spill fail"),
        ]);
        let mut agent_loop = AgentLoop::new(Box::new(provider), test_config());
        agent_loop.register_tool("s9big".to_string(), Box::new(BigResultTool));
        agent_loop.set_workspace_root(ws.path().to_path_buf());
        agent_loop.set_spill_root(blocker);
        let out = agent_loop
            .run_detached(
                "big but blocked",
                DetachedOpts {
                    session_key_override: Some("spillfail_blocked/1".to_string()),
                    ..DetachedOpts::default()
                },
            )
            .await
            .expect("detached spill-failure 轮应成功（spill 失败回落 prune 不炸轮）");
        assert!(out.contains("prune after spill fail"));
    }
    // 2) 40k 结果 < 65536 阈值 → BelowThreshold → prune 档。
    {
        let ws = tempfile::tempdir().unwrap();
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
        let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
        let mut agent_loop = AgentLoop::new_bus(
            Box::new(MockLlmProvider::new(vec![
                tc_resp(vec![s9_call("b1", "s9mid", "{}")]),
                resp("mid pruned done"),
            ])),
            test_config(),
            out_tx,
            ConcurrentMode::Reject,
            8,
            0,
        );
        agent_loop.register_tool("s9mid".to_string(), Box::new(MidResultTool));
        agent_loop.set_workspace_root(ws.path().to_path_buf());
        agent_loop.set_spill_root(ws.path().join("spill"));
        in_tx.send(plain_msg("mid size result")).await.unwrap();
        drop(in_tx);
        agent_loop.run_bus_owned(in_rx).await;
        let out = out_rx
            .recv()
            .await
            .expect("final after below-threshold prune");
        assert!(out.content.contains("mid pruned done"));
    }
}

/// （devtool-upgrade）：registry 有 spawn → prune 文案带子代理
/// 提示，且该文案不可重算 → 必须随 `tool_result_projection` 记档（与
/// spill 同理）；无 spawn → 投影为 None（纯重算路径，回放字节稳定）。
/// 端到端观察点：bus 流程收尾把 instance 历史落 session store（3700-3705），
/// 从 store 读 tool 轮断言投影字段。
struct SpawnStubTool;

#[async_trait]
impl Tool for SpawnStubTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("spawn stub".to_string())
    }
}

#[tokio::test]
async fn bus_flow_prune_hint_records_projection_only_with_spawn() {
    let _logs = capture_logs();
    let run_case = |register_spawn: bool| {
        let ws = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::session::SessionStore::new_in_memory());
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
        let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
        let mut agent_loop = AgentLoop::new_bus(
            Box::new(MockLlmProvider::new(vec![
                tc_resp(vec![s9_call("b1", "s9mid", "{}")]),
                resp("b3 done"),
            ])),
            test_config(),
            out_tx,
            ConcurrentMode::Reject,
            8,
            0,
        );
        agent_loop.register_tool("s9mid".to_string(), Box::new(MidResultTool));
        if register_spawn {
            agent_loop.register_tool("spawn".to_string(), Box::new(SpawnStubTool));
        }
        agent_loop.set_workspace_root(ws.path().to_path_buf());
        agent_loop.set_spill_root(ws.path().join("spill"));
        agent_loop.set_session_store(store.clone());
        async move {
            in_tx.send(plain_msg("b3 prune probe")).await.unwrap();
            drop(in_tx);
            agent_loop.run_bus_owned(in_rx).await;
            let out = out_rx.recv().await.expect("final after b3 prune");
            assert!(out.content.contains("b3 done"));
            // 40k < 65536 → prune 档（无 spill 文件）。
            let history = store.get_history("agent:main:main");
            let tool_turn = history
                .iter()
                .find(|m| m.role == "tool")
                .expect("tool turn in history");
            assert_eq!(tool_turn.tool_name.as_deref(), Some("s9mid"));
            // 历史原文保全（40k 全量）；投影才是模型可见形态。
            assert!(
                tool_turn.content.chars().count() >= 40_000,
                "history keeps the original result"
            );
            if register_spawn {
                let proj = tool_turn
                    .tool_result_projection
                    .as_ref()
                    .expect("hinted prune MUST record a projection override");
                assert!(
                    proj.contains("子代理") && proj.contains("spawn 工具"),
                    "projection carries the spawn hint"
                );
                assert!(proj.contains("中间省略"), "prune marker intact");
            } else {
                assert!(
                    tool_turn.tool_result_projection.is_none(),
                    "unhinted prune stays on the pure recompute path (no ledger row)"
                );
            }
        }
    };
    // 有 spawn：投影记档 + 带 hint 文案。
    run_case(true).await;
    // 无 spawn：投影 None（可重算，不占账本）。
    run_case(false).await;
}

/// record_last_channel / record_last_chat_id 落盘失败 warn（2653-2655 /
/// 2663-2665）：workspace 下 "state" 是文件 → save_atomic 失败。
#[test]
fn record_last_channel_and_chat_id_warn_on_save_failure() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("state"), "not a dir").unwrap();
    let mgr = nemesis_state::workspace_state::WorkspaceStateManager::new(ws.path());
    let mut agent_loop = AgentLoop::new(Box::new(MockLlmProvider::new(vec![])), test_config());
    agent_loop.set_state_manager(mgr);
    agent_loop.record_last_channel("web"); // 必须不 panic（warn 臂）
    agent_loop.record_last_chat_id("chat1"); // 同上
}

/// emit_observer_sync 双下沉（1770-1777）：observer_manager + legacy
/// callback 同时在场。
#[tokio::test]
async fn emit_observer_sync_reaches_manager_and_callback() {
    let _logs = capture_logs();
    let (out_tx, _out_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_observer_manager(std::sync::Arc::new(nemesis_observer::Manager::new()));
    let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = seen.clone();
    agent_loop.set_observer_callback(std::sync::Arc::new(
        move |event_type: &str, _data: &serde_json::Value| {
            sink.lock().unwrap().push(event_type.to_string());
        },
    ));
    agent_loop
        .emit_observer_sync(crate::loop_executor::ObserverEvent::ConversationStart {
            trace_id: "s9-trace".to_string(),
            session_key: "web:chat1".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            sender_id: "user1".to_string(),
            content: "hello observers".to_string(),
        })
        .await;
    let events = seen.lock().unwrap().clone();
    assert!(
        events.iter().any(|t| t.contains("conversation")),
        "legacy callback saw event: {:?}",
        events
    );
}

/// 并行只读批（≥2 个 read-only 调用）→ precomputed 重放两臂
/// （4613-4618）：全 Valid（reset 0，正常走完）与含 Invalid（+1 → big 档
/// 预算（P2C 起 2）被连续三批全 Invalid 耗尽（BUG-20261220-003 严格大于）
/// → 触发校验预算停）。
#[tokio::test]
async fn parallel_readonly_batch_replays_validation_counters() {
    let _logs = capture_logs();
    // 1) 两个调用都 Valid：precompute 全成功 → 重放走 else（reset）臂，
    //    正常收尾。
    {
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
        let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
        let mut agent_loop = AgentLoop::new_bus(
            Box::new(MockLlmProvider::new(vec![
                tc_resp(vec![
                    s9_call("p1", "s9echo", "{}"),
                    s9_call("p2", "s9strict", "{\"path\":\"x\"}"),
                ]),
                resp("parallel done"),
            ])),
            test_config(),
            out_tx,
            ConcurrentMode::Reject,
            8,
            0,
        );
        agent_loop.register_tool("s9echo".to_string(), Box::new(EchoTool));
        agent_loop.register_tool("s9strict".to_string(), Box::new(StrictPathTool));
        in_tx.send(plain_msg("run a parallel batch")).await.unwrap();
        drop(in_tx);
        agent_loop.run_bus_owned(in_rx).await;
        let out = out_rx.recv().await.expect("final after parallel batch");
        assert!(
            out.content.contains("parallel done"),
            "got: {}",
            out.content
        );
    }
    // 2) p2 缺必填 path → 校验失败 +1（串行臂；并行重放臂同源同一计数）
    //    → big 档预算（P2C 起 2）连续三批失败耗尽 → 校验预算停（两个臂都
    //    要真实跑到；P2C 前预算 1 一批即停）。停止判定严格大于
    //    （BUG-20261220-003）：批内只有失效调用——若混入 Valid 项，重放
    //    按序会先把计数器归零，单批净 +1 永远撞不到预算+1（=3）。
    {
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
        let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
        let mut agent_loop = AgentLoop::new_bus(
            Box::new(MockLlmProvider::new(vec![
                tc_resp(vec![s9_call("p2", "s9strict", "{}")]),
                tc_resp(vec![s9_call("p4", "s9strict", "{}")]),
                tc_resp(vec![s9_call("p6", "s9strict", "{}")]),
            ])),
            test_config(),
            out_tx,
            ConcurrentMode::Reject,
            8,
            0,
        );
        agent_loop.register_tool("s9echo".to_string(), Box::new(EchoTool));
        agent_loop.register_tool("s9strict".to_string(), Box::new(StrictPathTool));
        in_tx.send(plain_msg("run an invalid batch")).await.unwrap();
        drop(in_tx);
        agent_loop.run_bus_owned(in_rx).await;
        let out = out_rx.recv().await.expect("budget stop final");
        assert!(
            out.content.contains("已停止重试"),
            "validation budget stop fired, got: {}",
            out.content
        );
    }
}

/// LLM 调用进行中 cancel_session → 主 select 的 cancelled 臂
/// （3855-3862 附近，Done("已取消")）。
#[tokio::test]
async fn cancel_during_llm_call_breaks_turn() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (provider, started, _release) = GateProvider::new(vec![resp("never returns")]);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let handle = std::sync::Arc::new(agent_loop);
    let runner = tokio::spawn(handle.clone().run_bus_arc(in_rx));

    in_tx
        .send(plain_msg("cancel while thinking"))
        .await
        .unwrap();
    // 等 chat 真正进入（token 一定已创建）。
    tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
        .await
        .expect("chat started");
    // 真实路由 session_key 是 agent:main:main（默认 route resolver）。
    assert!(
        handle.cancel_session("agent:main:main"),
        "cancel token existed and was cancelled"
    );
    drop(in_tx);

    let out = tokio::time::timeout(std::time::Duration::from_secs(3), out_rx.recv())
        .await
        .expect("cancelled done published in time")
        .expect("outbound");
    assert!(out.content.contains("已取消"), "got: {}", out.content);
    let _ = runner.await;
}

/// P0-4 行为契约（2026-11-19 自查）：打断保留排队消息——
/// queue 模式下 turn 进行中排队的消息，在 turn 被 cancel_session 打断后
/// **不得静默消失**。契约链：取消只触发 token（打断在检查点收口，LLM
/// future 被弃但 calls 计数已落）→ process_admitted 收尾是直线链（token
/// 清理 → 守卫释放 → drain_next_turn_queue）→ drain 把队首经 reinject_tx
/// 重注入本 loop mpsc → 作为独立 turn 正常处理并出站。回归形态：打断
/// 收尾若跳过 drain，排队消息滞留 inbox 永不处理——出站止于「已取消」，
/// 排队消息的回复帧 timeout 红。
#[tokio::test]
async fn cancel_preserves_queued_next_turn_message() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    // 调用 #1 闩死（被取消轮停在 LLM 闸内）；调用 #2（排队消息的新
    // turn）跳过闸正常应答——GateProvider 按调用序计数。
    let (provider, started, _release) = GateProvider::new(vec![resp("queued message processed")]);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        ConcurrentMode::Queue,
        8,
        0,
    );
    let handle = std::sync::Arc::new(agent_loop);
    let runner = tokio::spawn(handle.clone().run_bus_arc(in_rx));

    in_tx.send(plain_msg("turn to be cancelled")).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
        .await
        .expect("first chat started");
    // busy 期间第二条消息 → Queue 模式由泵侧 gate 即时入 next_turn。
    in_tx
        .send(plain_msg("must survive the interrupt"))
        .await
        .unwrap();
    // 确定性等排队落位（不猜时序）。
    for _ in 0..100 {
        if handle.inbox_status("agent:main:main").next_turn == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        handle.inbox_status("agent:main:main").next_turn,
        1,
        "second message must be queued while busy"
    );
    assert!(
        handle.cancel_session("agent:main:main"),
        "cancel token existed and was cancelled"
    );
    drop(in_tx);

    // 期望出站全集：⏳ 排队回执（瞬态）+ 被取消轮「已取消」+ 排队消息
    // 新 turn 的正常回复。三帧不必比序（回执与取消存在微竞态），各自
    // 必须在场且不得有多余帧。
    let mut got_cancelled = false;
    let mut got_queued_reply = false;
    let mut frames = 0;
    while let Ok(Some(m)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), out_rx.recv()).await
    {
        frames += 1;
        if m.content.contains("已取消") {
            got_cancelled = true;
        }
        if m.content.contains("queued message processed") {
            got_queued_reply = true;
        }
        if got_cancelled && got_queued_reply {
            break;
        }
    }
    assert!(got_cancelled, "cancelled turn must publish 已取消");
    assert!(
        got_queued_reply,
        "queued message must still be processed after the interrupt (no silent loss)"
    );
    assert!(frames <= 3, "unexpected extra frames: {frames}");
    let _ = runner.await;
}

/// P0-4 行为契约（steer 臂）：steer 模式下 turn 进行中发入的 `!` 插话
/// 落 next_step；宿主 turn 被 cancel 打断、来不及在轮边界消费时，收尾
/// drain_next_turn_queue 的 transfer_next_step_to_next_turn 把插话转正为
/// next_turn 输入并重注入处理——「打断不丢插话」。回归形态：打断后
/// next_step 滞留（steer 窗口永久错过）——插话的回复帧 timeout 红。
#[tokio::test]
async fn cancel_preserves_pending_steer_message() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (provider, started, _release) = GateProvider::new(vec![resp("steer message processed")]);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        ConcurrentMode::Steer,
        8,
        0,
    );
    let handle = std::sync::Arc::new(agent_loop);
    let runner = tokio::spawn(handle.clone().run_bus_arc(in_rx));

    in_tx.send(plain_msg("turn to be cancelled")).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
        .await
        .expect("first chat started");
    // 宿主轮停在 LLM 闸内（不到轮边界）→ `!` 插话落 next_step 等注入。
    in_tx
        .send(plain_msg("!must survive the interrupt"))
        .await
        .unwrap();
    for _ in 0..100 {
        if handle.inbox_status("agent:main:main").next_step == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        handle.inbox_status("agent:main:main").next_step,
        1,
        "steer interjection must sit in next_step while the host turn is parked"
    );
    assert!(
        handle.cancel_session("agent:main:main"),
        "cancel token existed and was cancelled"
    );
    drop(in_tx);

    // 期望出站全集：⚡ 插话回执（瞬态）+「已取消」+ 转正后的插话回复。
    let mut got_cancelled = false;
    let mut got_steer_reply = false;
    let mut frames = 0;
    while let Ok(Some(m)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), out_rx.recv()).await
    {
        frames += 1;
        if m.content.contains("已取消") {
            got_cancelled = true;
        }
        if m.content.contains("steer message processed") {
            got_steer_reply = true;
        }
        if got_cancelled && got_steer_reply {
            break;
        }
    }
    assert!(got_cancelled, "cancelled turn must publish 已取消");
    assert!(
        got_steer_reply,
        "pending steer message must be transferred and processed after the interrupt (no silent loss)"
    );
    assert!(frames <= 3, "unexpected extra frames: {frames}");
    let _ = runner.await;
}

/// 工具执行进行中 cancel_session → chokepoint cancel 臂**立即中断**在飞
/// 工具（Phase 5 A1 回归锁——用户痛点「点击停止立刻就能停止」）：工具停在
/// GatedTool 等待内（**永不放行**），取消后 turn 必须在超时内以「已取消」
/// 收场——若回归为「等工具自愿返回再在下一轮顶部停」，本测试将等满超时
/// 红出来（旧形态的 r1.notify_one() 补拍已删除，打断即证）。
#[tokio::test]
async fn cancel_during_tool_execution_breaks_turn() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let tool_started = std::sync::Arc::new(tokio::sync::Notify::new());
    let tool_release = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![tc_resp(vec![s9_call(
            "t1", "s9gate", "{}",
        )])])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool(
        "s9gate".to_string(),
        Box::new(GatedTool {
            started: tool_started.clone(),
            release: tool_release.clone(),
        }),
    );
    let handle = std::sync::Arc::new(agent_loop);
    let runner = tokio::spawn(handle.clone().run_bus_arc(in_rx));

    in_tx.send(plain_msg("cancel mid tool")).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), tool_started.notified())
        .await
        .expect("tool started");
    assert!(
        handle.cancel_session("agent:main:main"),
        "cancel token existed and was cancelled"
    );
    // 关键：**不放行**工具（release 保持挂起）——立刻停止语义下 turn 仍须
    // 以「已取消」收场；打断失败（回归旧行为）= 工具永远停在这里、出站
    // 永不到达，timeout 红。
    drop(in_tx);

    let out = tokio::time::timeout(std::time::Duration::from_secs(3), out_rx.recv())
        .await
        .expect("cancelled done published in time (immediate interrupt)")
        .expect("outbound");
    assert!(out.content.contains("已取消"), "got: {}", out.content);
    let _ = runner.await;
}

/// 批内取消（≥2 工具串行批，cancel 命中工具 #1 执行中）→ 单发 Done
/// （双发遗留修正回归锁）：工具 #2 被 checkpoint 拦下不执行，
/// 出站恰好一条「已取消」——旧形态 push Done + Continue 会经下一轮器官 1
/// 顶检重发一次 = 聊天里两条「已取消」。
#[tokio::test]
async fn cancel_mid_batch_publishes_single_done() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let s1 = std::sync::Arc::new(tokio::sync::Notify::new());
    let r1 = std::sync::Arc::new(tokio::sync::Notify::new());
    let s2 = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![tc_resp(vec![
            s9_call("b1", "s9gate1", "{}"),
            s9_call("b2", "s9gate2", "{}"),
        ])])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool(
        "s9gate1".to_string(),
        Box::new(GatedTool {
            started: s1.clone(),
            release: r1.clone(),
        }),
    );
    agent_loop.register_tool(
        "s9gate2".to_string(),
        Box::new(GatedTool {
            started: s2,
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        }),
    );
    let handle = std::sync::Arc::new(agent_loop);
    let runner = tokio::spawn(handle.clone().run_bus_arc(in_rx));

    in_tx.send(plain_msg("cancel mid batch")).await.unwrap();
    // 工具 #1 已开跑 → cancel → 放行 → 工具 #2 前检查点应拦下并单发 Done。
    tokio::time::timeout(std::time::Duration::from_secs(3), s1.notified())
        .await
        .expect("tool#1 started");
    assert!(
        handle.cancel_session("agent:main:main"),
        "cancel token existed and was cancelled"
    );
    r1.notify_one();
    drop(in_tx);

    // 收完出站通道（runner 结束后通道关闭），断言恰好一条「已取消」。
    let mut outs = Vec::new();
    while let Ok(Some(m)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), out_rx.recv()).await
    {
        outs.push(m.content);
    }
    let cancels = outs.iter().filter(|c| c.contains("已取消")).count();
    assert_eq!(cancels, 1, "应恰好一条已取消（单发），实际: {outs:?}");
    let _ = runner.await;
}

/// post_llm_call hook 里 cancel → 工具执行前检查臂（4568-4574）。
#[tokio::test]
async fn hook_cancels_session_before_tool_dispatch() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![tc_resp(vec![s9_call(
            "h1", "s9echo", "{}",
        )])])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.register_tool("s9echo".to_string(), Box::new(EchoTool));
    let handle = std::sync::Arc::new(agent_loop);
    handle.add_llm_hook(std::sync::Arc::new(CancelInHookHook {
        handle: handle.clone(),
        session: "agent:main:main".to_string(),
    }));
    let runner = tokio::spawn(handle.run_bus_arc(in_rx));

    in_tx.send(plain_msg("hook cancels me")).await.unwrap();
    drop(in_tx);

    let out = tokio::time::timeout(std::time::Duration::from_secs(3), out_rx.recv())
        .await
        .expect("cancelled done published in time")
        .expect("outbound");
    assert!(out.content.contains("已取消"), "got: {}", out.content);
    let _ = runner.await;
}

/// Queue 模式排队消息的 drain：reinject_tx 有但接收端已关 → try_send 失败
/// warn（2401-2409），消息被丢弃（不再有第二个 final）。
#[tokio::test]
async fn queued_message_reinject_send_fail_warns_and_drops() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (provider, started, release) = GateProvider::new(vec![resp("first done")]);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        ConcurrentMode::Queue,
        8,
        0,
    );
    let (reinject_tx, reinject_rx) = tokio::sync::mpsc::channel(4);
    drop(reinject_rx); // try_send 必失败
    agent_loop.set_reinject_tx(reinject_tx);

    // Queue 模式的回合跑在 spawn_turn_task 里 —— pump 必须先启动，否则
    // 没人消费 in_rx，started 永远等不到。
    let runner = tokio::spawn(async move {
        agent_loop.run_bus_owned(in_rx).await;
    });

    in_tx.send(plain_msg("first message")).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
        .await
        .expect("first chat started");
    // busy 已置位：第二条进队列（busy 回执是第一条 outbound）。
    in_tx.send(plain_msg("second message")).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    release.notify_one();
    drop(in_tx);
    let _ = runner.await;
    // 回合任务与 pump 并发 —— 终局帧事件驱动等（见 wait_for_frames 注释）；
    // "first done" 是该 turn 最后一条出站，见帧后重注入已失败丢弃，
    // "second done" 的缺席断言随之安全。
    let outs = wait_for_frames(&mut out_rx, &["first done"]).await;
    assert!(
        outs.iter().any(|c| c.contains("first done")),
        "got: {:?}",
        outs
    );
    assert!(
        !outs.iter().any(|c| c.contains("second done")),
        "dropped message must not produce a second turn, got: {:?}",
        outs
    );
}

/// Queue 模式 drain：reinject_tx 未设置 → 排队消息就地 inline 处理
/// （2411-2438），第二个 final 正常发布。
#[tokio::test]
async fn queued_message_without_reinject_processes_inline() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (provider, started, release) =
        GateProvider::new(vec![resp("first done"), resp("second done")]);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        ConcurrentMode::Queue,
        8,
        0,
    );

    // 同上：先启动 pump（回合是 spawn 出去的任务）。
    let runner = tokio::spawn(async move {
        agent_loop.run_bus_owned(in_rx).await;
    });

    in_tx.send(plain_msg("first message")).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
        .await
        .expect("first chat started");
    in_tx.send(plain_msg("second message")).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    release.notify_one();
    drop(in_tx);
    let _ = runner.await;

    let outs = wait_for_frames(&mut out_rx, &["first done", "second done"]).await;
    assert!(
        outs.iter().any(|c| c.contains("first done"))
            && outs.iter().any(|c| c.contains("second done")),
        "both turns completed inline, got: {:?}",
        outs
    );
}

/// steer 逃生舱（4422-4432）：Steer 模式下模型正要收尾时来了
/// 未认领的 "!" 插话 → 不收尾、再跑一轮（下一轮顶部 claim 注入）。
#[tokio::test]
async fn steer_mode_escape_hatch_extends_turn() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    let (provider, started, release) =
        GateProvider::new(vec![resp("first answer"), resp("steer consumed answer")]);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        ConcurrentMode::Steer,
        8,
        0,
    );
    let runner = tokio::spawn(async move {
        agent_loop.run_bus_owned(in_rx).await;
    });

    in_tx.send(plain_msg("normal message")).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
        .await
        .expect("first chat started");
    // busy 已置位：'!' 前缀消息走 Steer 通道 → QueuedForNextStep 回执。
    in_tx.send(plain_msg("!urgent interjection")).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    release.notify_one();
    drop(in_tx);
    let _ = runner.await;

    let outs = wait_for_frames(&mut out_rx, &["已接收为紧急插话", "steer consumed answer"]).await;
    assert!(
        outs.iter().any(|c| c.contains("已接收为紧急插话")),
        "steer receipt published, got: {:?}",
        outs
    );
    assert!(
        outs.iter().any(|c| c.contains("steer consumed answer")),
        "turn extended and consumed the steer, got: {:?}",
        outs
    );
}

/// 集群续行归属：wrapper 参考实现臂从 msg.metadata 提取
/// source_node → 出站 meta 携带节点名。主循环 dispatch_continuation 的
/// 提取逻辑同款（owned String 进 spawn 闭包，行为由此测试锚定语义）。
#[tokio::test]
async fn cluster_continuation_wrapper_carries_source_node() {
    let _logs = capture_logs();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(MockLlmProvider::new(vec![resp("node final")])),
        test_config(),
        out_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let mgr = std::sync::Arc::new(crate::loop_continuation::ContinuationManager::new());
    // 生产不变量（快照复活封堵 2026-11-24）：user 行恒已在轮首落盘。
    crate::chat_log::append_chat_log("s9sess", "user", "go");
    mgr.save_continuation(
        "s9node",
        vec![LlmMessage {
            role: "user".to_string(),
            content: "go".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        }],
        "tcN",
        "web",
        "chatN",
        "s9nodesess",
        "",
    )
    .await;
    agent_loop.set_continuation_manager(mgr);
    // gateway Route 2 发布的 metadata 形状：source_node = worker 节点名。
    let mut metadata = std::collections::HashMap::new();
    metadata.insert("source_node".to_string(), "node-b".to_string());
    let msg = s9_msg(
        "web",
        "user1",
        "chatN",
        "web:chatN",
        "callback body",
        metadata,
    );
    agent_loop.handle_cluster_continuation("s9node", &msg).await;
    let out = out_rx.recv().await.expect("node final published");
    assert!(out.content.contains("node final"), "got: {}", out.content);
    assert_eq!(out.meta.source_node.as_deref(), Some("node-b"));
}

/// 阻塞第 `block_n` 次 chat 调用的脚本 provider：之前的调用立即返回脚本
/// 响应，命中 block_n 的调用在 release 上挂起（摘要调用确定性慢速窗口）。
struct BlockOnProvider {
    started: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
    responses: std::sync::Mutex<Vec<LlmResponse>>,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    block_n: usize,
}

impl BlockOnProvider {
    fn new(
        responses: Vec<LlmResponse>,
        block_n: usize,
    ) -> (
        Self,
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let started = std::sync::Arc::new(tokio::sync::Notify::new());
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            Self {
                started: started.clone(),
                release: release.clone(),
                responses: std::sync::Mutex::new(responses),
                calls: calls.clone(),
                block_n,
            },
            started,
            release,
            calls,
        )
    }
}

#[async_trait]
impl LlmProvider for BlockOnProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.started.notify_one();
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == self.block_n {
            self.release.notified().await;
        }
        let mut q = self.responses.lock().unwrap();
        if q.is_empty() {
            Ok(resp("blockon exhausted"))
        } else {
            Ok(q.remove(0))
        }
    }
}

/// 维护尾巴排队消息排空（真模型验证回归）：/compact 的 LLM 摘要
/// 可达分钟级，期间排队的消息此前在维护尾巴 release_session 后永久滞留
/// next_turn（排空只存在于 process_admitted 尾部；真实环境观察滞留 >20
/// 分钟）。修复后维护尾巴对称调用 drain_next_turn_queue——本测试用阻塞
/// 第 1 次 chat 调用（摘要）制造确定性维护窗口，断言排队消息在 compact
/// 完成后被重注入并完整过闸出第二个回合。
///
/// 注意：reinject_tx 与泵入站是同一 mpsc（生产同形），其存活让通道永不
/// 关闭——泵不靠 close 收口，测尾只 stop() 不 await runner。
#[tokio::test]
async fn maintenance_compact_tail_drains_queued_next_turn_message() {
    let _logs = capture_logs();
    const WARM_TURNS: usize = 5; // 历史 10 条 > K_TARGET(6)，/compact 才有摘要段
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(32);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(16);
    // 脚本：call0..4=预热回复；call5=摘要（阻塞点）；call6=排队消息回复。
    let mut script: Vec<LlmResponse> = (1..=WARM_TURNS)
        .map(|i| resp(&format!("warm reply {i}")))
        .collect();
    script.push(resp("标题：测试\n要点：一"));
    script.push(resp("queued reply"));
    let (provider, _started, release, calls) = BlockOnProvider::new(script, WARM_TURNS);
    let agent_loop = std::sync::Arc::new(AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        ConcurrentMode::Queue,
        8,
        0,
    ));
    // 重注入 = 泵入站通道本身（生产同形：drain claim 的队首回到正常消费）。
    agent_loop.set_reinject_tx(in_tx.clone());
    let runner = tokio::spawn({
        let al = agent_loop.clone();
        async move {
            AgentLoop::run_bus_arc(al, in_rx).await;
        }
    });

    // ① 预热 WARM_TURNS 轮：各轮立即返回，逐轮等完成（响应出站=会话已释放）。
    let mut got: Vec<String> = Vec::new();
    let mut deadline;
    for i in 1..=WARM_TURNS {
        in_tx
            .send(plain_msg(&format!("warm question {i}")))
            .await
            .unwrap();
        deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            while let Ok(o) = out_rx.try_recv() {
                got.push(o.content);
            }
            if got.iter().any(|c| c.contains(&format!("warm reply {i}"))) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "warm turn {i} never completed: {got:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    // ② /compact：gate 获取会话，摘要 call5 进入阻塞。
    in_tx.send(plain_msg("/compact")).await.unwrap();
    deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        while let Ok(o) = out_rx.try_recv() {
            got.push(o.content);
        }
        if calls.load(std::sync::atomic::Ordering::SeqCst) >= 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "summary call never started: calls={}, got={got:?}",
            calls.load(std::sync::atomic::Ordering::SeqCst)
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // 越过 fetch_add→await 的微窗口（s9 同款 50ms 惯例）。
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // ③ 忙时第三条同会话 → next_turn 队列（排队回执出站确认）。
    in_tx.send(plain_msg("queued question")).await.unwrap();
    deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        while let Ok(o) = out_rx.try_recv() {
            got.push(o.content);
        }
        if got.iter().any(|c| c.contains("排队")) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "queued receipt never arrived: {got:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // ④ 放行摘要 → compact 完成 → 维护尾巴排空 → 重注入 → 第三回合。
    release.notify_one();
    deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        while let Ok(o) = out_rx.try_recv() {
            got.push(o.content);
        }
        if got.iter().any(|c| c.contains("queued reply")) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "queued message never drained after compact tail: {got:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // compact 成功回执与排队消息的回复都在场。
    assert!(
        got.iter().any(|c| c.contains("已压缩")),
        "compact success receipt expected: {got:?}"
    );
    // 队列已清空（无滞留）。
    let (busy, queued) = agent_loop.get_session_busy_state("web:chat1");
    assert!(!busy && queued == 0, "session must be idle and drained");

    // 收口：stop 置 running=false（泵 park 在存活的 recv() 上，不 await）。
    agent_loop.stop();
    drop(runner);
}

// ---------- spill 归属解析（看板项目会话化 2026-12-01 批次 2） ----------

/// detached 轮 `log_session_key` 指向已物化会话 home → 巨型工具结果落
/// `home/spill/<消毒执行键>/`（溢出资产随会话收拢，拷走 home 即全量
/// 导出）；执行键目录名照旧（sanitize(session_key)），平面位不落文件
/// （归因命中即不回落）。
#[tokio::test]
async fn detached_spill_follows_log_session_key_home() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();
    // meta 侧车经单例落真实 home（本 crate 测试惯例）——pid 取时间戳
    // 纳秒防并行碰撞；树在测试 workspace 内物化，零共享态。
    let pid = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 900_000_000) as i64
        + 100_000_000;
    let key = format!("board:project:{pid}");
    let agent_id = crate::session_home::assign_session_home(ws.path(), &key)
        .expect("项目会话 home 应在测试 workspace 内物化");

    let provider = MockLlmProvider::new(vec![
        tc_resp(vec![s9_call("sp1", "s9big", "{}")]),
        resp("spill home flow done"),
    ]);
    let mut agent_loop = AgentLoop::new(Box::new(provider), test_config());
    agent_loop.register_tool("s9big".to_string(), Box::new(BigResultTool));
    agent_loop.set_workspace_root(ws.path().to_path_buf());

    let out = agent_loop
        .run_detached(
            "读大结果",
            DetachedOpts {
                log_session_key: Some(key.clone()),
                session_key_override: Some("board_dispatch/77".to_string()),
                ..DetachedOpts::default()
            },
        )
        .await
        .expect("detached 轮应成功");
    assert_eq!(out, "spill home flow done");

    // spill 落项目会话 home/spill/<board_dispatch_77>/。
    let home_spill_dir = ws
        .path()
        .join("agents")
        .join(&agent_id)
        .join("home")
        .join("spill")
        .join("board_dispatch_77");
    let entries: Vec<_> = std::fs::read_dir(&home_spill_dir)
        .expect("home/spill/<session>/ 目录应存在")
        .collect();
    assert!(
        !entries.is_empty(),
        "spill 文件应落归属会话 home/spill/ 下: {:?}",
        home_spill_dir
    );
}

/// 回落臂：log_session_key 指向未绑定键（无 home）→ loop 级平面位
/// （现行行为不变）；home/spill 不物化（读侧解析不铸 home）。
#[tokio::test]
async fn detached_spill_falls_back_to_flat_root_without_home() {
    let _logs = capture_logs();
    let ws = tempfile::tempdir().unwrap();

    let provider = MockLlmProvider::new(vec![
        tc_resp(vec![s9_call("sp2", "s9big", "{}")]),
        resp("spill flat flow done"),
    ]);
    let mut agent_loop = AgentLoop::new(Box::new(provider), test_config());
    agent_loop.register_tool("s9big".to_string(), Box::new(BigResultTool));
    agent_loop.set_workspace_root(ws.path().to_path_buf());
    let flat_root = ws.path().join("spill");
    agent_loop.set_spill_root(flat_root.clone());

    let out = agent_loop
        .run_detached(
            "读大结果",
            DetachedOpts {
                log_session_key: Some("board:project:999999999".to_string()),
                session_key_override: Some("board_dispatch/88".to_string()),
                ..DetachedOpts::default()
            },
        )
        .await
        .expect("detached 轮应成功");
    assert_eq!(out, "spill flat flow done");

    // 平面位照旧：<spill_root>/<消毒执行键>/。
    let session_dir = flat_root.join("board_dispatch_88");
    let entries: Vec<_> = std::fs::read_dir(&session_dir)
        .expect("平面位 spill 目录应存在")
        .collect();
    assert!(
        !entries.is_empty(),
        "无 home 时 spill 应回落平面位: {:?}",
        session_dir
    );
    // 归因键无 home → 不得在 agents/ 树下铸 home（读侧零副作用）。
    assert!(
        !ws.path().join("agents").exists(),
        "解析失败不得物化 home 树"
    );
}
