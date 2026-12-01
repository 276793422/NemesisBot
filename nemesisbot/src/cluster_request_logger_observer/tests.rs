use super::*;
use chrono::Local;
use nemesis_agent::request_logger::{DetailLevel, LoggingConfig};
use nemesis_agent::request_logger_observer::{
    ConversationEndData, ConversationEvent, ConversationStartData, EventData, EventType,
    LLMRequestEventData, LLMResponseEventData, ToolCallEventData,
};
use tempfile::TempDir;

// v3 批次 3（B6/B9）测试口径：本 crate 测试无 nemesis-agent 的进程级
// test_home 重定向（chat_log 单例 OnceLock 首访后 env 失效，且 meta 写入
// 会泄漏真实 home），因此全部走 `_no_session` 安全网臂——夹具键用
// `workflow:` 前缀（WorkflowNode = 不分配档，`get_or_create_session_home`
// 零 IO 零副作用确定性 None，只读安全）。Some 臂（会话 home/llm/ 路由 +
// 写位分配）在 nemesis-agent 的 request_logger_observer/tests.rs 有
// test_home 保护内的对应测试。

/// 确定性 None 键（workflow: 前缀 → 不分配档，永不铸 home）。
const FAKE_KEY: &str = "workflow:test-chat1";

fn test_config() -> LoggingConfig {
    LoggingConfig {
        enabled: true,
        detail_level: DetailLevel::Full,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    }
}

fn raw_test_config() -> LoggingConfig {
    LoggingConfig {
        enabled: true,
        detail_level: DetailLevel::Full,
        log_dir: "logs/llm".to_string(),
        save_raw: true,
    }
}

/// 安全网目录（test_config log_dir = logs/llm → `_no_session` 挂其下）。
fn safety_net_dir(tmp: &TempDir) -> std::path::PathBuf {
    tmp.path().join("logs").join("llm").join("_no_session")
}

fn session_dirs_in(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
        .map(|e| e.path())
        .collect()
}

fn make_start_event(trace: &str, content: &str) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::ConversationStart,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationStart(ConversationStartData {
            session_key: FAKE_KEY.to_string(),
            channel: "cluster".to_string(),
            chat_id: "chat1".to_string(),
            sender_id: "node-a".to_string(),
            content: content.to_string(),
        }),
    }
}

fn make_llm_request_event(trace: &str, round: usize) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::LLMRequest,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::LLMRequest(LLMRequestEventData {
            round,
            model: "gpt-4".to_string(),
            provider_name: "openai".to_string(),
            api_key: "sk-test".to_string(),
            api_base: "https://api.openai.com".to_string(),
            messages_count: 2,
            tools_count: 1,
            messages: vec![
                serde_json::json!({"role": "system", "content": "You are helpful"}),
                serde_json::json!({"role": "user", "content": "Hello from remote"}),
            ],
            tools: vec![serde_json::json!({"type": "function", "function": {"name": "calc"}})],
        }),
    }
}

fn make_llm_response_event(trace: &str, round: usize) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::LLMResponse,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::LLMResponse(LLMResponseEventData {
            round,
            duration_ms: 1200,
            content: "Hi there!".to_string(),
            tool_calls_count: 0,
            finish_reason: "stop".to_string(),
            tool_calls: vec![],
            prompt_tokens: 50,
            completion_tokens: 10,
            total_tokens: 60,
            cached_tokens: None,
            raw_request_body: None,
            raw_response_body: None,
        }),
    }
}

fn make_tool_call_event(trace: &str, round: usize, tool: &str, success: bool) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::ToolCall,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ToolCall(ToolCallEventData {
            tool_name: tool.to_string(),
            success,
            duration_ms: 80,
            error: if success {
                String::new()
            } else {
                "boom".to_string()
            },
            llm_round: round,
            arguments: String::new(),
            result: String::new(),
        }),
    }
}

fn make_end_event(trace: &str, rounds: usize) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::ConversationEnd,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationEnd(ConversationEndData {
            session_key: FAKE_KEY.to_string(),
            channel: "cluster".to_string(),
            chat_id: "chat1".to_string(),
            total_rounds: rounds,
            total_duration_ms: 2000,
            content: "Final cluster response.".to_string(),
            is_error: false,
        }),
    }
}

// ---------------------------------------------------------------------------
// B6 路由测试（None 臂 = `_no_session` 安全网；Some 臂归 nemesis-agent 测试）
// ---------------------------------------------------------------------------

#[test]
fn unresolvable_key_routes_to_safety_net_with_sanitized_tag() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    // workflow: 前缀 = 不分配档 → get_or_create_session_home 恒 None →
    // 安全网；目录名带会话键消毒段尾缀（来源一眼可辨）。
    observer.dispatch(&make_start_event("trace-1", "Hello"));

    let net = safety_net_dir(&tmp);
    assert!(net.exists(), "_no_session safety net should exist");

    let sessions = session_dirs_in(&net);
    assert_eq!(sessions.len(), 1, "exactly one session dir expected");
    let name = sessions[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(
        name.ends_with("_workflow_test-chat1"),
        "session name should end with sanitized session key, got: {name}"
    );
}

#[test]
fn summarizer_sender_tags_aux_in_safety_net() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    // 压缩杂务（sender=summarizer）即使落安全网也标 `_aux` 尾缀——
    // 与主 observer 同一规则（in_session_tag/no_session_tag 单一真相源）。
    observer.dispatch(&ConversationEvent {
        event_type: EventType::ConversationStart,
        trace_id: "trace-aux".to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationStart(ConversationStartData {
            session_key: FAKE_KEY.to_string(),
            channel: "cluster".to_string(),
            chat_id: "chat1".to_string(),
            sender_id: "summarizer".to_string(),
            content: "compressing".to_string(),
        }),
    });

    let sessions = session_dirs_in(&safety_net_dir(&tmp));
    assert_eq!(sessions.len(), 1);
    let name = sessions[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(
        name.ends_with("_aux"),
        "summarizer dir should be _aux: {name}"
    );
}

// ---------------------------------------------------------------------------
// Full lifecycle tests
// ---------------------------------------------------------------------------

#[test]
fn full_lifecycle_creates_all_expected_files() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    let trace = "trace-full";
    observer.dispatch(&make_start_event(trace, "Calculate 2+2"));
    assert_eq!(observer.active_count(), 1);

    observer.dispatch(&make_llm_request_event(trace, 1));
    observer.dispatch(&make_llm_response_event(trace, 1));
    observer.dispatch(&make_tool_call_event(trace, 1, "calc", true));
    observer.dispatch(&make_llm_request_event(trace, 2));
    observer.dispatch(&make_llm_response_event(trace, 2));
    observer.dispatch(&make_end_event(trace, 2));
    assert_eq!(observer.active_count(), 0);

    // 同一 trace 全程落同一个安全网会话目录，目录内应有日志文件。
    let sessions = session_dirs_in(&safety_net_dir(&tmp));
    assert_eq!(sessions.len(), 1);

    let files: Vec<_> = std::fs::read_dir(&sessions[0])
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(!files.is_empty(), "session dir should contain log files");
}

#[test]
fn raw_mode_writes_raw_envelope_and_response() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(raw_test_config(), tmp.path());

    let trace = "trace-raw";
    observer.dispatch(&make_start_event(trace, "Hello"));

    // Response with raw_response_body present
    observer.dispatch(&make_llm_request_event(trace, 1));
    observer.dispatch(&ConversationEvent {
        event_type: EventType::LLMResponse,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::LLMResponse(LLMResponseEventData {
            round: 1,
            duration_ms: 200,
            content: "Raw reply".to_string(),
            tool_calls_count: 0,
            finish_reason: "stop".to_string(),
            tool_calls: vec![],
            prompt_tokens: 5,
            completion_tokens: 5,
            total_tokens: 10,
            cached_tokens: Some(3),
            raw_request_body: None,
            raw_response_body: Some(r#"{"id":"resp_1","choices":[]} "#.to_string()),
        }),
    });

    observer.dispatch(&make_end_event(trace, 1));

    let sessions = session_dirs_in(&safety_net_dir(&tmp));
    assert_eq!(sessions.len(), 1);

    // In raw mode there should be request/response files
    let files: Vec<_> = std::fs::read_dir(&sessions[0])
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        files.iter().any(|f| f.contains("request")),
        "raw mode should write a request file, got: {:?}",
        files
    );
    assert!(
        files.iter().any(|f| f.contains("response")),
        "raw mode should write a response file, got: {:?}",
        files
    );
}

#[test]
fn disabled_config_creates_nothing() {
    let config = LoggingConfig {
        enabled: false,
        detail_level: DetailLevel::Full,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(config, tmp.path());

    observer.dispatch(&make_start_event("trace-disabled", "Hello"));

    let logs_dir = tmp.path().join("logs");
    assert!(!logs_dir.exists(), "disabled config should create no dirs");
    assert_eq!(observer.active_count(), 0);
}

#[test]
fn unknown_trace_events_are_ignored() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    // These reference a trace that was never started
    observer.dispatch(&make_llm_request_event("unknown-trace", 1));
    observer.dispatch(&make_llm_response_event("unknown-trace", 1));
    observer.dispatch(&make_tool_call_event("unknown-trace", 1, "tool", true));
    observer.dispatch(&make_end_event("unknown-trace", 1));

    assert_eq!(observer.active_count(), 0);

    let logs_dir = tmp.path().join("logs");
    assert!(!logs_dir.exists(), "no dirs created for unknown traces");
}

#[test]
fn two_concurrent_traces_get_separate_session_dirs() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    observer.dispatch(&make_start_event("trace-a", "Hello from A"));
    assert_eq!(observer.active_count(), 1);

    observer.dispatch(&make_start_event("trace-b", "Hello from B"));
    assert_eq!(observer.active_count(), 2);

    observer.dispatch(&make_end_event("trace-a", 1));
    observer.dispatch(&make_end_event("trace-b", 1));
    assert_eq!(observer.active_count(), 0);

    // 同键并发 trace 各自一个轮目录（trace 级隔离，不串写）。
    let sessions = session_dirs_in(&safety_net_dir(&tmp));
    assert_eq!(sessions.len(), 2, "each trace gets its own session dir");
}

// ---------------------------------------------------------------------------
// emit_conversation_start / emit_conversation_end helper tests
// (these verify the bug fix: cluster_agent.rs calls these helpers around
// run_with_trace/resume_execution because run_with_trace itself does not
// emit ConversationStart/ConversationEnd — without these helpers, the
// observer's `active` map never registers the trace_id and every
// subsequent LLM event is silently dropped)
// ---------------------------------------------------------------------------

#[test]
fn emit_conversation_start_makes_subsequent_llm_events_logged() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    // v3 批次 3：合成事件携带真实会话键（不再拼 channel:chat_id）——
    // 路由决策由该键驱动。
    observer.emit_conversation_start(
        "trace-helper",
        FAKE_KEY,
        "cluster",
        "task-helper",
        "node-A",
        "Hi",
    );

    // Without emit_conversation_start this would have been dropped.
    observer.dispatch(&make_llm_request_event("trace-helper", 1));
    observer.dispatch(&make_llm_response_event("trace-helper", 1));

    assert_eq!(
        observer.active_count(),
        1,
        "trace should be active after start"
    );

    observer.emit_conversation_end(
        "trace-helper",
        FAKE_KEY,
        "cluster",
        "task-helper",
        1,
        "Reply",
        false,
    );
    assert_eq!(
        observer.active_count(),
        0,
        "trace should be cleared after end"
    );

    // Verify a session directory was created in the safety net.
    let sessions = session_dirs_in(&safety_net_dir(&tmp));
    assert_eq!(sessions.len(), 1, "one session dir expected");
}

#[test]
fn llm_events_without_prior_start_are_dropped() {
    // Regression test for the original bug: if emit_conversation_start is
    // not called, LLM events must NOT be logged (because there's no trace
    // entry in the `active` map). This documents the contract — if a future
    // refactor accidentally regresses the cluster_agent.rs call sites,
    // this test plus emit_conversation_start_makes_subsequent_llm_events_logged
    // together pinpoint the cause.
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    // No emit_conversation_start call.
    observer.dispatch(&make_llm_request_event("trace-no-start", 1));
    observer.dispatch(&make_llm_response_event("trace-no-start", 1));

    assert_eq!(observer.active_count(), 0);

    let logs_dir = tmp.path().join("logs");
    assert!(
        !logs_dir.exists(),
        "without ConversationStart, nothing is written"
    );
}

// =========================================================================
// 补测（quality-hardening goal 冲刺）：Observer trait 接线
// （name + on_event 转发）、LLMResponse tool_calls 三种 JSON 形态映射
//（顶层 id/name/arguments、嵌套 function.name/arguments、无名条目跳过）、
// 失败工具调用（success=false → "Failed" + error 透传）。
// =========================================================================

/// 读 session 目录下所有文件内容拼成一个大字符串（内容级断言用）。
fn dump_session_files(dir: &std::path::Path) -> String {
    let mut out = String::new();
    for entry in std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()) {
        let p = entry.path();
        if p.is_dir() {
            for f in std::fs::read_dir(&p).unwrap().filter_map(|e| e.ok()) {
                out.push_str(&std::fs::read_to_string(f.path()).unwrap_or_default());
                out.push('\n');
            }
        } else {
            out.push_str(&std::fs::read_to_string(&p).unwrap_or_default());
            out.push('\n');
        }
    }
    out
}

#[tokio::test]
async fn observer_trait_name_and_on_event_dispatch_converted_events() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    use nemesis_observer::Observer;
    assert_eq!(Observer::name(&observer), "cluster_request_logger");

    // nemesis_observer 原生事件 → convert_event → dispatch 全链。
    let ev = nemesis_observer::ConversationEvent {
        event_type: nemesis_observer::EventType::ConversationStart,
        trace_id: "trace-obs".to_string(),
        timestamp: Local::now(),
        data: nemesis_observer::EventData::ConversationStart(
            nemesis_observer::ConversationStartData {
                session_key: FAKE_KEY.to_string(),
                channel: "rpc".to_string(),
                chat_id: "c".to_string(),
                sender_id: "u".to_string(),
                content: "hello via trait".to_string(),
            },
        ),
    };
    observer.on_event(ev).await;
    assert_eq!(observer.active_count(), 1, "start must register the trace");
    assert!(
        safety_net_dir(&tmp).exists(),
        "on_event must land files like dispatch does"
    );
}

#[test]
fn llm_response_tool_calls_mapping_variants() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    let trace = "trace-map";
    observer.dispatch(&make_start_event(trace, "call tools"));

    let mut ev = make_llm_response_event(trace, 1);
    if let EventData::LLMResponse(ref mut d) = ev.data {
        d.tool_calls_count = 2; // 实际有效映射 2 条（无名条目被跳过）
        d.tool_calls = vec![
            // 顶层形态：id/name/arguments 平铺。
            serde_json::json!({"id": "call-1", "name": "read_file", "arguments": "{\"path\":\"/a\"}"}),
            // 嵌套形态：function.name / function.arguments（OpenAI 兼容）。
            serde_json::json!({"id": "call-2", "function": {"name": "exec", "arguments": "{\"command\":\"ls\"}"}}),
            // 无名条目：name 抠不出 → 跳过（不产出半截 detail）。
            serde_json::json!({"id": "call-3"}),
        ];
    }
    observer.dispatch(&ev);
    observer.dispatch(&make_end_event(trace, 1));
    assert_eq!(observer.active_count(), 0);

    let sessions = session_dirs_in(&safety_net_dir(&tmp));
    assert_eq!(sessions.len(), 1);
    let dump = dump_session_files(&sessions[0]);
    assert!(dump.contains("read_file"), "top-level name mapped: {dump}");
    assert!(dump.contains("/a"), "top-level arguments mapped");
    assert!(dump.contains("exec"), "nested function.name mapped");
    assert!(dump.contains("ls"), "nested function.arguments mapped");
    assert!(dump.contains("call-1"), "id mapped");
}

#[test]
fn failed_tool_call_logs_failed_status_and_error_text() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    let trace = "trace-fail";
    observer.dispatch(&make_start_event(trace, "doomed"));
    observer.dispatch(&make_tool_call_event(trace, 1, "exec", false));
    observer.dispatch(&make_end_event(trace, 1));

    let sessions = session_dirs_in(&safety_net_dir(&tmp));
    assert_eq!(sessions.len(), 1);
    let dump = dump_session_files(&sessions[0]);
    assert!(
        dump.contains("Failed"),
        "success=false → Failed status: {dump}"
    );
    assert!(dump.contains("boom"), "error text must be carried through");
}

// ===========================================================================
// 任务臂回归锁（2026-11-28 cluster-uat 根修）：worker 腿 per-task
// cluster_logs 是看板档案回传的功能数据源（outbox 入队按
// `logs/cluster_logs/{device}/…_{task}` 扫）——B9 曾把本臂当调试报文
// 停写改道会话 home/llm/，T32/T-XFER 六连败实证档案管线全链死。
// 三锁：① 上下文在场 → per-task 设备目录 + 任务尾缀目录；
// ② start 后 clear → 后续无上下文事件走会话臂（讨论轮隔离，不得继承
// 任务设备目录）；③ 任务轮全事件落同一目录（outbox 可整目录搬运）。
// ===========================================================================

#[test]
fn task_context_routes_to_per_task_cluster_logs_dir() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    observer.set_task_context("task-xfer-1".to_string(), "node-a".to_string());
    observer.dispatch(&make_start_event("trace-task", "do work"));
    observer.clear_task_context();

    let device = tmp.path().join("logs").join("cluster_logs").join("node-a");
    assert!(
        device.is_dir(),
        "task arm must create device dir: {:?}",
        device
    );
    let sessions = session_dirs_in(&device);
    assert_eq!(sessions.len(), 1, "exactly one per-task dir expected");
    let name = sessions[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(
        name.ends_with("_task-xfer-1"),
        "dir name must carry task id suffix, got: {name}"
    );
    // 目录非空（功能数据源：outbox 搬运的是文件不是空壳）。
    let files: Vec<_> = std::fs::read_dir(&sessions[0])
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert!(
        !files.is_empty(),
        "per-task dir must contain log files, got: {:?}",
        files
    );
    // 任务轮不得写会话臂安全网。
    assert!(
        !safety_net_dir(&tmp).exists(),
        "task arm must not touch the session-arm safety net"
    );
}

#[test]
fn cleared_context_returns_to_session_arm_no_task_dir_inheritance() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    // 一次完整任务臂轮 + 紧括号 clear（与 cluster_agent.rs 调用契约同形）。
    observer.set_task_context("task-leak-guard".to_string(), "node-b".to_string());
    observer.dispatch(&make_start_event("trace-t1", "task work"));
    observer.dispatch(&make_end_event("trace-t1", 1));
    observer.clear_task_context();

    // 清除后的无上下文事件（讨论轮形态）必须走会话臂，不得继承任务设备
    // 目录——讨论报文混进任务档案是数据污染。
    observer.dispatch(&make_start_event("trace-d1", "discussion"));
    observer.dispatch(&make_end_event("trace-d1", 1));

    let device = tmp.path().join("logs").join("cluster_logs").join("node-b");
    let task_dirs = session_dirs_in(&device);
    assert_eq!(
        task_dirs.len(),
        1,
        "clear 后讨论轮不得在任务设备目录下新增条目"
    );
    assert!(
        task_dirs[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("_task-leak-guard"),
        "唯一条目必须是任务目录本身"
    );
    let sessions = session_dirs_in(&safety_net_dir(&tmp));
    assert_eq!(
        sessions.len(),
        1,
        "讨论轮落会话臂安全网（FAKE_KEY 不分配档）"
    );
}

#[test]
fn task_arm_all_events_land_in_same_per_task_dir() {
    let tmp = TempDir::new().unwrap();
    let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());

    observer.set_task_context("task-xfer-2".to_string(), "node-c".to_string());
    observer.dispatch(&make_start_event("trace-t2", "multi round"));
    observer.dispatch(&make_llm_request_event("trace-t2", 1));
    observer.dispatch(&make_llm_response_event("trace-t2", 1));
    observer.dispatch(&make_tool_call_event("trace-t2", 1, "exec", true));
    observer.dispatch(&make_end_event("trace-t2", 1));
    observer.clear_task_context();

    let device = tmp.path().join("logs").join("cluster_logs").join("node-c");
    let sessions = session_dirs_in(&device);
    assert_eq!(sessions.len(), 1, "全事件必须落同一任务目录");
    let dump = dump_session_files(&sessions[0]);
    assert!(dump.contains("multi round"), "start content recorded");
    assert!(dump.contains("exec"), "tool call recorded");
    assert!(
        dump.contains("Final cluster response."),
        "final response recorded"
    );
}

// 注：handle_conversation_start 的 create_session Err 分支不可达 ——
// RequestLogger::create_session 对所有内部失败都「Silent failure」返回
// Ok()，Err 只可能来自未来新增的失败模式。结构性豁免，见批次报告。

// ===========================================================================
// wave_r9（补测批零头组）：hostile log 根静默降级 +
// Err 臂不可达性存档。
//
// 结构性发现：RequestLogger::create_session（nemesis-agent request_logger.rs）
// 对每一条 fs 失败都是 warn! + Ok()（源码注释原文即 "Silent
// failure"）——因此 observer handle_conversation_start 里
// `if let Err(e) = logger.create_session()` 的 Err 分支是
// 【不可达的死防御代码】：没有任何 fs 失败能从 create_session 冒出 Err 来。
//
// 本测试钉住真正可达的行为契约——安全网目录父级被普通文件占位时：
//   不 panic；对话仍进 active 册（create_session 返回 Ok）；0→1→0 清账；
//   hostile 文件原样保留；不会出现任何会话目录。
// ===========================================================================

mod wave_r9 {
    use super::*;

    #[test]
    fn hostile_log_root_file_degrades_silently_and_bookkeeping_cleans_up() {
        let tmp = TempDir::new().unwrap();
        // 安全网 base = logs/llm/_no_session；把父级 logs/llm 换成普通文件
        // → mkdir_all 必败（结构性静默）。
        let llm_dir = tmp.path().join("logs").join("llm");
        std::fs::create_dir_all(llm_dir.parent().unwrap()).unwrap();
        std::fs::write(&llm_dir, "普通文件占据日志根目录位").unwrap();

        let observer = ClusterRequestLoggerObserver::new(test_config(), tmp.path());
        assert_eq!(observer.active_count(), 0);

        observer.dispatch(&make_start_event("trace-h1", "hello from remote peer"));
        assert_eq!(
            observer.active_count(),
            1,
            "create_session 对 mkdir 失败结构性返回 Ok → 对话照常入册（Err 臂由此不可达）"
        );

        // 中途 LLM 事件同样静默降级、绝不 panic。
        observer.dispatch(&make_llm_request_event("trace-h1", 1));

        observer.dispatch(&make_end_event("trace-h1", 1));
        assert_eq!(observer.active_count(), 0, "结束事件照常清账");

        // hostile 占位文件原样保留，且 logs 下不出现任何别的东西
        //（会话目录根本建不出来——父级是文件）。
        assert!(llm_dir.is_file());
        let entries: Vec<_> = std::fs::read_dir(tmp.path().join("logs"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            entries.len(),
            1,
            "logs 下只应有那一个占位文件，实际: {entries:?}"
        );
    }
}
