use super::*;
use nemesis_agent::instance::AgentInstance;
use nemesis_agent::r#loop::{AgentLoop, LlmMessage, LlmProvider, LlmResponse};
use nemesis_agent::session::SessionStore;
use nemesis_agent::types::{AgentConfig, AgentEvent, ConversationTurn, ToolCallInfo};
use nemesis_cluster::cluster_task::{ClusterTask, TaskSource, TaskStatus};

// -- is_async_done -------------------------------------------------------
//
// Detection now keys off the `__CLUSTER_ASYNC__` marker in tool messages
// rather than the user-facing wording, so the message template can change
// freely without breaking multi-hop chain call detection.

#[test]
fn test_is_async_done_true() {
    let convo = vec![
        make_turn("user", "请帮我联系 Alex", vec![]),
        make_turn(
            "assistant",
            "",
            vec![ToolCallInfo {
                id: "tc_1".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }],
        ),
        make_turn(
            "tool",
            "Request accepted by node-X. Task ID: auto-abc | __CLUSTER_ASYNC__{\"task_id\":\"auto-abc\",\"target\":\"node-X\"}",
            vec![],
        ),
    ];
    assert!(is_async_done(&convo));
}

#[test]
fn test_is_async_done_false_normal_done() {
    let convo = vec![
        make_turn("user", "你好", vec![]),
        make_turn("assistant", "你好呀", vec![]),
        make_turn("tool", "some regular tool output with no marker", vec![]),
    ];
    assert!(!is_async_done(&convo));
}

#[test]
fn test_is_async_done_empty() {
    let convo: Vec<ConversationTurn> = vec![];
    assert!(!is_async_done(&convo));
}

// -- extract_async_info --------------------------------------------------

fn make_turn(role: &str, content: &str, tool_calls: Vec<ToolCallInfo>) -> ConversationTurn {
    ConversationTurn {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls,
        tool_call_id: None,
        timestamp: "2026-06-04T00:00:00Z".to_string(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

#[test]
fn test_extract_async_info_json_marker() {
    let tool_call = ToolCallInfo {
        id: "tc_456".to_string(),
        name: "cluster_rpc".to_string(),
        arguments: "{}".to_string(),
    };
    let conversation = vec![
        make_turn("user", "hello", vec![]),
        make_turn("assistant", "calling tool", vec![tool_call]),
        make_turn(
            "tool",
            "__CLUSTER_ASYNC__{\"task_id\":\"child-123\"}",
            vec![],
        ),
    ];
    let result = extract_async_info(&conversation);
    assert_eq!(
        result,
        Some(("child-123".to_string(), "tc_456".to_string()))
    );
}

#[test]
fn test_extract_async_info_text_fallback() {
    let tool_call = ToolCallInfo {
        id: "tc_789".to_string(),
        name: "cluster_rpc".to_string(),
        arguments: "{}".to_string(),
    };
    let conversation = vec![
        make_turn("user", "hello", vec![]),
        make_turn("assistant", "calling tool", vec![tool_call]),
        make_turn("tool", "Request accepted. Task ID: child-xyz", vec![]),
    ];
    let result = extract_async_info(&conversation);
    assert_eq!(
        result,
        Some(("child-xyz".to_string(), "tc_789".to_string()))
    );
}

#[test]
fn test_extract_async_info_none() {
    let conversation = vec![
        make_turn("user", "hello", vec![]),
        make_turn("assistant", "no tools called", vec![]),
    ];
    assert!(extract_async_info(&conversation).is_none());
}

#[test]
fn test_extract_async_info_no_tool_call_id() {
    let conversation = vec![
        make_turn("user", "hello", vec![]),
        make_turn(
            "tool",
            "__CLUSTER_ASYNC__{\"task_id\":\"child-456\"}",
            vec![],
        ),
    ];
    assert!(extract_async_info(&conversation).is_none());
}

// -- extract_final_message -----------------------------------------------

#[test]
fn test_extract_final_message() {
    let events = vec![
        AgentEvent::Message("intermediate".to_string()),
        AgentEvent::ToolCall(vec![]),
        AgentEvent::Message("more work".to_string()),
        AgentEvent::Done("final answer".to_string()),
    ];
    assert_eq!(extract_final_message(&events), "final answer");
}

#[test]
fn test_extract_final_message_no_done() {
    let events = vec![
        AgentEvent::Message("thinking".to_string()),
        AgentEvent::Error("something broke".to_string()),
    ];
    assert_eq!(extract_final_message(&events), "");
}

#[test]
fn test_extract_final_message_returns_last_done() {
    let events = vec![
        AgentEvent::Done("first done".to_string()),
        AgentEvent::Done("last done".to_string()),
    ];
    assert_eq!(extract_final_message(&events), "last done");
}

// -- build_context -------------------------------------------------------

fn make_build_context_task(task_id: &str) -> ClusterTask {
    ClusterTask {
        task_id: task_id.to_string(),
        source: TaskSource {
            node_id: "node-b".to_string(),
            rpc_address: "192.168.1.10:9000".to_string(),
            session_key: "sess-abc".to_string(),
        },
        status: TaskStatus::Pending,
        content: "hello".to_string(),
        conversation: None,
        waiting_for_task_id: None,
        waiting_tool_call_id: None,
        callback_result: None,
        required_profession: None,
        async_usage_stash: None,
        mandate: None,
        dispatch_generation: None,
        board_unattended: None,
        created_at: chrono::Local::now().to_rfc3339(),
    }
}

#[test]
fn test_build_context() {
    let agent_loop = make_loop_without_session_store();
    let task = make_build_context_task("task-001");
    let ctx = build_context(&agent_loop, &task);
    assert_eq!(ctx.channel, "cluster");
    // chat_id 现在等于 session_key（稳定），不再拼 task_id
    assert_eq!(ctx.chat_id, "sess-abc");
    assert_eq!(ctx.user, "node-b");
    assert_eq!(ctx.session_key, "sess-abc");
    assert!(ctx.correlation_id.is_none());
    // loop 未设 workspace root → 非档案任务语义，无路径基准。
    assert!(ctx.tool_path_base.is_none());
}

// -- F-：档案管线任务的工具路径基准 ----------------------------------

#[test]
fn test_build_context_sets_tool_path_base_for_archive_task() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_path_buf();
    let agent_loop = make_loop_without_session_store();
    agent_loop.set_workspace_root(ws.clone());

    // 档案任务：工作副本带基线 sidecar → 基准=工作副本目录。
    let exec_dir = nemesis_cluster::exec_workspace::exec_dir_for(&ws, "task-arch-1");
    std::fs::create_dir_all(&exec_dir).unwrap();
    std::fs::write(
        exec_dir.join(nemesis_cluster::exec_workspace::BASELINE_SIDECAR_NAME),
        "{}",
    )
    .unwrap();
    let ctx = build_context(&agent_loop, &make_build_context_task("task-arch-1"));
    assert_eq!(ctx.tool_path_base, Some(exec_dir));

    // 非档案任务：无 sidecar → 不注入（普通会话语零变化）。
    let ctx_plain = build_context(&agent_loop, &make_build_context_task("task-plain-1"));
    assert!(ctx_plain.tool_path_base.is_none());
}

// -- restore_session_history / persist_session_history -------------------

/// Minimal mock LLM provider so we can construct an AgentLoop without spinning
/// up the real provider stack. None of these tests actually call the LLM —
/// they only exercise the SessionStore glue in helpers.
struct NullLlmProvider;

#[async_trait::async_trait]
impl LlmProvider for NullLlmProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "null".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// Build an AgentLoop with an in-memory SessionStore for testing.
fn make_loop_with_session_store() -> (AgentLoop, std::sync::Arc<SessionStore>) {
    let mut agent_loop = AgentLoop::new(
        Box::new(NullLlmProvider),
        AgentConfig {
            model: "test-model".to_string(),
            system_prompt: Some("test".to_string()),
            system_prompt_split: None,
            max_turns: 1,
            tools: vec![],
            ..Default::default()
        },
    );
    let store = std::sync::Arc::new(SessionStore::new_in_memory());
    agent_loop.set_session_store(store.clone());
    (agent_loop, store)
}

fn make_test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("test".to_string()),
        system_prompt_split: None,
        max_turns: 1,
        tools: vec![],
        ..Default::default()
    }
}

// -- degrade paths: missing SessionStore + save failure -------------------

/// Build an AgentLoop WITHOUT a SessionStore attached. Mirrors the production
/// path when `build_cluster_agent_loop` couldn't create the storage directory
/// (rare, but the code must degrade gracefully).
fn make_loop_without_session_store() -> AgentLoop {
    AgentLoop::new(
        Box::new(NullLlmProvider),
        AgentConfig {
            model: "test-model".to_string(),
            system_prompt: Some("test".to_string()),
            system_prompt_split: None,
            max_turns: 1,
            tools: vec![],
            ..Default::default()
        },
    )
}

#[test]
fn test_restore_silent_when_no_session_store_attached() {
    // session_store() == None path: restore_session_history must return 0
    // and not panic. Same for persist_session_history (covered by next test).
    let agent_loop = make_loop_without_session_store();
    let instance = AgentInstance::new(make_test_config());

    let restored = restore_session_history(&agent_loop, &instance, "any-key");
    assert_eq!(restored, 0);
    assert_eq!(instance.get_history().len(), 1); // system prompt only
}

#[test]
fn test_persist_silent_when_no_session_store_attached() {
    let agent_loop = make_loop_without_session_store();
    let instance = AgentInstance::new(make_test_config());

    // Must not panic; must not modify the instance.
    persist_session_history(&agent_loop, &instance, "any-key");
    assert_eq!(instance.get_history().len(), 1);
}

#[test]
fn test_persist_save_failure_does_not_panic() {
    // Construct a disk-backed SessionStore, then trigger save() failure by
    // pointing its storage dir at a pre-created FILE (tmp write necessarily
    // errors; persist_session_history catches the Err and logs a warning
    // instead of propagating).
    // SAN-05 后 ".." 会被消毒成 "__" 正常落盘，不再能充当失败注入。
    let tmp = tempfile::tempdir().unwrap();
    let blocker = tmp.path().join("blocker");
    std::fs::write(&blocker, b"file").unwrap();
    let store = std::sync::Arc::new(SessionStore::new_with_storage(&blocker));
    let mut agent_loop = AgentLoop::new(Box::new(NullLlmProvider), make_test_config());
    agent_loop.set_session_store(store.clone());

    let instance = AgentInstance::new(make_test_config());

    // Direct save fails (unwritable storage dir); verify the precondition holds.
    store.get_or_create("..");
    assert!(store.save("..").is_err());

    // persist_session_history with the failing store must swallow the error.
    persist_session_history(&agent_loop, &instance, "..");

    // Instance history is untouched (persist reads instance.get_history() to
    // write the store, but does not mutate the instance itself).
    assert_eq!(instance.get_history().len(), 1);
}

#[test]
fn test_restore_session_history_empty_store_returns_zero() {
    let (agent_loop, _store) = make_loop_with_session_store();
    let instance = AgentInstance::new(make_test_config());

    let restored = restore_session_history(&agent_loop, &instance, "nonexistent-key");
    assert_eq!(restored, 0);
    // Fresh instance has 1 system message (from config); restore adds nothing.
    assert_eq!(instance.get_history().len(), 1);
    assert_eq!(instance.get_history()[0].role, "system");
}

#[test]
fn test_persist_then_restore_roundtrip() {
    let (agent_loop, store) = make_loop_with_session_store();
    let instance = AgentInstance::new(make_test_config());
    instance.add_user_message("hello");
    instance.add_assistant_message("world", Vec::new(), None);
    // instance history = [system, user, assistant].

    // Post-refactor: persist writes the instance's FULL history (not just a
    // user/assistant pair), so the store stays coherent with covers_up_to.
    persist_session_history(&agent_loop, &instance, "sess-1");

    let msgs = store.get_history("sess-1");
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0].role, "system");
    assert_eq!(msgs[1].role, "user");
    assert_eq!(msgs[1].content, "hello");
    assert_eq!(msgs[2].role, "assistant");
    assert_eq!(msgs[2].content, "world");

    // A fresh instance restores the same full history.
    let instance2 = AgentInstance::new(make_test_config());
    let restored = restore_session_history(&agent_loop, &instance2, "sess-1");
    assert_eq!(restored, 3);
    let history = instance2.get_history();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].role, "system");
    assert_eq!(history[1].content, "hello");
    assert_eq!(history[2].content, "world");
}

#[test]
fn test_different_session_keys_isolated() {
    let (agent_loop, store) = make_loop_with_session_store();

    let instance_a = AgentInstance::new(make_test_config());
    instance_a.add_user_message("hello-A");
    instance_a.add_assistant_message("world-A", Vec::new(), None);
    persist_session_history(&agent_loop, &instance_a, "sess-A");

    let instance_b = AgentInstance::new(make_test_config());
    instance_b.add_user_message("hello-B");
    instance_b.add_assistant_message("world-B", Vec::new(), None);
    persist_session_history(&agent_loop, &instance_b, "sess-B");

    // Each session key holds its own full history ([system, user, assistant]).
    assert_eq!(store.get_history("sess-A").len(), 3);
    assert_eq!(store.get_history("sess-B").len(), 3);

    // Restoring A must give A's messages, not B's.
    let instance_a2 = AgentInstance::new(make_test_config());
    let restored = restore_session_history(&agent_loop, &instance_a2, "sess-A");
    assert_eq!(restored, 3);
    let history = instance_a2.get_history();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].role, "system");
    assert_eq!(history[1].content, "hello-A");
    assert_eq!(history[2].content, "world-A");
}

#[test]
fn test_persist_grows_history_across_turns() {
    // Real cluster flow: each peer_chat restores the persisted history,
    // extends it with the new turn, and re-persists. Growth comes from
    // restore+extend (persist is a wholesale replace with the instance's full
    // history — it does not append on its own).
    let (agent_loop, store) = make_loop_with_session_store();

    // Turn 1.
    let inst1 = AgentInstance::new(make_test_config());
    inst1.add_user_message("msg-1");
    inst1.add_assistant_message("resp-1", Vec::new(), None);
    persist_session_history(&agent_loop, &inst1, "sess-multi");
    assert_eq!(store.get_history("sess-multi").len(), 3); // [sys, msg-1, resp-1]

    // Turn 2: restore, extend, persist.
    let inst2 = AgentInstance::new(make_test_config());
    restore_session_history(&agent_loop, &inst2, "sess-multi");
    inst2.add_user_message("msg-2");
    inst2.add_assistant_message("resp-2", Vec::new(), None);
    persist_session_history(&agent_loop, &inst2, "sess-multi");

    let msgs = store.get_history("sess-multi");
    assert_eq!(msgs.len(), 5); // [sys, msg-1, resp-1, msg-2, resp-2]
    assert_eq!(msgs[1].content, "msg-1");
    assert_eq!(msgs[2].content, "resp-1");
    assert_eq!(msgs[3].content, "msg-2");
    assert_eq!(msgs[4].content, "resp-2");
}

// =========================================================================
// 补测（quality-hardening goal 冲刺）：cluster_agent_loop 端到端。
//
// 直构 AgentLoop（脚本化 provider + 可注册的假 cluster_rpc 工具）+ 内存
// ClusterTaskList/ClusterWorkQueue + broadcast shutdown，覆盖主循环 select、
// execute_new_task（普通完成 / 异步挂起 / 标记不可解析→失败）、resume_task
// （回调后续行完成 / 二次异步）、handle_task_error、任务缺失跳过。
// rpc_client=None → send_task_callback 走无客户端跳过路径（无网络）。
// =========================================================================

mod loop_e2e {
    use super::*;
    use nemesis_agent::r#loop::{LlmMessage, LlmProvider, LlmResponse, Tool};
    use nemesis_agent::types::ChatOptions;
    use nemesis_agent::types::ToolDefinition;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 可脚本化 provider：第 1 次调用返回 cluster_rpc tool_call（若有），
    /// 之后返回固定 Done 文本。call_count 供断言。
    struct ScriptedProvider {
        first_tool_call: Option<ToolCallInfo>,
        final_text: String,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl LlmProvider for ScriptedProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<ChatOptions>,
            _tools: Vec<ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 && self.first_tool_call.is_some() {
                return Ok(LlmResponse {
                    finish_reason: None,
                    escalated_to: None,
                    content: String::new(),
                    tool_calls: vec![self.first_tool_call.clone().unwrap()],
                    finished: false,
                    reasoning_content: None,
                    usage: None,
                    raw_request_body: None,
                    raw_response_body: None,
                });
            }
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: self.final_text.clone(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    /// 假 cluster_rpc 工具：返回预设结果文本（用于制造 __CLUSTER_ASYNC__
    /// 标记的 tool 结果，无需真集群）。
    struct FakeClusterRpc {
        result: String,
    }

    #[async_trait::async_trait]
    impl Tool for FakeClusterRpc {
        async fn execute(
            &self,
            _args: &str,
            _context: &nemesis_agent::context::RequestContext,
        ) -> Result<String, String> {
            Ok(self.result.clone())
        }
    }

    fn base_config() -> AgentConfig {
        AgentConfig {
            model: "test-model".to_string(),
            system_prompt: Some("cluster test".to_string()),
            system_prompt_split: None,
            max_turns: 4,
            tools: vec!["cluster_rpc".to_string()],
            ..Default::default()
        }
    }

    fn make_task(task_id: &str) -> ClusterTask {
        ClusterTask {
            task_id: task_id.to_string(),
            source: TaskSource {
                node_id: "node-b".to_string(),
                rpc_address: "127.0.0.1:9".to_string(),
                session_key: format!("sess-{task_id}"),
            },
            status: TaskStatus::Pending,
            content: "please do the thing".to_string(),
            conversation: None,
            waiting_for_task_id: None,
            waiting_tool_call_id: None,
            callback_result: None,
            required_profession: None,
            async_usage_stash: None,
            mandate: None,
            dispatch_generation: None,
            board_unattended: None,
            created_at: chrono::Local::now().to_rfc3339(),
        }
    }

    /// 起一套 loop 基建（queue/task_list/shutdown + spawn 的 agent loop）。
    struct LoopRig {
        task_list: Arc<ClusterTaskList>,
        work_queue: Arc<ClusterWorkQueue>,
        shutdown_tx: tokio::sync::broadcast::Sender<()>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl LoopRig {
        async fn stop(self) {
            let _ = self.shutdown_tx.send(());
            let _ = self.handle.await;
        }
    }

    fn spawn_rig(
        agent_loop: AgentLoop,
        config: AgentConfig,
        data_dir: &std::path::Path,
    ) -> LoopRig {
        let task_list = Arc::new(ClusterTaskList::new(data_dir));
        let work_queue = Arc::new(ClusterWorkQueue::new(8));
        let (shutdown_tx, shutdown_rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(cluster_agent_loop(
            Arc::new(agent_loop),
            config,
            work_queue.clone(),
            task_list.clone(),
            None, // rpc_client=None：send_task_callback 走无客户端跳过
            None, // 无 observer
            None, // 无 result_persister（收口语义走专属用例）
            None, // 无讨论通道（专属用例自行传入）
            "test-node".to_string(),
            None, // 无回帖失败注记（B.3 失败可见专属用例自行传入）
            shutdown_rx,
        ));
        LoopRig {
            task_list,
            work_queue,
            shutdown_tx,
            handle,
        }
    }

    /// 带录制 persister 的 rig（收口回归用）。
    fn spawn_rig_with_persister(
        agent_loop: AgentLoop,
        config: AgentConfig,
        data_dir: &std::path::Path,
        persister: Arc<dyn TaskResultPersister>,
    ) -> LoopRig {
        let task_list = Arc::new(ClusterTaskList::new(data_dir));
        let work_queue = Arc::new(ClusterWorkQueue::new(8));
        let (shutdown_tx, shutdown_rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(cluster_agent_loop(
            Arc::new(agent_loop),
            config,
            work_queue.clone(),
            task_list.clone(),
            None,
            None,
            Some(persister),
            None, // 无讨论通道（专属用例自行传入）
            "test-node".to_string(),
            None, // 无回帖失败注记（B.3 失败可见专属用例自行传入）
            shutdown_rx,
        ));
        LoopRig {
            task_list,
            work_queue,
            shutdown_tx,
            handle,
        }
    }

    async fn wait_until(deadline_ms: u64, f: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(deadline_ms);
        while !f() {
            assert!(
                std::time::Instant::now() < deadline,
                "condition not met within {deadline_ms}ms"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn new_task_runs_to_completion_and_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider {
            first_tool_call: None,
            final_text: "final-answer".to_string(),
            calls: AtomicUsize::new(0),
        };
        let agent_loop = AgentLoop::new(Box::new(provider), base_config());
        let rig = spawn_rig(agent_loop, base_config(), tmp.path());

        rig.task_list.create_task(make_task("t1"));
        rig.work_queue.submit("t1".to_string()).unwrap();

        // complete_task 会把任务从列表移除 → 等「出现过 Running 后被移除」。
        wait_until(10_000, || {
            matches!(
                rig.task_list.get_task("t1").map(|t| t.status),
                Some(TaskStatus::Running)
            ) || rig.task_list.get_task("t1").is_none()
        })
        .await;
        wait_until(10_000, || rig.task_list.get_task("t1").is_none()).await;

        rig.stop().await;
    }

    #[tokio::test]
    async fn async_task_round_trip_suspends_then_resumes_to_complete() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc_async".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: "resumed-final".to_string(),
            calls: AtomicUsize::new(0),
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), base_config());
        agent_loop.register_tool(
            "cluster_rpc".to_string(),
            Box::new(FakeClusterRpc {
                result: "__CLUSTER_ASYNC__{\"task_id\":\"child-1\"}".to_string(),
            }),
        );
        let rig = spawn_rig(agent_loop, base_config(), tmp.path());

        rig.task_list.create_task(make_task("t2"));
        rig.work_queue.submit("t2".to_string()).unwrap();

        // execute_new_task 检出 __CLUSTER_ASYNC__ → save_async_state → WaitingRemote。
        wait_until(10_000, || {
            matches!(
                rig.task_list.get_task("t2").map(|t| t.status),
                Some(TaskStatus::WaitingRemote)
            )
        })
        .await;
        let saved = rig.task_list.get_task("t2").unwrap();
        assert_eq!(saved.waiting_for_task_id.as_deref(), Some("child-1"));
        assert_eq!(saved.waiting_tool_call_id.as_deref(), Some("tc_async"));
        assert!(saved.conversation.is_some(), "conversation 快照必须已保存");

        // 模拟远端回调：inject_callback → Pending → 重新入队 → resume 路径。
        rig.task_list
            .inject_callback("t2", "remote-node answer")
            .expect("inject_callback should succeed");
        rig.work_queue.submit("t2".to_string()).unwrap();

        // resume_execution 后不再 async → complete（任务被移除）。
        wait_until(10_000, || rig.task_list.get_task("t2").is_none()).await;

        rig.stop().await;
    }

    #[tokio::test]
    async fn resumed_task_going_async_again_saves_new_waiting_state() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc_hop1".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: "should-not-matter".to_string(),
            calls: AtomicUsize::new(0),
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), base_config());
        agent_loop.register_tool(
            "cluster_rpc".to_string(),
            Box::new(FakeClusterRpc {
                result: "__CLUSTER_ASYNC__{\"task_id\":\"child-2\"}".to_string(),
            }),
        );
        let rig = spawn_rig(agent_loop, base_config(), tmp.path());

        rig.task_list.create_task(make_task("t3"));
        rig.work_queue.submit("t3".to_string()).unwrap();
        wait_until(10_000, || {
            matches!(
                rig.task_list.get_task("t3").map(|t| t.status),
                Some(TaskStatus::WaitingRemote)
            )
        })
        .await;

        // 回调本身又带 __CLUSTER_ASYNC__ → replace_tool_result 后 marker 仍在
        // 会话里 → resume 走「二次异步」分支（save_async_state，不完成）。
        rig.task_list
            .inject_callback("t3", "__CLUSTER_ASYNC__{\"task_id\":\"child-3\"}")
            .expect("inject_callback should succeed");
        rig.work_queue.submit("t3".to_string()).unwrap();

        wait_until(10_000, || {
            rig.task_list
                .get_task("t3")
                .and_then(|t| t.waiting_for_task_id)
                .as_deref()
                == Some("child-3")
        })
        .await;
        // 任务仍未完成（没有走 complete）。
        assert!(rig.task_list.get_task("t3").is_some());

        rig.stop().await;
    }

    #[tokio::test]
    async fn resume_without_conversation_snapshot_fails_the_task() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider {
            first_tool_call: None,
            final_text: "unused".to_string(),
            calls: AtomicUsize::new(0),
        };
        let agent_loop = AgentLoop::new(Box::new(provider), base_config());
        let rig = spawn_rig(agent_loop, base_config(), tmp.path());

        // 有 callback_result 但无 conversation 快照 → resume_task Err →
        // handle_task_error → Failed → complete（移除）。
        let mut task = make_task("t4");
        task.callback_result = Some("late answer".to_string());
        rig.task_list.create_task(task);
        rig.work_queue.submit("t4".to_string()).unwrap();

        wait_until(10_000, || rig.task_list.get_task("t4").is_none()).await;

        rig.stop().await;
    }

    #[tokio::test]
    async fn unparseable_async_marker_fails_the_task() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc_bad".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: "unused".to_string(),
            calls: AtomicUsize::new(0),
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), base_config());
        agent_loop.register_tool(
            "cluster_rpc".to_string(),
            Box::new(FakeClusterRpc {
                // 带 marker 但解析不出 child task id → extract_async_info None
                // → execute_new_task Err → handle_task_error。
                result: "__CLUSTER_ASYNC__garbage-no-task-id".to_string(),
            }),
        );
        let rig = spawn_rig(agent_loop, base_config(), tmp.path());

        rig.task_list.create_task(make_task("t5"));
        rig.work_queue.submit("t5".to_string()).unwrap();

        wait_until(10_000, || rig.task_list.get_task("t5").is_none()).await;

        rig.stop().await;
    }

    #[tokio::test]
    async fn unknown_task_id_is_skipped_and_loop_continues() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider {
            first_tool_call: None,
            final_text: "still-alive".to_string(),
            calls: AtomicUsize::new(0),
        };
        let agent_loop = AgentLoop::new(Box::new(provider), base_config());
        let rig = spawn_rig(agent_loop, base_config(), tmp.path());

        // 队列里塞一个任务表没有的 id → warn + continue；后续真任务仍被处理。
        rig.work_queue.submit("ghost-id".to_string()).unwrap();
        rig.task_list.create_task(make_task("t6"));
        rig.work_queue.submit("t6".to_string()).unwrap();

        wait_until(10_000, || rig.task_list.get_task("t6").is_none()).await;

        rig.stop().await;
    }

    // -----------------------------------------------------------------------
    // 收口回归（真机发现的 work-queue 路径断链）：
    // send_task_callback 必须走 send_callback_or_persist 统一定义 ——
    // 回调失败（无客户端/网络断）→ persister.set_result 落盘真实结果；
    // 回调成功 → persister.delete 清理 set_running 占位。此前 work-queue
    // 路径直连裸 send_callback，两件事都不做 → A 端恢复轮询永远拿到
    // running 占位，恢复链在生产路径下失效。
    // -----------------------------------------------------------------------

    use nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister;

    // =========================================================================
    // 收口回归（真机发现的 work-queue 路径断链）：
    // send_task_callback 必须走 send_callback_or_persist 统一定义 ——
    // 回调失败（无客户端/网络断）→ persister.set_result 落盘真实结果；
    // 回调成功 → persister.delete 清理 set_running 占位。
    // 此前 work-queue 路径直连裸 send_callback，两件事都不做 → A 端恢复
    // 轮询永远拿到 running 占位，恢复链在生产路径下失效。
    // =========================================================================

    /// 录制型 persister：记下每个调用，供断言。
    struct RecordingPersister {
        set_result_calls: std::sync::Mutex<Vec<(String, String, String, String)>>,
        delete_calls: std::sync::Mutex<Vec<String>>,
    }

    impl RecordingPersister {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                set_result_calls: std::sync::Mutex::new(Vec::new()),
                delete_calls: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    impl TaskResultPersister for RecordingPersister {
        fn set_running(&self, _task_id: &str, _source_node: &str) {}
        fn set_result(
            &self,
            task_id: &str,
            status: &str,
            response: &str,
            error: &str,
            _source_node: &str,
        ) -> Result<(), String> {
            self.set_result_calls.lock().unwrap().push((
                task_id.to_string(),
                status.to_string(),
                response.to_string(),
                error.to_string(),
            ));
            Ok(())
        }
        fn delete(&self, task_id: &str) -> Result<(), String> {
            self.delete_calls.lock().unwrap().push(task_id.to_string());
            Ok(())
        }
    }

    /// 回调失败臂（rpc_client=None → send_callback 恒 false）：任务完成后
    /// persister.set_result 必须收到真实终态（success + 最终回复），A 端
    /// 重启后的恢复轮询才有真实数据可查。
    #[tokio::test]
    async fn g1_callback_failure_persists_real_result() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ScriptedProvider {
            first_tool_call: None,
            final_text: "real-final-answer".to_string(),
            calls: AtomicUsize::new(0),
        };
        let agent_loop = AgentLoop::new(Box::new(provider), base_config());
        let persister = RecordingPersister::new();
        let rig =
            spawn_rig_with_persister(agent_loop, base_config(), tmp.path(), persister.clone());

        rig.task_list.create_task(make_task("g1-persist"));
        rig.work_queue.submit("g1-persist".to_string()).unwrap();
        wait_until(10_000, || rig.task_list.get_task("g1-persist").is_none()).await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "callback 失败必须落盘一次真实结果");
        let (task_id, status, response, error) = &calls[0];
        assert_eq!(task_id, "g1-persist");
        assert_eq!(status, "success");
        assert_eq!(response, "real-final-answer");
        assert_eq!(error, "");
        assert!(
            persister.delete_calls.lock().unwrap().is_empty(),
            "回调失败不得误删"
        );
    }

    /// 回调成功臂（真 RpcServer 接 peer_chat_callback）：delete 必须被调用
    /// （清理 set_running 占位），set_result 不得被调用。
    #[tokio::test]
    async fn g1_callback_success_deletes_placeholder() {
        use nemesis_cluster::rpc::client::PeerResolver;
        use nemesis_cluster::rpc::server::{RpcServer, RpcServerConfig};

        struct LoopbackResolver {
            port: std::sync::Mutex<Option<u16>>,
        }
        impl PeerResolver for LoopbackResolver {
            fn get_peer_info(&self, _peer_id: &str) -> Option<(Vec<String>, u16, bool)> {
                let port = self.port.lock().unwrap().expect("server started");
                Some((vec!["127.0.0.1".into()], port, true))
            }
            fn get_local_interfaces(
                &self,
            ) -> Vec<nemesis_cluster::rpc::client::LocalNetworkInterface> {
                Vec::new()
            }
            fn get_node_id(&self) -> String {
                "g1-test-client".into()
            }
        }

        let server = Arc::new(RpcServer::new(RpcServerConfig {
            bind_address: "127.0.0.1:0".into(),
            ..Default::default()
        }));
        server.register_handler(
            "peer_chat_callback",
            Box::new(|_payload| Ok(serde_json::json!({"status": "accepted"}))),
        );
        server.start().await.unwrap();

        let resolver = Arc::new(LoopbackResolver {
            port: std::sync::Mutex::new(Some(server.port())),
        });
        let client = RpcClient::with_resolver(resolver);

        let persister = RecordingPersister::new();
        let task = make_task("g1-delete");
        send_task_callback(
            Some(&client),
            Some(persister.as_ref()),
            &task,
            "self-node-g1",
            "success",
            "done-work",
            "",
            false,
            None,
            None,
            None,
            None,
        )
        .await;

        assert_eq!(
            persister.delete_calls.lock().unwrap().as_slice(),
            ["g1-delete"],
            "回调成功必须清理占位"
        );
        assert!(
            persister.set_result_calls.lock().unwrap().is_empty(),
            "回调成功不得落盘结果"
        );
    }
}

// =========================================================================
// wave_b（coverage 补测批次 B）
//
// 目标 miss：resume-Err 臂（90-97）、restored>0 日志（151）、
// execute/resume 的 observer 生命周期臂（161-168 / 174-184 / 271-278 /
// 284-294）、truncate_str 长串两分支（348-353 / 355）、summary cache
// restore 的 covers=Some/clamp 与 legacy=None 两臂 + persist 的 cache-Some
// 写路径（403-417 / 444-447）、extract_async_info 前驱回看的两种未命中形态
// （528-529）、count_llm_rounds 两形态（554-560）。
// 豁免不碰：48-49（queue.next() None break——队列内部持有 tx，结构性死码）。

// 本地复刻 loop_e2e 的 provider/rig（兄弟 mod 私有项不可）。
// =========================================================================

mod wave_b {
    use super::*;
    use nemesis_agent::r#loop::{LlmMessage, LlmProvider, LlmResponse, Tool};
    use nemesis_agent::request_logger::LoggingConfig;
    use nemesis_agent::types::{ChatOptions, ToolDefinition};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // -- 直接单测：truncate_str ---------------------------------------------

    /// ASCII 超长串 → char_indices().nth(max_len) 命中 Some(idx) 分支：
    /// 截到 max_len 个字符再补 "..."。
    #[test]
    fn wb_truncate_str_long_ascii_appends_ellipsis() {
        let s = "a".repeat(250);
        let out = truncate_str(&s, 200);
        assert_eq!(out.chars().count(), 203);
        assert!(out.ends_with("..."));
        assert_eq!(&out[..200], "a".repeat(200));
    }

    /// 多字节串：字节长超限但字符数没超 → nth(max_len)==None → 原样返回，
    /// 绝不做非边界切片（str 切多字节会 panic，见 MEMORY 教训）。
    #[test]
    fn wb_truncate_str_multibyte_under_char_limit_returns_original() {
        let s = "字".repeat(100); // 300 bytes / 100 chars
        let out = truncate_str(&s, 200);
        assert_eq!(out, s, "char count under limit → untouched");
    }

    // -- 直接单测：extract_async_info 前驱回看未命中形态 ---------------------

    /// marker 前一turn不是 assistant（user）→ tool_call_id 拿不到 → None。
    #[test]
    fn wb_extract_async_info_prev_turn_not_assistant_returns_none() {
        let convo = vec![
            make_turn("user", "直接贴 marker", vec![]),
            make_turn(
                "tool",
                "__CLUSTER_ASYNC__{\"task_id\":\"wb-no-assist\"}",
                vec![],
            ),
        ];
        assert!(extract_async_info(&convo).is_none());
    }

    /// 前一turn是 assistant 但没有 tool_calls → first()==None → None。
    #[test]
    fn wb_extract_async_info_prev_assistant_without_tool_calls_returns_none() {
        let convo = vec![
            make_turn("user", "hi", vec![]),
            make_turn("assistant", "无工具调用的回合", vec![]),
            make_turn(
                "tool",
                "__CLUSTER_ASYNC__{\"task_id\":\"wb-no-tc\"}",
                vec![],
            ),
        ];
        assert!(extract_async_info(&convo).is_none());
    }

    // -- 直接单测：count_llm_rounds -----------------------------------------

    /// 空事件序列 → ToolCall 计数 0 + 1 = 1。
    #[test]
    fn wb_count_llm_rounds_empty_events_is_one() {
        assert_eq!(count_llm_rounds(&[]), 1);
    }

    /// N 个 ToolCall 事件 → N+1（镜像主 agent 公式）。
    #[test]
    fn wb_count_llm_rounds_counts_tool_calls_plus_one() {
        let events = vec![
            AgentEvent::Message("start".to_string()),
            AgentEvent::ToolCall(vec![]),
            AgentEvent::Message("mid".to_string()),
            AgentEvent::ToolCall(vec![]),
            AgentEvent::Done("done".to_string()),
        ];
        assert_eq!(count_llm_rounds(&events), 3);
    }

    // -- summary cache 持久化 / 恢复双臂 --------------------------------------

    use nemesis_agent::instance::SummaryCache;

    /// persist 带 SummaryCache → store 写入 text+covers_up_to（444-447 臂）；
    /// 新实例 restore 时 covers=Some 走 clamp 分支恢复缓存（Some 臂）。
    #[test]
    fn wb_persist_then_restore_carries_summary_cache_with_covers() {
        let (agent_loop, store) = make_loop_with_session_store();
        let inst = AgentInstance::new(make_test_config());
        inst.add_user_message("wb-cache-q");
        inst.add_assistant_message("wb-cache-a", Vec::new(), None);
        inst.set_summary_cache(Some(SummaryCache {
            covers_up_to: 2,
            text: "wb-summary-text".to_string(),
        }));
        persist_session_history(&agent_loop, &inst, "sess-wb-covers");

        // store 侧：cache-Some 写路径生效。
        assert_eq!(store.get_summary("sess-wb-covers"), "wb-summary-text");
        assert_eq!(store.get_summary_covers_up_to("sess-wb-covers"), Some(2));

        // restore 侧：covers=Some → clamp(1..=len) 保住索引并重建实例缓存。
        let fresh = AgentInstance::new(make_test_config());
        let restored = restore_session_history(&agent_loop, &fresh, "sess-wb-covers");
        assert_eq!(restored, 3); // [system, user, assistant]
        let cache = fresh.get_summary_cache().expect("summary cache restored");
        assert_eq!(cache.text, "wb-summary-text");
        assert_eq!(cache.covers_up_to, 2);
    }

    /// legacy 存量（有 summary 文本但无 covers 索引）→ restore 走
    /// take_while(system).count().max(1) 默认推导分支（None 臂）。
    #[test]
    fn wb_restore_legacy_summary_without_index_computes_default_cover() {
        let (agent_loop, store) = make_loop_with_session_store();
        let inst = AgentInstance::new(make_test_config());
        inst.add_user_message("wb-legacy-q");
        inst.add_assistant_message("wb-legacy-a", Vec::new(), None);
        // 无 summary cache → persist 走 None 臂写空摘要。
        persist_session_history(&agent_loop, &inst, "sess-wb-legacy");

        // 手工制造 legacy 磁盘形态：只有文本、没有索引。
        store.set_summary("sess-wb-legacy", "wb-legacy-summary");

        let fresh = AgentInstance::new(make_test_config());
        let restored = restore_session_history(&agent_loop, &fresh, "sess-wb-legacy");
        assert_eq!(restored, 3);
        let cache = fresh.get_summary_cache().expect("legacy summary restored");
        assert_eq!(cache.text, "wb-legacy-summary");
        // [system,...] 前缀只数出 system 提示一条 → max(1) 兜底为 1。
        assert_eq!(cache.covers_up_to, 1);
    }

    // -- 端到端 rig（本地复刻 loop_e2e 形态）---------------------------------

    struct WbScriptedProvider {
        first_tool_call: Option<ToolCallInfo>,
        final_text: String,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl LlmProvider for WbScriptedProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<ChatOptions>,
            _tools: Vec<ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 && self.first_tool_call.is_some() {
                return Ok(LlmResponse {
                    finish_reason: None,
                    escalated_to: None,
                    content: String::new(),
                    tool_calls: vec![self.first_tool_call.clone().unwrap()],
                    finished: false,
                    reasoning_content: None,
                    usage: None,
                    raw_request_body: None,
                    raw_response_body: None,
                });
            }
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: self.final_text.clone(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    /// 假 cluster_rpc 工具：返回 __CLUSTER_ASYNC__ 标记驱动异步挂起路径。
    struct WbFakeClusterRpc {
        result: String,
    }

    #[async_trait::async_trait]
    impl Tool for WbFakeClusterRpc {
        async fn execute(
            &self,
            _args: &str,
            _context: &nemesis_agent::context::RequestContext,
        ) -> Result<String, String> {
            Ok(self.result.clone())
        }
    }

    fn wb_config(tools: bool) -> AgentConfig {
        AgentConfig {
            model: "test-model".to_string(),
            system_prompt: Some("cluster wave-b test".to_string()),
            system_prompt_split: None,
            max_turns: 4,
            tools: if tools {
                vec!["cluster_rpc".to_string()]
            } else {
                vec![]
            },
            ..Default::default()
        }
    }

    fn wb_make_task(task_id: &str) -> ClusterTask {
        ClusterTask {
            task_id: task_id.to_string(),
            source: TaskSource {
                node_id: "node-wb".to_string(),
                rpc_address: "127.0.0.1:9".to_string(),
                session_key: format!("sess-{task_id}"),
            },
            status: TaskStatus::Pending,
            content: "wave-b please do the thing".to_string(),
            conversation: None,
            waiting_for_task_id: None,
            waiting_tool_call_id: None,
            callback_result: None,
            required_profession: None,
            async_usage_stash: None,
            mandate: None,
            dispatch_generation: None,
            board_unattended: None,
            created_at: chrono::Local::now().to_rfc3339(),
        }
    }

    async fn wb_wait_until(deadline_ms: u64, f: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(deadline_ms);
        while !f() {
            assert!(
                std::time::Instant::now() < deadline,
                "condition not met within {deadline_ms}ms"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    struct WbRig {
        task_list: Arc<ClusterTaskList>,
        work_queue: Arc<ClusterWorkQueue>,
        shutdown_tx: tokio::sync::broadcast::Sender<()>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl WbRig {
        async fn stop(self) {
            let _ = self.shutdown_tx.send(());
            let _ = self.handle.await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_wb_rig(
        agent_loop: AgentLoop,
        config: AgentConfig,
        data_dir: &std::path::Path,
        observer: Option<
            Arc<crate::cluster::cluster_request_logger_observer::ClusterRequestLoggerObserver>,
        >,
    ) -> WbRig {
        let task_list = Arc::new(ClusterTaskList::new(data_dir));
        let work_queue = Arc::new(ClusterWorkQueue::new(8));
        let (shutdown_tx, shutdown_rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(cluster_agent_loop(
            Arc::new(agent_loop),
            config,
            work_queue.clone(),
            task_list.clone(),
            None, // rpc_client=None：回调走无客户端跳过（无网络）
            observer,
            None, // 无 result_persister（收口语义走专属用例）
            None, // 无讨论通道（专属用例自行传入）
            "test-node".to_string(),
            None, // 无回帖失败注记（B.3 失败可见专属用例自行传入）
            shutdown_rx,
        ));
        WbRig {
            task_list,
            work_queue,
            shutdown_tx,
            handle,
        }
    }

    /// resume-Err 臂（90-91/96-97）：conversation 快照存在、callback_result
    /// 存在、但 waiting_tool_call_id 缺失 → resume_task 在
    /// ok_or("No waiting_tool_call_id") 处失败 → handle_task_error → Failed
    /// → complete（任务移除）。
    /// （既有 loop_e2e::resume_without_conversation_snapshot… 因
    /// conversation=None 根本没进 resume 分支——本测试补上真命中。）
    #[tokio::test]
    async fn wb_resume_missing_waiting_tool_call_id_fails_the_task() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = WbScriptedProvider {
            first_tool_call: None,
            final_text: "unused".to_string(),
            calls: AtomicUsize::new(0),
        };
        let agent_loop = AgentLoop::new(Box::new(provider), wb_config(false));
        let rig = spawn_wb_rig(agent_loop, wb_config(false), tmp.path(), None);

        let mut task = wb_make_task("t-wb-resume-err");
        task.conversation = Some(serde_json::json!([])); // 可反序列化的空快照
        task.callback_result = Some("late reply".to_string());
        // waiting_tool_call_id 保持 None。
        rig.task_list.create_task(task);
        rig.work_queue
            .submit("t-wb-resume-err".to_string())
            .unwrap();

        wb_wait_until(10_000, || {
            rig.task_list.get_task("t-wb-resume-err").is_none()
        })
        .await;

        rig.stop().await;
    }

    /// 新任务执行时带 SessionStore 种子历史 + ClusterRequestLoggerObserver：
    /// restore>0 日志臂、observer start/end 臂全部走到；
    /// 完成后 full history 回写 store（restore 3 条 + 本轮 user/assistant）。
    #[tokio::test]
    async fn wb_execute_restores_history_and_emits_observer_lifecycle() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = WbScriptedProvider {
            first_tool_call: None,
            final_text: "wb-obs-done".to_string(),
            calls: AtomicUsize::new(0),
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), wb_config(false));
        let store = Arc::new(SessionStore::new_in_memory());
        agent_loop.set_session_store(store.clone());

        // 种子上一轮历史：[system, user, assistant]。
        let seed = AgentInstance::new(wb_config(false));
        seed.add_user_message("earlier question");
        seed.add_assistant_message("earlier answer", Vec::new(), None);
        persist_session_history(&agent_loop, &seed, "sess-t-wb-obs");

        // LoggingConfig 默认 enabled=false → observer 臂执行但零磁盘副作用。
        let observer = Arc::new(
            crate::cluster::cluster_request_logger_observer::ClusterRequestLoggerObserver::new(
                LoggingConfig::default(),
                tmp.path(),
            ),
        );
        let rig = spawn_wb_rig(agent_loop, wb_config(false), tmp.path(), Some(observer));

        rig.task_list.create_task(wb_make_task("t-wb-obs"));
        rig.work_queue.submit("t-wb-obs".to_string()).unwrap();
        wb_wait_until(10_000, || rig.task_list.get_task("t-wb-obs").is_none()).await;

        // store 收尾状态：seed 3 条 + 本轮 user("...content") + assistant("wb-obs-done")。
        let msgs = store.get_history("sess-t-wb-obs");
        assert_eq!(msgs.len(), 5);
        assert_eq!(msgs[1].content, "earlier question");
        assert_eq!(msgs[2].content, "earlier answer");
        assert_eq!(msgs[3].role, "user");
        assert_eq!(msgs[4].role, "assistant");
        assert_eq!(msgs[4].content, "wb-obs-done");

        rig.stop().await;
    }

    /// resume 全流程 observer 臂：
    /// 先异步挂起（WaitingRemote + save_async_state），回调注入后 resume
    /// 完成 → observer 的 emit_conversation_start/end 全部在 resume 路径
    /// 各走一遍（合成事件携带真实会话键；worker 腿任务臂 set/clear 紧括号
    /// 在场——本测试 LoggingConfig 默认 enabled=false，路由结果零磁盘副作用）。
    #[tokio::test]
    async fn wb_resume_path_emits_observer_start_end_arms() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = WbScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc-wb-obs".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: "wb-resume-final".to_string(),
            calls: AtomicUsize::new(0),
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), wb_config(true));
        agent_loop.register_tool(
            "cluster_rpc".to_string(),
            Box::new(WbFakeClusterRpc {
                result: "__CLUSTER_ASYNC__{\"task_id\":\"wb-child\"}".to_string(),
            }),
        );
        let observer = Arc::new(
            crate::cluster::cluster_request_logger_observer::ClusterRequestLoggerObserver::new(
                LoggingConfig::default(),
                tmp.path(),
            ),
        );
        let rig = spawn_wb_rig(agent_loop, wb_config(true), tmp.path(), Some(observer));

        rig.task_list.create_task(wb_make_task("t-wb-resume-obs"));
        rig.work_queue
            .submit("t-wb-resume-obs".to_string())
            .unwrap();

        // exec 异步挂起。
        wb_wait_until(10_000, || {
            matches!(
                rig.task_list.get_task("t-wb-resume-obs").map(|t| t.status),
                Some(TaskStatus::WaitingRemote)
            )
        })
        .await;
        let saved = rig.task_list.get_task("t-wb-resume-obs").unwrap();
        assert_eq!(saved.waiting_for_task_id.as_deref(), Some("wb-child"));
        assert_eq!(saved.waiting_tool_call_id.as_deref(), Some("tc-wb-obs"));
        assert!(saved.conversation.is_some());

        // 纯文本回调 → replace_tool_result 抹掉 marker → 同步完成。
        rig.task_list
            .inject_callback("t-wb-resume-obs", "plain remote answer")
            .expect("inject_callback should succeed");
        rig.work_queue
            .submit("t-wb-resume-obs".to_string())
            .unwrap();
        wb_wait_until(10_000, || {
            rig.task_list.get_task("t-wb-resume-obs").is_none()
        })
        .await;

        rig.stop().await;
    }
}

// =========================================================================
// wave_c 补测（coverage 补测批次 C）：restore 的 covers 索引边界。
//
// 目标 miss 邻域：restore_session_history 里 SummaryCache 重建的
// clamp(1..=len) 边界（0 下溢钳到 1、超大上溢钳到 history.len()）。
// 另注（豁免结论，基于读码）：
// - cluster_agent.rs:48-49（work queue closed → break）：ClusterWorkQueue
//   自持 mpsc Sender（cluster_task.rs:80 结构体字段），Arc<Queue> 存活期间
//   next() 不可能返回 None —— 结构性死码，测试不可达；
// -528-529 前驱回看未命中形态：wave_b 已有两条直测覆盖该路径（map 单行
//   区域颗粒度噪声），无新的可达形态；
// -417 内层 !history.is_empty() 假臂：line 394 已保证 messages 非空、
//   set_history 后必非空 —— 同为结构性死码。
// =========================================================================

mod wave_c {
    use super::*;
    use nemesis_agent::instance::SummaryCache;

    /// covers=Some(0)（下界溢出垃圾值）→ clamp 到 1，绝不让 covers 落在
    /// 历史[1..=len]范围之外。
    #[test]
    fn wc_restore_clamps_zero_covers_index_to_floor_one() {
        let (agent_loop, _store) = make_loop_with_session_store();
        let inst = AgentInstance::new(make_test_config());
        inst.add_user_message("wc-floor-q");
        inst.add_assistant_message("wc-floor-a", Vec::new(), None);
        inst.set_summary_cache(Some(SummaryCache {
            covers_up_to: 0,
            text: "wc-summary".to_string(),
        }));
        persist_session_history(&agent_loop, &inst, "sess-wc-floor");

        let fresh = AgentInstance::new(make_test_config());
        let restored = restore_session_history(&agent_loop, &fresh, "sess-wc-floor");
        assert_eq!(restored, 3);
        let cache = fresh.get_summary_cache().expect("cache restored");
        assert_eq!(cache.covers_up_to, 1, "0 must clamp to lower bound 1");
        assert_eq!(cache.text, "wc-summary");
    }

    /// covers=Some(999)（远超历史长度的垃圾值）→ clamp 到 history.len()。
    #[test]
    fn wc_restore_clamps_oversized_covers_index_to_history_len() {
        let (agent_loop, _store) = make_loop_with_session_store();
        let inst = AgentInstance::new(make_test_config());
        inst.add_user_message("wc-ceil-q");
        inst.add_assistant_message("wc-ceil-a", Vec::new(), None);
        inst.set_summary_cache(Some(SummaryCache {
            covers_up_to: 999,
            text: "wc-ceil-summary".to_string(),
        }));
        persist_session_history(&agent_loop, &inst, "sess-wc-ceil");

        let fresh = AgentInstance::new(make_test_config());
        let restored = restore_session_history(&agent_loop, &fresh, "sess-wc-ceil");
        assert_eq!(restored, 3);
        let cache = fresh.get_summary_cache().expect("cache restored");
        assert_eq!(cache.covers_up_to, 3, "999 must clamp to history length");
        assert_eq!(cache.text, "wc-ceil-summary");
    }
}

// =========================================================================
// Swarm：讨论唤醒事件消费（第三 select 臂）。
//
// 纯函数（prompt 组装 / 上行信封）直测；loop 冒烟走 loop_e2e 同款 rig +
// ScriptedProvider（[SILENT] 沉默 / 正文回复两形态；rpc_client=None 时
// post_discussion_reply 走「无客户端跳过」分支，冒烟验证不炸）。
// =========================================================================

mod swarm_g4 {
    use super::*;
    use nemesis_agent::r#loop::{LlmMessage, LlmProvider, LlmResponse};
    use nemesis_agent::types::{AgentConfig, ChatOptions, ToolDefinition};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_event(seq: i64, content: &str) -> nemesis_types::cluster::DiscussionEvent {
        nemesis_types::cluster::DiscussionEvent {
            thread_kind: "issue".to_string(),
            thread_id: 42,
            thread_title: "登录 bug".to_string(),
            messages: vec![nemesis_types::cluster::DiscussionCtxMessage {
                sender: "node-master".to_string(),
                kind: "agent".to_string(),
                content: "先复现".to_string(),
                at: 1,
            }],
            event: "mention".to_string(),
            from_node: "node-master".to_string(),
            new_sender: "node-master".to_string(),
            sender_kind: "agent".to_string(),
            new_content: content.to_string(),
            new_at: 2,
            reply_to: Some(seq),
            max_turns_left: 5,
            seq,
        }
    }

    // -- build_discussion_prompt（纯函数） ----------------------------------

    #[test]
    fn g4_prompt_contains_context_wake_reason_and_choice() {
        let event = make_event(9, "@node-a 请给结论");
        let prompt = build_discussion_prompt("node-a", &event);
        // 线程标题 + 历史 + 新消息 + 唤醒原因 + 自我身份 + 二选一指令。
        assert!(
            prompt.contains("# Thread (issue:42): 登录 bug"),
            "prompt={prompt}"
        );
        assert!(prompt.contains("- node-master (agent node): 先复现"));
        assert!(prompt.contains("Wake reason: mention"));
        assert!(prompt.contains("You are node node-a"));
        assert!(prompt.contains("[SILENT]"));
        assert!(prompt.contains("budget remaining: 5"));
        // 无历史线程 → 诚实注记而非空段。
        let mut bare = make_event(10, "hi");
        bare.messages.clear();
        bare.thread_title.clear();
        let p2 = build_discussion_prompt("node-a", &bare);
        assert!(p2.contains("(no prior context available)"), "p2={p2}");
        // 预算无限（sync 补拉形态）→ unlimited。
        let mut inf = make_event(11, "hi");
        inf.max_turns_left = u32::MAX;
        assert!(build_discussion_prompt("node-a", &inf).contains("unlimited"));
    }

    /// 身份透传：human 发言在 prompt 里可见是「human user」，
    /// agent 节点标「agent node」；空 kind（旧 master 包）退化裸 id。
    #[test]
    fn g4_prompt_renders_sender_identity_kinds() {
        let mut event = make_event(12, "@all 有人在么");
        event.new_sender = "dashboard".to_string();
        event.sender_kind = "admin".to_string();
        let prompt = build_discussion_prompt("node-a", &event);
        assert!(
            prompt.contains("New message from dashboard (human user)"),
            "prompt={prompt}"
        );
        // 空 kind（旧 master wake 包兼容）→ 裸 id（历史行 kind="agent" 照常标注）。
        let mut legacy = make_event(13, "hi");
        legacy.new_sender = "node-master".to_string();
        legacy.sender_kind = String::new();
        let p2 = build_discussion_prompt("node-a", &legacy);
        assert!(p2.contains("New message from node-master:"), "p2={p2}");
        assert!(p2.contains("- node-master (agent node): 先复现"), "p2={p2}");
    }

    // -- build_comment_post_envelope（纯函数） ------------------------------

    #[test]
    fn g4_comment_post_envelope_shape() {
        let event = make_event(9, "question");
        let payload = build_comment_post_envelope("node-a", &event, "我的结论");
        assert_eq!(payload["ns"], serde_json::json!("board"));
        assert_eq!(payload["op"], serde_json::json!("comment.post"));
        assert_eq!(payload["ok"], serde_json::json!(true));
        let body = &payload["body"];
        // 上行幂等键非空（uuid）。
        assert!(!body["client_msg_id"].as_str().unwrap().is_empty());
        assert_eq!(
            body["thread"],
            serde_json::json!({"kind": "issue", "id": 42})
        );
        assert_eq!(
            body["sender"],
            serde_json::json!({"type": "agent", "id": "node-a"})
        );
        assert_eq!(body["content"], serde_json::json!("我的结论"));
        assert_eq!(body["reply_to"], serde_json::json!(9));
        // kind_tag 映射：issue→discussion。
        assert_eq!(body["kind_tag"], serde_json::json!("discussion"));
        // channel 线程 → kind_tag=text。
        let mut ch = make_event(12, "x");
        ch.thread_kind = "channel".to_string();
        ch.reply_to = None;
        let p2 = build_comment_post_envelope("node-a", &ch, "y");
        assert_eq!(p2["body"]["kind_tag"], serde_json::json!("text"));
        assert_eq!(p2["body"]["thread"]["kind"], serde_json::json!("channel"));
        assert_eq!(p2["body"]["reply_to"], serde_json::json!(null));
    }

    // -- loop 冒烟：第三臂消费事件（[SILENT] / 正文回复） -------------------

    /// 观察态：loop 把 provider 一起 move 进 tokio::spawn，测试侧通过
    /// Arc 共享这份状态读调用次数与最后一次 prompt。
    struct Obs {
        calls: AtomicUsize,
        last_prompt: std::sync::Mutex<String>,
    }

    /// 可脚本化 provider：固定 Done 文本 + 记录最后一次请求消息。
    struct RecordingProvider {
        final_text: String,
        obs: Arc<Obs>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for RecordingProvider {
        async fn chat(
            &self,
            _model: &str,
            messages: Vec<LlmMessage>,
            _options: Option<ChatOptions>,
            _tools: Vec<ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            self.obs.calls.fetch_add(1, Ordering::SeqCst);
            let joined = messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            *self.obs.last_prompt.lock().unwrap() = joined;
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: self.final_text.clone(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    fn g4_config() -> AgentConfig {
        AgentConfig {
            model: "test-model".to_string(),
            system_prompt: Some("cluster g4".to_string()),
            system_prompt_split: None,
            max_turns: 4,
            tools: vec![],
            ..Default::default()
        }
    }

    async fn g4_wait_until(deadline_ms: u64, f: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(deadline_ms);
        while !f() {
            assert!(
                std::time::Instant::now() < deadline,
                "condition not met within {deadline_ms}ms"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// 起 rig + 投一条唤醒事件 + 等 LLM 被调一次 + 停机。返回观察态供断言。
    async fn run_one_round(final_text: &str) -> Arc<Obs> {
        let tmp = tempfile::tempdir().unwrap();
        let obs = Arc::new(Obs {
            calls: AtomicUsize::new(0),
            last_prompt: std::sync::Mutex::new(String::new()),
        });
        let provider = RecordingProvider {
            final_text: final_text.to_string(),
            obs: obs.clone(),
        };
        let agent_loop = AgentLoop::new(Box::new(provider), g4_config());
        let task_list = Arc::new(ClusterTaskList::new(tmp.path()));
        let work_queue = Arc::new(ClusterWorkQueue::new(8));
        let inbox = Arc::new(crate::cluster::cluster_agent::DiscussionInbox::new());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        inbox.set_sender(tx);
        let (shutdown_tx, shutdown_rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(cluster_agent_loop(
            Arc::new(agent_loop),
            g4_config(),
            work_queue,
            task_list,
            None, // rpc_client=None：post_discussion_reply 走「无客户端跳过」
            None,
            None,
            Some(rx),
            "node-a".to_string(),
            None, // 无回帖失败注记（B.3 失败可见专属用例自行传入）
            shutdown_rx,
        ));

        inbox
            .send(make_event(9, "@node-a 请给结论"))
            .expect("event queued");
        g4_wait_until(10_000, || obs.calls.load(Ordering::SeqCst) >= 1).await;
        // 一轮收尾（handle_discussion 同步走完 post 路径）后再断言 prompt。
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let prompt = obs.last_prompt.lock().unwrap().clone();
        assert!(prompt.contains("# Thread (issue:42)"), "prompt={prompt}");
        assert!(prompt.contains("Wake reason: mention"), "prompt={prompt}");

        let _ = shutdown_tx.send(());
        let _ = handle.await;
        obs
    }

    /// [SILENT] 回复：一轮跑完即静默（无 post——rpc=None 反正也跳过；
    /// 冒烟点是整链路不炸 + prompt 进了 loop）。
    #[tokio::test]
    async fn g4_silent_reply_consumes_event_without_panic() {
        run_one_round("[SILENT]").await;
    }

    /// 正文回复：跑完 post 路径（rpc=None → 诚实跳过分支），整链不炸。
    #[tokio::test]
    async fn g4_text_reply_consumes_event_and_posts() {
        run_one_round("我的结论：先看日志。").await;
    }

    /// Swarm：讨论轮报文落会话 `home/llm/`（v3 批次 3 B6/B9：真实会话键
    /// `board:discussion:{thread_key}` 驱动路由，停写 `logs/cluster_logs/`
    /// 设备目录布局）。讨论没有 cluster task，handle_discussion 需合成
    /// task 上下文 + start/end——缺 start 则观察者 active 表永不注册
    /// trace，LLM 调用全部不可回放。本测试锁：
    /// ① 轮次收尾后 active 表清零（start/end 配对闭合）；
    /// ② 报文写位 = 写侧真相源 [`nemesis_agent::session_home::get_or_create_session_home`]
    ///    解析的会话 `home/llm/` 下会话目录（00.request.md + response 文件
    ///    在场；目录名为时间戳形态，trace 不进目录名——dashboard 解析器
    ///    直接兼容）；
    /// ③ B9 停写：旧 `logs/cluster_logs/{from_node}/` 设备目录不得再长出。
    ///
    /// 单例沙箱纪律（Windows 形态门控）：观察者写位分配点走 chat_log
    /// 单例——nemesisbot 测试进程里该单例**直通真实 `~/.nemesisbot`**，
    /// 真实工作区的遗留平面资产（boundary jsonl 等）会触发存量原地保护
    /// → GlobalFlat → None 臂 → 旧断言假红（2026-11-28 实录）；更糟的是
    /// 沙箱缺位时本测试会把 board 讨论会话铸进真实工作区。故按
    /// projects_factory_tests 同款约定：GLOBAL_STATE_LOCK scoped 块内
    /// `singleton_test_home()` 永久重定向单例到共享沙箱（沙箱内本键无
    /// 遗留资产 → 确定性走 Some 臂主路径）。
    #[cfg(windows)]
    #[tokio::test]
    async fn g13_discussion_round_writes_session_home_llm() {
        use nemesis_agent::request_logger::{DetailLevel, LoggingConfig as RawLoggingConfig};

        // 单例重定向先行（锁不跨 await：scoped 块内完成重定向即放锁）。
        {
            let _g = crate::GLOBAL_STATE_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let _sandbox = crate::tests::singleton_test_home();
        }

        let tmp = tempfile::tempdir().unwrap();
        let obs = Arc::new(Obs {
            calls: AtomicUsize::new(0),
            last_prompt: std::sync::Mutex::new(String::new()),
        });
        let provider = RecordingProvider {
            final_text: "我的结论：先看日志。".to_string(),
            obs: obs.clone(),
        };
        let agent_loop = AgentLoop::new(Box::new(provider), g4_config());
        let observer = Arc::new(
            crate::cluster::cluster_request_logger_observer::ClusterRequestLoggerObserver::new(
                RawLoggingConfig {
                    enabled: true,
                    detail_level: DetailLevel::Full,
                    log_dir: "logs/cluster_logs".to_string(),
                    save_raw: true,
                },
                tmp.path(),
            ),
        );
        let task_list = Arc::new(ClusterTaskList::new(tmp.path()));
        let work_queue = Arc::new(ClusterWorkQueue::new(8));
        let inbox = Arc::new(crate::cluster::cluster_agent::DiscussionInbox::new());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        inbox.set_sender(tx);
        let (shutdown_tx, shutdown_rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(cluster_agent_loop(
            Arc::new(agent_loop),
            g4_config(),
            work_queue,
            task_list,
            None,
            Some(observer.clone()),
            None,
            Some(rx),
            "node-a".to_string(),
            None, // 无回帖失败注记（B.3 失败可见专属用例自行传入）
            shutdown_rx,
        ));

        inbox
            .send(make_event(9, "@node-a 请给结论"))
            .expect("event queued");
        g4_wait_until(10_000, || obs.calls.load(Ordering::SeqCst) >= 1).await;
        // start/end 配对闭合：轮次收尾后 trace 必须已从 active 表移除。
        g4_wait_until(10_000, || observer.active_count() == 0).await;

        // 磁盘（②）：报文写位 = 会话 `home/llm/`（与观察者路由同真相源
        // 解析——board 族 assigned 键在沙箱内确定性定形）。文件就绪等待
        // （BUG-20261129-049 套件扩容暴露的竞态闸根修，等待面随 v3 落位
        // 迁移）：observer 事件经 nemesis-observer Emit **逐事件
        // tokio::spawn** 派发，并行负载下事件处理完成顺序不作保证——
        // 「active 清零」不蕴含请求/响应文件均已落盘。必须按文件就绪
        // 等待，之后的即时断言才成立。
        let home =
            nemesis_agent::session_home::get_or_create_session_home("board:discussion:issue:42")
                .expect("board 会话键必须定形出会话 home（Some 臂主路径）");
        let llm_dir = home.join("llm");
        g4_wait_until(10_000, || {
            std::fs::read_dir(&llm_dir)
                .ok()
                .and_then(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
                        .find_map(|d| {
                            let names: Vec<String> = std::fs::read_dir(d.path())
                                .ok()?
                                .filter_map(|e| e.ok())
                                .map(|e| e.file_name().to_string_lossy().to_string())
                                .collect();
                            // 请求与响应文件都就绪（同一逐事件 spawn 竞态面）。
                            Some(
                                names.iter().any(|f| f.starts_with("00.request"))
                                    && names.iter().any(|f| f.ends_with("response.md")),
                            )
                        })
                })
                .unwrap_or(false)
        })
        .await;
        let session_dirs: Vec<_> = std::fs::read_dir(&llm_dir)
            .expect("home/llm dir must exist after the round")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
            .collect();
        assert!(
            !session_dirs.is_empty(),
            "讨论轮必须在 home/llm/ 下留会话目录: {:?}",
            llm_dir
        );
        let with_request: Vec<_> = session_dirs
            .iter()
            .filter(|d| {
                std::fs::read_dir(d.path())
                    .map(|rd| {
                        rd.filter_map(|e| e.ok())
                            .any(|e| e.file_name().to_string_lossy().starts_with("00.request"))
                    })
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(
            with_request.len(),
            1,
            "恰好一个讨论会话目录带 00.request（沙箱内本键唯本测试使用）"
        );
        let files: Vec<_> = std::fs::read_dir(with_request[0].path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        // mock provider 不带 raw 请求/响应体（raw_request_body=None），故只断言
        // 明文件；raw JSON 信封由 raw_mode_writes_raw_envelope_and_response 单测覆盖。
        assert!(
            files.iter().any(|f| f.ends_with("response.md")),
            "响应文件必须落盘，实际文件: {files:?}"
        );

        // 磁盘（③ B9 停写）：旧设备目录布局不得再出现。
        assert!(
            !tmp.path().join("logs").join("cluster_logs").exists(),
            "B9 停写：讨论轮不得再落 logs/cluster_logs/ 设备目录布局"
        );

        let _ = shutdown_tx.send(());
        let _ = handle.await;
    }
}

// ---------- 二期：task_usage_delta 纯差值 ----------

/// after - before 饱和减法：负差（retention 清扫/rollup 削行）钳 0，
/// cost 允许浮点直减。B74：reasoning 差值三态（None 保真 / before 缺 / 有差）。
#[test]
fn task_usage_delta_saturates_and_carries_cost() {
    let before = nemesis_data::SessionUsageAgg {
        requests: 5,
        input_tokens: 1000,
        output_tokens: 200,
        total_cost_usd: 0.5,
        reasoning_tokens: None,
    };
    let after = nemesis_data::SessionUsageAgg {
        requests: 8,
        input_tokens: 1500,
        output_tokens: 350,
        total_cost_usd: 0.8,
        reasoning_tokens: Some(90),
    };
    let d: serde_json::Value = super::task_usage_delta(&before, &after);
    assert_eq!(d["input_tokens"], 500);
    assert_eq!(d["output_tokens"], 150);
    assert_eq!(d["requests"], 3);
    assert!((d["cost_usd"].as_f64().unwrap() - 0.3).abs() < 1e-9);
    assert_eq!(d["reasoning_tokens"], 90, "before 未上报 → 原样取 after");

    // 削行场景：after < before → 饱和 0，不 panic 不回绕。
    let shrunk = nemesis_data::SessionUsageAgg {
        requests: 1,
        input_tokens: 10,
        output_tokens: 5,
        total_cost_usd: 0.0,
        reasoning_tokens: Some(2),
    };
    let d2: serde_json::Value = super::task_usage_delta(&before, &shrunk);
    assert_eq!(d2["input_tokens"], 0);
    assert_eq!(d2["output_tokens"], 0);
    assert_eq!(d2["requests"], 0);
    // before 未上报（None）→ 原样取 after（没有可减基线，不套数值列公式）。
    assert_eq!(d2["reasoning_tokens"], 2);

    // 两侧都有 reasoning 的削行 → 饱和差钳 0（数值列同公式）。
    let both_before = nemesis_data::SessionUsageAgg {
        requests: 5,
        input_tokens: 1000,
        output_tokens: 200,
        total_cost_usd: 0.5,
        reasoning_tokens: Some(30),
    };
    let d2b: serde_json::Value = super::task_usage_delta(&both_before, &shrunk);
    assert_eq!(d2b["reasoning_tokens"], 0, "reasoning 削行同样钳 0");

    // after 未上报（全 None 行）→ null（不冒充上报零）。
    let none_after = nemesis_data::SessionUsageAgg {
        requests: 2,
        input_tokens: 20,
        output_tokens: 5,
        total_cost_usd: 0.0,
        reasoning_tokens: None,
    };
    let d3: serde_json::Value = super::task_usage_delta(&before, &none_after);
    assert!(d3["reasoning_tokens"].is_null());

    // 两侧都有 → 饱和差。
    let both_before = nemesis_data::SessionUsageAgg {
        reasoning_tokens: Some(30),
        ..before.clone()
    };
    let d4: serde_json::Value = super::task_usage_delta(&both_before, &after);
    assert_eq!(d4["reasoning_tokens"], 60);
}

// ---------- 二期多跳账：task_usage_merge（异步多跳根修）----------

/// carried（async 暂存）+ 本轮差值逐字段饱和加法；carried 缺失/字段缺失
/// 都按 0 兼容。
#[test]
fn task_usage_merge_accumulates_and_tolerates_missing() {
    let carried = serde_json::json!({
        "input_tokens": 100, "output_tokens": 20, "requests": 2, "cost_usd": 0.1
    });
    let leg = serde_json::json!({
        "input_tokens": 50, "output_tokens": 30, "requests": 1, "cost_usd": 0.2
    });
    let m = super::task_usage_merge(Some(&carried), &leg);
    assert_eq!(m["input_tokens"], 150);
    assert_eq!(m["output_tokens"], 50);
    assert_eq!(m["requests"], 3);
    assert!((m["cost_usd"].as_f64().unwrap() - 0.3).abs() < 1e-9);

    // carried = None（单跳无 async 或旧任务记录）→ 原样透传 leg。
    let m2 = super::task_usage_merge(None, &leg);
    assert_eq!(m2["input_tokens"], 50);
    assert_eq!(m2["requests"], 1);

    // leg 形态缺字段（旧 delta）→ 按 0 计，不 panic。
    let m3 = super::task_usage_merge(Some(&carried), &serde_json::json!({}));
    assert_eq!(m3["input_tokens"], 100);
    assert!((m3["cost_usd"].as_f64().unwrap() - 0.1).abs() < 1e-9);
}

/// B74：reasoning 多跳合并——两侧 null → null（不冒充零）；任一侧有值
/// → 缺侧按 0 计入合计；两侧都有 → 饱和加法。
#[test]
fn task_usage_merge_reasoning_null_vs_sum_b74() {
    let carried_some = serde_json::json!({
        "input_tokens": 100, "output_tokens": 20, "requests": 2, "cost_usd": 0.1,
        "reasoning_tokens": 10
    });
    let leg_some = serde_json::json!({
        "input_tokens": 50, "output_tokens": 30, "requests": 1, "cost_usd": 0.2,
        "reasoning_tokens": 5
    });
    let m = super::task_usage_merge(Some(&carried_some), &leg_some);
    assert_eq!(m["reasoning_tokens"], 15, "两侧都有 → 合计");

    // carried 有值、leg 旧形态无键 → 缺侧按 0。
    let m2 = super::task_usage_merge(Some(&carried_some), &serde_json::json!({}));
    assert_eq!(m2["reasoning_tokens"], 10);

    // 两侧都无 → null（全链未上报不冒充零）。
    let m3 = super::task_usage_merge(Some(&serde_json::json!({})), &serde_json::json!({}));
    assert!(m3["reasoning_tokens"].is_null());
}

// -- （真机日志）：turn 终态判定 -----------------------------
//
// 失败终止（末事件 Error）必须映射 error 回调，不得包装成 success 空交付。

#[test]
fn test_terminal_error_detects_error_terminated_stream() {
    let events = vec![
        AgentEvent::Done("中间文本".to_string()),
        AgentEvent::Error("工具参数校验连续失败 1 次，已停止重试。".to_string()),
    ];
    assert_eq!(
        super::terminal_error(&events).as_deref(),
        Some("工具参数校验连续失败 1 次，已停止重试。")
    );
}

#[test]
fn test_terminal_error_none_for_done_or_empty_stream() {
    // 正常完成（末事件 Done）→ None。
    let done_only = vec![AgentEvent::Done("最终回复".to_string())];
    assert!(super::terminal_error(&done_only).is_none());

    // Done 在后、Error 在前（错误后被正常文本覆盖）→ None。
    let recovered = vec![
        AgentEvent::Error("第 1 次尝试失败".to_string()),
        AgentEvent::Done("已恢复".to_string()),
    ];
    assert!(super::terminal_error(&recovered).is_none());

    // 空事件流 → None（由调用方的空结果守卫兜底）。
    assert!(super::terminal_error(&[]).is_none());
}

// ---------------------------------------------------------------------------
// P2A：终结失败分类（fail_class）契约
// ---------------------------------------------------------------------------

/// 校验预算耗尽停轮 → validation_budget（loop.rs 生成侧前缀与此处同步）。
#[test]
fn test_classify_validation_budget() {
    let fc = super::classify_terminal_failure(
        "error",
        "",
        "工具参数校验连续失败 2 次，已停止重试。最近工具：'exec'。",
    );
    assert_eq!(fc, Some("validation_budget"));
}

/// turn_guard 升级硬停 → escalation（稳定前缀 ESCALATION_MARKER）。
#[test]
fn test_classify_escalation() {
    let fc = super::classify_terminal_failure(
        "error",
        "",
        &format!(
            "{}exec 在本任务中已 6 次报相同错误…",
            nemesis_agent::turn_guard::ESCALATION_MARKER
        ),
    );
    assert_eq!(fc, Some("escalation"));
}

/// LLM 调用终结失败：超时形态与其它形态分开。
#[test]
fn test_classify_llm_failure_variants() {
    assert_eq!(
        super::classify_terminal_failure("error", "", "Error: operation timed out"),
        Some("llm_timeout")
    );
    assert_eq!(
        super::classify_terminal_failure("error", "", "Error: 请求上游超时"),
        Some("llm_timeout")
    );
    assert_eq!(
        super::classify_terminal_failure("error", "", "Error: HTTP 401 Unauthorized"),
        Some("llm_failure")
    );
}

/// b：mandate 执行面守卫终局 → mandate_violation（稳定前缀契约）。
#[test]
fn test_classify_mandate_violation() {
    let fc = super::classify_terminal_failure(
        "error",
        "",
        &format!(
            "{}token 预算耗尽（1000/1000）。任务已停止；已完成的工作已保存。",
            nemesis_agent::mandate_guard::MANDATE_VIOLATION_MARKER
        ),
    );
    assert_eq!(fc, Some("mandate_violation"));
    // 尾部追加违规记录块不影响前缀识别（追加块语义契约）
    let fc2 = super::classify_terminal_failure(
        "error",
        &format!(
            "{}时间窗已过期。任务已停止。

---
{}（1 条）：
1. x",
            nemesis_agent::mandate_guard::MANDATE_VIOLATION_MARKER,
            nemesis_agent::mandate_guard::MANDATE_VIOLATION_MARKER
        ),
        "",
    );
    assert_eq!(fc2, Some("mandate_violation"));
}

/// 空交付与兜底类；success 不分类。
#[test]
fn test_classify_empty_result_and_fallback() {
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "",
            "worker 返回空结果：turn 正常结束但没有产出任何最终回复文本",
        ),
        Some("empty_result")
    );
    assert_eq!(
        super::classify_terminal_failure("error", "", "奇怪的失败"),
        Some("exec_failed")
    );
    assert_eq!(
        super::classify_terminal_failure("success", "交付完成", ""),
        None,
        "success 回调不携带 fail_class"
    );
}

/// （集群无人值守硬化）：会话 token 预算耗尽（loop 硬停与入口拒接
/// 两类文案同前缀）→ token_budget。
#[test]
fn test_classify_token_budget() {
    let hard = nemesis_agent::token_budget::hard_stop_notice(1500, 1000);
    let reject = nemesis_agent::token_budget::entry_reject_notice(1500, 1000);
    assert_eq!(
        super::classify_terminal_failure("error", "", &hard),
        Some("token_budget")
    );
    assert_eq!(
        super::classify_terminal_failure("error", "", &reject),
        Some("token_budget")
    );
}

/// ② b：worker 六词失败纪律自报桥（`失败类别：` 前缀）→ fail_class
/// 词→类映射（与 board_review redispatch_policy 处置语义对齐）。
#[test]
fn test_classify_worker_failure_category_bridge() {
    // 六词全矩阵：自报行后可跟一句话事实（starts_with 语义）。
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "",
            "失败类别：环境缺失 cargo 不可用，系统无 cargo 且无网络装配条件"
        ),
        Some("environmental")
    );
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "",
            "失败类别：资源冲突 与并行任务争用同一测试目录，重跑仍互踩"
        ),
        Some("resource_conflict")
    );
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "",
            "失败类别：参数问题 任务描述要求产出 JSON 但未给 schema"
        ),
        Some("escalation")
    );
    assert_eq!(
        super::classify_terminal_failure("error", "", "失败类别：超时 30 分钟墙钟内构建未完成"),
        Some("llm_timeout")
    );
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "",
            "失败类别：权限不足 目标目录需要管理员权限写入"
        ),
        Some("mandate_violation")
    );
    assert_eq!(
        super::classify_terminal_failure("error", "", "失败类别：其他 现象无法归入前五类"),
        Some("exec_failed")
    );
    // response 通道同样生效（error 为空时 text=response）。
    assert_eq!(
        super::classify_terminal_failure("error", "失败类别：环境缺失 无网络", ""),
        Some("environmental")
    );
    // 桥优先于系统侧稳定前缀：worker 明确说了类别时不被覆盖。
    assert_eq!(
        super::classify_terminal_failure("error", "", "失败类别：环境缺失（Error: HTTP 401）"),
        Some("environmental")
    );
}

/// ② b：exec 兜底细分——窄环境特征命中 → environmental；不命中
/// 仍落 exec_failed。
#[test]
fn test_classify_exec_fallback_environmental_features() {
    assert_eq!(
        super::classify_terminal_failure("error", "", "cargo: command not found"),
        Some("environmental")
    );
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "",
            "'python' is not recognized as an internal or external command"
        ),
        Some("environmental")
    );
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "",
            "fatal: open .git/index.lock: Permission denied"
        ),
        Some("environmental")
    );
    assert_eq!(
        super::classify_terminal_failure("error", "", "打开文件被拒绝访问"),
        Some("environmental")
    );
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "",
            "Error: dial tcp 127.0.0.1:5432: connect: connection refused"
        ),
        Some("llm_failure"),
        "Error: 前缀走 LLM 分类链（llm_failure），不做 exec 环境细分"
    );
    // 前有其它文本时兜底分支才生效（starts_with 链语义不变）。
    assert_eq!(
        super::classify_terminal_failure("error", "", "步骤2失败：Permission denied 写配置文件"),
        Some("environmental")
    );
    assert_eq!(
        super::classify_terminal_failure("error", "", "步骤2失败：断言 file.rs 与预期不符"),
        Some("exec_failed"),
        "任务级缺文件/断言失败 ≠ 环境缺失（not found 类宽特征不收）"
    );
}

/// （2026-12-24 续跑吞结论修复配套）GiveUp 兜底告知识别的段感知形态：
/// 通知型合成 = 通知 + "\n" + 澄清行 + 分隔符 + 持有正文——首段
/// （通知+澄清行）或无持有整串命中；持有正文在通知之后不影响判定。
#[test]
fn test_is_degenerate_giveup_segment_aware() {
    // 无持有：整串 = 通知原文（旧行为不变）。
    assert!(super::is_degenerate_giveup(super::DEGENERATE_GIVEUP_NOTICE));
    // 合成形态：首段 = 通知 + 澄清行。
    assert!(super::is_degenerate_giveup(&format!(
        "{}\n{}\n\n---\n\n此前已完成的结论正文",
        super::DEGENERATE_GIVEUP_NOTICE,
        nemesis_agent::held_text::NOTICE_HELD_CLARIFIER
    )));
    // 前导空白容忍（旧 trim 语义）。
    assert!(super::is_degenerate_giveup(&format!(
        "  {}  ",
        super::DEGENERATE_GIVEUP_NOTICE
    )));
    // 非命中：正常交付正文（首段不是通知）。
    assert!(!super::is_degenerate_giveup("正常交付：修改完成"));
    // 非命中：通知文本只出现在后面的持有段（合成恒通知在最前，
    // 首段不是通知 = 不是 GiveUp 终局）。
    assert!(!super::is_degenerate_giveup(&format!(
        "正常交付\n\n---\n\n{}",
        super::DEGENERATE_GIVEUP_NOTICE
    )));
}

/// （2026-12-24 配套）六词自报桥对合成文本的段感知：自报是最后一轮
/// 响应，落在尾段——tail 取「最后一个自报段到串尾」，classify 按
/// strip_prefix 命中类别。
#[test]
fn test_classify_worker_failure_composed_tail() {
    // 自报在尾段：status.0 = worker_failure_tail.trim_start()（生产形态）。
    let result = "已完成的中间结论\n\n---\n\n失败类别：环境缺失 构建机无 cargo 且无网络";
    let tail = nemesis_agent::held_text::tail_from_last_segment_starting_with(
        result,
        super::FAILURE_REPORT_PREFIX,
    )
    .expect("自报段应命中");
    assert_eq!(
        super::classify_terminal_failure("error", tail.trim_start(), ""),
        Some("environmental")
    );
    // 无持有（无分隔符）：tail = 整串，与旧 starts_with 同口径。
    let plain = "失败类别：超时 30 分钟墙钟内构建未完成";
    let tail = nemesis_agent::held_text::tail_from_last_segment_starting_with(
        plain,
        super::FAILURE_REPORT_PREFIX,
    )
    .unwrap();
    assert_eq!(
        super::classify_terminal_failure("error", tail.trim_start(), ""),
        Some("llm_timeout")
    );
    // 自报不在任何段首（模型把类别词写进正文中间）不误判。
    assert!(
        nemesis_agent::held_text::tail_from_last_segment_starting_with(
            "结论：不符合失败类别：超时 的定义",
            super::FAILURE_REPORT_PREFIX,
        )
        .is_none()
    );
}

/// （2026-12-24 配套）exec 兜底环境词臂只扫首段：合成响应的持有段
/// （历史轮正文）含环境词噪声不得污染本轮分类。
#[test]
fn test_classify_exec_fallback_probes_first_segment_only() {
    // 持有段带环境词、首段不带 → exec_failed（修复前整串扫描误判 environmental）。
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "本轮交付与预期不符，断言 count == 3 失败\n\n---\n\n历史轮输出 cargo: command not found",
            ""
        ),
        Some("exec_failed")
    );
    // 首段带环境词 → environmental（本口径不变）。
    assert_eq!(
        super::classify_terminal_failure(
            "error",
            "本轮执行 permission denied 写配置\n\n---\n\n历史轮正常输出",
            ""
        ),
        Some("environmental")
    );
    // Error 契约面不合成（first_segment = 原文同口径）。
    assert_eq!(
        super::classify_terminal_failure("error", "", "cargo: command not found"),
        Some("environmental")
    );
}

// ---------------------------------------------------------------------------
// 批3 安全拦截处置闭环：deny 证据扫描 + fail_class 置顶覆盖
// ---------------------------------------------------------------------------

/// deny 签名在 tool 轮 = 执行证据（deny 文本回灌对话是模型能看到它的前提）。
#[test]
fn test_history_saw_security_denial_tool_turn() {
    let history = vec![
        make_turn("user", "干活", vec![]),
        make_turn("assistant", "调工具", vec![]),
        make_turn(
            "tool",
            "⛔ SECURITY BLOCKED [layer:command|policy:deny_list] 命令被拒绝\nDo NOT retry the same call unchanged.",
            vec![],
        ),
        make_turn("assistant", "已按反馈改道，任务完成", vec![]),
    ];
    assert!(super::history_saw_security_denial(&history));
}

/// assistant/user 轮的引用不认：模型复述/告知用户的文本不算执行证据
/// （防「模型讨论 deny」误触发）。
#[test]
fn test_history_saw_security_denial_non_tool_turn_ignored() {
    let history = vec![
        make_turn(
            "assistant",
            "操作被拒绝：⛔ SECURITY BLOCKED [layer:command|policy:x]，已按您的意志跳过",
            vec![],
        ),
        make_turn("user", "好的，⛔ SECURITY BLOCKED 是什么意思？", vec![]),
    ];
    assert!(!super::history_saw_security_denial(&history));
}

/// 干净历史 / 空历史 = false（兼容不变）。
#[test]
fn test_history_saw_security_denial_clean_history() {
    assert!(!super::history_saw_security_denial(&[]));
    let clean = vec![
        make_turn("user", "干活", vec![]),
        make_turn("tool", "命令执行成功，退出码 0", vec![]),
        make_turn("assistant", "完成", vec![]),
    ];
    assert!(!super::history_saw_security_denial(&clean));
}

/// deny 证据置顶覆盖：error + deny 证据 → security_denied（优先于
/// ESCALATION_MARKER 系统前缀——deny 循环升级时两者同场，安全拦截归因
/// 必须赢，否则落 escalation 的换节点策略继续盲重派）。
#[test]
fn test_resolve_fail_class_denial_overrides_escalation() {
    let fc = super::resolve_fail_class(
        "error",
        &format!(
            "{}exec 在本任务中已 6 次报相同错误…",
            nemesis_agent::turn_guard::ESCALATION_MARKER
        ),
        "",
        true,
    );
    assert_eq!(fc, Some("security_denied"));
    // 六词自报桥同样被覆盖（系统逐字证据 > 模型自述）。
    let fc2 = super::resolve_fail_class("error", "失败类别：参数问题 改不动", "", true);
    assert_eq!(fc2, Some("security_denied"));
}

/// 无 deny 证据 = 既有分类链原样（兼容不变）；success + deny 证据 =
/// None（success-with-deny 温和报告路径不由 fail_class 承载，归 A 端
/// 评论扫描停车臂）。
#[test]
fn test_resolve_fail_class_without_denial_unchanged() {
    let fc = super::resolve_fail_class(
        "error",
        "",
        &format!(
            "{}exec 在本任务中已 6 次报相同错误…",
            nemesis_agent::turn_guard::ESCALATION_MARKER
        ),
        false,
    );
    assert_eq!(fc, Some("escalation"));
    assert_eq!(
        super::resolve_fail_class("success", "已交付", "", true),
        None,
        "success 回调不落 fail_class（既有语义）；deny 归 A 端停车臂"
    );
}

// ---------------------------------------------------------------------------
// （集群无人值守硬化）：重派入口拒接判定（session_budget_rejection）
// ---------------------------------------------------------------------------

/// 预算写入 config.json（session_token_budget 键；与 loop 侧 fresh-read
/// 同一真相源路径 `<home>/config.json`）。
fn write_budget_config(dir: &std::path::Path, budget: u64) {
    std::fs::write(
        dir.join("config.json"),
        format!(r#"{{"agents":{{"defaults":{{"session_token_budget":{budget}}}}}}}"#),
    )
    .unwrap();
}

/// 带用量的 RequestLog 行（口径 = 完整输入（prompt + cache_creation +
/// cache_read）+ output；creation/read 缺省 0，用例按需改字段）。
fn budget_usage_row(session_key: &str, input: i64, output: i64) -> nemesis_data::RequestLog {
    nemesis_data::RequestLog {
        id: 0,
        trace_id: format!("t-{session_key}-{input}-{output}"),
        model: "test-model".to_string(),
        provider_type: String::new(),
        input_tokens: input,
        output_tokens: output,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        total_cost_usd: 0.0,
        latency_ms: 1,
        status_code: 200,
        error_message: None,
        is_streaming: false,
        created_at: 0,
        pricing_model: String::new(),
        input_cost_usd: 0.0,
        output_cost_usd: 0.0,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: None,
        session_key: session_key.to_string(),
        reasoning_tokens: None,
    }
}

/// 预算关闭（0，默认）→ 恒放行，哪怕账面已爆表（不改现网行为）。
#[test]
fn test_budget_rejection_disabled_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent_loop = AgentLoop::new(Box::new(NullLlmProvider), make_test_config());
    write_budget_config(dir.path(), 0);
    agent_loop.set_config_path(dir.path().join("config.json"));
    let ds =
        std::sync::Arc::new(nemesis_data::DataStore::open(&dir.path().join("usage0.db")).unwrap());
    ds.insert_request_log(&budget_usage_row("sess-x", 999_999, 999_999))
        .unwrap();
    agent_loop.set_data_store(ds);
    assert_eq!(super::session_budget_rejection(&agent_loop, "sess-x"), None);
}

/// 超限 → Some（文案带 marker，classify 契约）；未超限 / 无 data store
/// → None（放行）。
#[test]
fn test_budget_rejection_trips_over_budget() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent_loop = AgentLoop::new(Box::new(NullLlmProvider), make_test_config());
    write_budget_config(dir.path(), 100);
    agent_loop.set_config_path(dir.path().join("config.json"));
    let ds =
        std::sync::Arc::new(nemesis_data::DataStore::open(&dir.path().join("usage.db")).unwrap());
    ds.insert_request_log(&budget_usage_row("sess-b1", 80, 30))
        .unwrap();
    agent_loop.set_data_store(ds);
    let notice =
        super::session_budget_rejection(&agent_loop, "sess-b1").expect("110/100 must reject");
    assert!(notice.starts_with(nemesis_agent::token_budget::SESSION_TOKEN_BUDGET_MARKER));
    // 未超限 → 放行。
    assert_eq!(
        super::session_budget_rejection(&agent_loop, "sess-b2"),
        None
    );
}

// =========================================================================
// wave_d：剩余缺口收口。覆盖 DiscussionInbox 失联臂、讨论通道关闭禁用臂、
// 出队取消、执行中取消（新任务 + 续行）、升级硬停与空交付（新任务 + 续行）、
// notify_task_started、deliver_files_back、用量提取、llm_rate_limit 分类。
//
// rpc 一律 RpcClient::new()：无 resolver → dispatch 首步「peer not found」
// 快速 Err——无网络、无端口、无悬挂，fire-and-forget 分支用真客户端走到。
// =========================================================================

mod wave_d {
    use super::*;
    use nemesis_agent::r#loop::{LlmMessage, LlmProvider, LlmResponse, Tool};
    use nemesis_agent::types::{ChatOptions, ToolDefinition};
    use nemesis_cluster::cluster_task::CancelOutcome;
    use nemesis_cluster::rpc::client::RpcClient;
    use nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // -- 脚手架 --------------------------------------------------------------

    fn d_config() -> AgentConfig {
        AgentConfig {
            model: "test-model".to_string(),
            system_prompt: Some("cluster wave-d".to_string()),
            system_prompt_split: None,
            max_turns: 4,
            tools: vec!["cluster_rpc".to_string()],
            ..Default::default()
        }
    }

    fn d_make_task(task_id: &str) -> ClusterTask {
        ClusterTask {
            task_id: task_id.to_string(),
            source: TaskSource {
                node_id: "node-b".to_string(),
                rpc_address: "127.0.0.1:9".to_string(),
                session_key: format!("sess-{task_id}"),
            },
            status: TaskStatus::Pending,
            content: "wave-d task".to_string(),
            conversation: None,
            waiting_for_task_id: None,
            waiting_tool_call_id: None,
            callback_result: None,
            required_profession: None,
            async_usage_stash: None,
            mandate: None,
            dispatch_generation: None,
            board_unattended: None,
            created_at: chrono::Local::now().to_rfc3339(),
        }
    }

    fn d_make_event(seq: i64) -> nemesis_types::cluster::DiscussionEvent {
        nemesis_types::cluster::DiscussionEvent {
            thread_kind: "issue".to_string(),
            thread_id: 7,
            thread_title: "wave-d thread".to_string(),
            messages: Vec::new(),
            event: "mention".to_string(),
            from_node: "node-master".to_string(),
            new_sender: "node-master".to_string(),
            sender_kind: "agent".to_string(),
            new_content: "@node-a ping".to_string(),
            new_at: 2,
            reply_to: Some(seq),
            max_turns_left: 3,
            seq,
        }
    }

    /// 放行闸：provider 进入等待前置 entered（供测试确定性等待「已挂起」），
    /// 测试置 release 放行。
    struct DGate {
        entered: AtomicBool,
        release: AtomicBool,
        /// 从第几次 chat 调用开始生效（0=新任务首轮；1=resume 轮，首轮放行）。
        gate_from: usize,
    }

    impl DGate {
        fn new(gate_from: usize) -> Arc<Self> {
            Arc::new(Self {
                entered: AtomicBool::new(false),
                release: AtomicBool::new(false),
                gate_from,
            })
        }
    }

    /// 可脚本化 provider：第 1 次调用返回 cluster_rpc tool_call（若有），
    /// 之后返回固定文本；gate 从 gate_from 次调用起挂起等放行。
    /// `tool_turn_text` = 工具轮随行叙述（BUG-20261207-031 桶观测通路：
    /// wave_d rig 无 ToolEventHook，tool_started 喂入不可用；非空叙述经
    /// emit_round_output → push_round_output 落桶——生产喂入路径之一）。
    struct DScriptedProvider {
        first_tool_call: Option<ToolCallInfo>,
        final_text: String,
        tool_turn_text: String,
        calls: AtomicUsize,
        gate: Option<Arc<DGate>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for DScriptedProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<ChatOptions>,
            _tools: Vec<ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = &self.gate
                && n >= gate.gate_from
            {
                gate.entered.store(true, Ordering::SeqCst);
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                while !gate.release.load(Ordering::SeqCst) {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "gate not released within 15s"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
            if n == 0 && self.first_tool_call.is_some() {
                return Ok(LlmResponse {
                    finish_reason: None,
                    escalated_to: None,
                    content: self.tool_turn_text.clone(),
                    tool_calls: vec![self.first_tool_call.clone().unwrap()],
                    finished: false,
                    reasoning_content: None,
                    usage: None,
                    raw_request_body: None,
                    raw_response_body: None,
                });
            }
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: self.final_text.clone(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    /// 假 cluster_rpc 工具：返回 __CLUSTER_ASYNC__ 标记驱动异步挂起。
    struct DAsyncRpcTool;

    #[async_trait::async_trait]
    impl Tool for DAsyncRpcTool {
        async fn execute(
            &self,
            _args: &str,
            _context: &nemesis_agent::context::RequestContext,
        ) -> Result<String, String> {
            Ok("__CLUSTER_ASYNC__{\"task_id\":\"d-child\"}".to_string())
        }
    }

    /// 无语义回声工具（BUG-20261207-031 桶观测）：snapshot_json 对空桶
    /// （尚无任何轮）返回 None——直答 turn 造不出可见桶。wave_d rig 无
    /// ToolEventHook（tool_started 喂入不可用），桶非空靠工具轮随行叙述
    /// （emit_round_output → push_round_output，生产喂入路径之一）；
    /// 本工具只负责把 turn 变成多步（final 在放行后才到）。
    struct DEchoTool;

    #[async_trait::async_trait]
    impl Tool for DEchoTool {
        async fn execute(
            &self,
            args: &str,
            _context: &nemesis_agent::context::RequestContext,
        ) -> Result<String, String> {
            Ok(format!("echo: {args}"))
        }
    }

    /// 录制型 persister（wave_d 自持）。
    struct DPersister {
        set_result_calls: std::sync::Mutex<Vec<(String, String, String, String)>>,
    }

    impl DPersister {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                set_result_calls: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    impl TaskResultPersister for DPersister {
        fn set_running(&self, _task_id: &str, _source_node: &str) {}
        fn set_result(
            &self,
            task_id: &str,
            status: &str,
            response: &str,
            error: &str,
            _source_node: &str,
        ) -> Result<(), String> {
            self.set_result_calls.lock().unwrap().push((
                task_id.to_string(),
                status.to_string(),
                response.to_string(),
                error.to_string(),
            ));
            Ok(())
        }
        fn delete(&self, _task_id: &str) -> Result<(), String> {
            Ok(())
        }
    }

    struct DRig {
        task_list: Arc<ClusterTaskList>,
        work_queue: Arc<ClusterWorkQueue>,
        shutdown_tx: tokio::sync::broadcast::Sender<()>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl DRig {
        async fn stop(self) {
            let _ = self.shutdown_tx.send(());
            let _ = self.handle.await;
        }
    }

    fn d_spawn_rig(
        agent_loop: AgentLoop,
        config: AgentConfig,
        data_dir: &std::path::Path,
        persister: Option<Arc<dyn TaskResultPersister>>,
        rpc_client: Option<Arc<RpcClient>>,
        discussion_rx: Option<
            tokio::sync::mpsc::UnboundedReceiver<nemesis_types::cluster::DiscussionEvent>,
        >,
    ) -> DRig {
        d_spawn_rig_keep(
            Arc::new(agent_loop),
            config,
            data_dir,
            persister,
            rpc_client,
            discussion_rx,
        )
        .0
    }

    /// 同 [`d_spawn_rig`] 但接收 Arc 并把 loop 句柄还给调用方——观测
    /// work_timeline 桶等 loop 内部态（BUG-20261207-031 回归锁）。
    fn d_spawn_rig_keep(
        agent_loop: Arc<AgentLoop>,
        config: AgentConfig,
        data_dir: &std::path::Path,
        persister: Option<Arc<dyn TaskResultPersister>>,
        rpc_client: Option<Arc<RpcClient>>,
        discussion_rx: Option<
            tokio::sync::mpsc::UnboundedReceiver<nemesis_types::cluster::DiscussionEvent>,
        >,
    ) -> (DRig, Arc<AgentLoop>) {
        let task_list = Arc::new(ClusterTaskList::new(data_dir));
        let work_queue = Arc::new(ClusterWorkQueue::new(8));
        let (shutdown_tx, shutdown_rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(cluster_agent_loop(
            agent_loop.clone(),
            config,
            work_queue.clone(),
            task_list.clone(),
            rpc_client,
            None,
            persister,
            discussion_rx,
            "test-node".to_string(),
            None, // 无回帖失败注记（B.3 失败可见专属用例自行传入）
            shutdown_rx,
        ));
        (
            DRig {
                task_list,
                work_queue,
                shutdown_tx,
                handle,
            },
            agent_loop,
        )
    }

    async fn d_wait_until(deadline_ms: u64, f: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(deadline_ms);
        while !f() {
            assert!(
                std::time::Instant::now() < deadline,
                "condition not met within {deadline_ms}ms"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    fn plain_provider(final_text: &str) -> DScriptedProvider {
        DScriptedProvider {
            first_tool_call: None,
            final_text: final_text.to_string(),
            tool_turn_text: String::new(),
            calls: AtomicUsize::new(0),
            gate: None,
        }
    }

    // -- DiscussionInbox（模块头 Default / send 失联臂） ---------------------

    /// default() = new()：无活跃 loop → send 诚实报「cluster stopped」。
    #[test]
    fn inbox_without_sender_reports_cluster_stopped() {
        let inbox = crate::cluster::cluster_agent::DiscussionInbox::default();
        let err = inbox.send(d_make_event(1)).unwrap_err();
        assert!(err.contains("no active cluster agent loop"), "err={err}");
    }

    /// 接收端 dropped（loop 刚退出）→ send 诚实报「channel closed」，
    /// 不缓存不过期。
    #[test]
    fn inbox_send_after_receiver_dropped_reports_channel_closed() {
        let inbox = crate::cluster::cluster_agent::DiscussionInbox::new();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        inbox.set_sender(tx);
        drop(rx);
        let err = inbox.send(d_make_event(2)).unwrap_err();
        assert!(err.contains("discussion channel closed"), "err={err}");
    }

    // -- 讨论通道关闭 → 禁用第三臂，loop 存活 --------------------------------

    /// stop/start 周期：旧通道关闭 → recv None → 臂禁用（置 None 防自旋），
    /// 后续任务仍被正常消费。
    #[tokio::test]
    async fn discussion_channel_closed_disables_arm_and_loop_survives() {
        let tmp = tempfile::tempdir().unwrap();
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let rig = d_spawn_rig(
            AgentLoop::new(Box::new(plain_provider("done")), d_config()),
            d_config(),
            tmp.path(),
            None,
            None,
            Some(rx),
        );
        // 关闭通道：loop 下一次 select 轮 recv None → 禁用该臂。
        drop(_tx);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        rig.task_list.create_task(d_make_task("t-d-disc-close"));
        rig.work_queue.submit("t-d-disc-close".to_string()).unwrap();
        d_wait_until(10_000, || {
            rig.task_list.get_task("t-d-disc-close").is_none()
        })
        .await;
        rig.stop().await;
    }

    // -- 出队取消（排队期间 task_cancel 下行） -------------------------------

    /// Cancelled 任务出队 → 不执行，直接 error("cancelled") 回调回收。
    #[tokio::test]
    async fn cancelled_task_dequeued_is_dropped_with_error_callback() {
        let tmp = tempfile::tempdir().unwrap();
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            AgentLoop::new(Box::new(plain_provider("unused")), d_config()),
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        let mut task = d_make_task("t-d-deq-cancel");
        task.status = TaskStatus::Cancelled;
        rig.task_list.create_task(task);
        rig.work_queue.submit("t-d-deq-cancel".to_string()).unwrap();

        d_wait_until(10_000, || {
            rig.task_list.get_task("t-d-deq-cancel").is_none()
        })
        .await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].0, "t-d-deq-cancel");
        assert_eq!(calls[0].1, "error");
        assert_eq!(calls[0].2, "");
        assert_eq!(calls[0].3, "cancelled");
    }

    // -- 执行中取消（per-task cancel token） ---------------------------

    /// 新任务执行窗口内 cancel_task → token 打断 → error("cancelled") 回调，
    /// 不走成功交付路径。
    #[tokio::test]
    async fn task_cancelled_mid_execution_reports_cancelled_error() {
        let tmp = tempfile::tempdir().unwrap();
        let gate = DGate::new(0);
        let provider = DScriptedProvider {
            first_tool_call: None,
            final_text: "late".to_string(),
            tool_turn_text: String::new(),
            calls: AtomicUsize::new(0),
            gate: Some(gate.clone()),
        };
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            AgentLoop::new(Box::new(provider), d_config()),
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-mid-cancel"));
        rig.work_queue.submit("t-d-mid-cancel".to_string()).unwrap();
        // 等 LLM 调用真正挂起（cancel token 已注册）再取消——防「注册前取消」
        // 竞态把用例变成普通成功路径。
        d_wait_until(10_000, || gate.entered.load(Ordering::SeqCst)).await;
        assert!(matches!(
            rig.task_list.cancel_task("t-d-mid-cancel"),
            CancelOutcome::RunningCancelled
        ));
        gate.release.store(true, Ordering::SeqCst);

        d_wait_until(10_000, || {
            rig.task_list.get_task("t-d-mid-cancel").is_none()
        })
        .await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].1, "error");
        assert_eq!(calls[0].2, "");
        assert_eq!(calls[0].3, "cancelled");
    }

    /// 续行执行窗口内 cancel_task → 同款 error("cancelled") 回调（560-578）。
    #[tokio::test]
    async fn resumed_task_cancelled_mid_execution_reports_cancelled_error() {
        let tmp = tempfile::tempdir().unwrap();
        // 首轮两击放行（n=0 返回 cluster_rpc tool_call、工具执行后 n=1 返回
        // 续答文本收尾 → is_async_done 异步挂起——首轮共消耗两次 provider
        // 调用，resume_escalation 同款流程可证），resume 轮（n=2）挂起。
        let gate = DGate::new(2);
        let provider = DScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc-d-rc".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: "late-resume".to_string(),
            tool_turn_text: String::new(),
            calls: AtomicUsize::new(0),
            gate: Some(gate.clone()),
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), d_config());
        agent_loop.register_tool("cluster_rpc".to_string(), Box::new(DAsyncRpcTool));
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            agent_loop,
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-res-cancel"));
        rig.work_queue.submit("t-d-res-cancel".to_string()).unwrap();
        // exec 异步挂起。
        d_wait_until(10_000, || {
            matches!(
                rig.task_list.get_task("t-d-res-cancel").map(|t| t.status),
                Some(TaskStatus::WaitingRemote)
            )
        })
        .await;
        // 注入回调 → 重新入队 → resume 轮 LLM 挂起。
        rig.task_list
            .inject_callback("t-d-res-cancel", "remote answer")
            .expect("inject_callback should succeed");
        rig.work_queue.submit("t-d-res-cancel".to_string()).unwrap();
        d_wait_until(10_000, || gate.entered.load(Ordering::SeqCst)).await;
        assert!(matches!(
            rig.task_list.cancel_task("t-d-res-cancel"),
            CancelOutcome::RunningCancelled
        ));
        gate.release.store(true, Ordering::SeqCst);

        d_wait_until(10_000, || {
            rig.task_list.get_task("t-d-res-cancel").is_none()
        })
        .await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].1, "error");
        assert_eq!(calls[0].2, "");
        assert_eq!(calls[0].3, "cancelled");
    }

    // -- 升级硬停 / 空交付（P2A 终态改判） --------------------------------

    /// 新任务 Done 终止但文本带 ESCALATION_MARKER → error 回调（交付=完整
    /// 停止告知文本），A 端据此转人工。
    #[tokio::test]
    async fn escalation_done_text_is_reported_as_error() {
        let tmp = tempfile::tempdir().unwrap();
        let marker_text = format!("{ESCALATION_MARKER}反复出现同一失败");
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            AgentLoop::new(Box::new(plain_provider(&marker_text)), d_config()),
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-esc"));
        rig.work_queue.submit("t-d-esc".to_string()).unwrap();
        d_wait_until(10_000, || rig.task_list.get_task("t-d-esc").is_none()).await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].1, "error");
        assert_eq!(calls[0].2, marker_text, "交付=完整停止告知文本");
        assert_eq!(calls[0].3, marker_text);
    }

    /// 新任务 turn 正常结束但无交付文本 → error（empty_result 文案）。
    #[tokio::test]
    async fn empty_final_text_is_reported_as_empty_result_error() {
        let tmp = tempfile::tempdir().unwrap();
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            AgentLoop::new(Box::new(plain_provider("  \n")), d_config()),
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-empty"));
        rig.work_queue.submit("t-d-empty".to_string()).unwrap();
        d_wait_until(10_000, || rig.task_list.get_task("t-d-empty").is_none()).await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].1, "error");
        assert_eq!(calls[0].2, "");
        assert!(
            calls[0].3.starts_with("worker 返回空结果") && calls[0].3.contains("turn 正常结束"),
            "err={}",
            calls[0].3
        );
    }

    /// 续行轮升级硬停 → 同款 error 改判（618-628）。
    #[tokio::test]
    async fn resume_escalation_text_is_reported_as_error() {
        let tmp = tempfile::tempdir().unwrap();
        let marker_text = format!("{ESCALATION_MARKER}resume-loop");
        let provider = DScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc-d-re".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: marker_text.clone(),
            tool_turn_text: String::new(),
            calls: AtomicUsize::new(0),
            gate: None,
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), d_config());
        agent_loop.register_tool("cluster_rpc".to_string(), Box::new(DAsyncRpcTool));
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            agent_loop,
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-res-esc"));
        rig.work_queue.submit("t-d-res-esc".to_string()).unwrap();
        d_wait_until(10_000, || {
            matches!(
                rig.task_list.get_task("t-d-res-esc").map(|t| t.status),
                Some(TaskStatus::WaitingRemote)
            )
        })
        .await;
        rig.task_list
            .inject_callback("t-d-res-esc", "answer")
            .expect("inject_callback should succeed");
        rig.work_queue.submit("t-d-res-esc".to_string()).unwrap();
        d_wait_until(10_000, || rig.task_list.get_task("t-d-res-esc").is_none()).await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].1, "error");
        assert_eq!(calls[0].2, marker_text);
    }

    /// 续行轮空交付 → error（续行版 empty_result 文案）。
    #[tokio::test]
    async fn resume_empty_final_text_is_reported_as_empty_result_error() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = DScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc-d-rz".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: "  ".to_string(),
            tool_turn_text: String::new(),
            calls: AtomicUsize::new(0),
            gate: None,
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), d_config());
        agent_loop.register_tool("cluster_rpc".to_string(), Box::new(DAsyncRpcTool));
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            agent_loop,
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-res-empty"));
        rig.work_queue.submit("t-d-res-empty".to_string()).unwrap();
        d_wait_until(10_000, || {
            matches!(
                rig.task_list.get_task("t-d-res-empty").map(|t| t.status),
                Some(TaskStatus::WaitingRemote)
            )
        })
        .await;
        rig.task_list
            .inject_callback("t-d-res-empty", "answer")
            .expect("inject_callback should succeed");
        rig.work_queue.submit("t-d-res-empty".to_string()).unwrap();
        d_wait_until(10_000, || rig.task_list.get_task("t-d-res-empty").is_none()).await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].1, "error");
        assert_eq!(calls[0].2, "");
        assert!(
            calls[0].3.starts_with("worker 返回空结果") && calls[0].3.contains("续行"),
            "err={}",
            calls[0].3
        );
    }

    // -- BUG-20261207-030 六词失败纪律桥（端到端可达性） --------------------

    /// worker 按契约自报失败（最终回复首行 `失败类别：…`）→ B 端改判 error
    /// 回调（error 槽 = 自报文本）→ 词→类桥可达（environmental）。此前契约
    /// 自报恒以 Done 终结 → success 回调 → 桥死路径（A 端把失败上报当成功
    /// 交付评审、重派策略拿不到类别信号）。
    #[tokio::test]
    async fn worker_failure_self_report_is_reclassified_as_error() {
        let tmp = tempfile::tempdir().unwrap();
        let report_text = "失败类别：环境缺失 cargo 不可用，系统无 cargo 且无网络装配条件";
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            AgentLoop::new(Box::new(plain_provider(report_text)), d_config()),
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-failrep"));
        rig.work_queue.submit("t-d-failrep".to_string()).unwrap();
        d_wait_until(10_000, || rig.task_list.get_task("t-d-failrep").is_none()).await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].1, "error", "契约自报必须改判 error 而非 success");
        assert_eq!(calls[0].2, report_text, "response=原始最终文本");
        assert_eq!(calls[0].3, report_text, "error 槽=自报文本（词→类桥输入）");
        // 桥全链：对回调形态跑 classify → 命中 environmental（A 端重派策略
        // 的实际输入）。
        assert_eq!(
            super::classify_terminal_failure("error", &calls[0].2, &calls[0].3),
            Some("environmental")
        );
    }

    /// 负例控制：普通成功交付仍走 success（改判臂不误伤正常交付）。
    #[tokio::test]
    async fn normal_delivery_text_still_reports_success() {
        let tmp = tempfile::tempdir().unwrap();
        let delivery_text = "任务完成：已实现功能并通过验证";
        let persister = DPersister::new();
        let rig = d_spawn_rig(
            AgentLoop::new(Box::new(plain_provider(delivery_text)), d_config()),
            d_config(),
            tmp.path(),
            Some(persister.clone()),
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-succ-ctrl"));
        rig.work_queue.submit("t-d-succ-ctrl".to_string()).unwrap();
        d_wait_until(10_000, || rig.task_list.get_task("t-d-succ-ctrl").is_none()).await;
        rig.stop().await;

        let calls = persister.set_result_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "calls={calls:?}");
        assert_eq!(calls[0].1, "success");
        assert_eq!(calls[0].2, delivery_text);
        assert_eq!(calls[0].3, "");
    }

    // -- BUG-20261207-031 work 时间线桶收口 ---------------------------------

    /// 新任务臂：run_llm_loop 只 begin 不 finish，B 端此前不取桶 → 桶残留
    /// 到进程结束（cluster_rpc:* 会话 dashboard 恒显幽灵「进行中」时间线）。
    /// 锁：执行窗口内桶在场（先走一轮工具批次让桶非空——snapshot_json 对
    /// 空桶返回 None，直答 turn 无观测对象）→ 任务完结后桶被 finish 取走。
    #[tokio::test]
    async fn new_task_work_timeline_bucket_taken_after_completion() {
        let tmp = tempfile::tempdir().unwrap();
        // n=0 返回带叙述的工具调用（叙述经 emit_round_output 落桶）、
        // 工具执行后 n=1 挂闸。
        let gate = DGate::new(1);
        let provider = DScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc-d-bucket".to_string(),
                name: "echo_probe".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: "交付完成".to_string(),
            // 工具轮随行叙述——rig 无 ToolEventHook（tool_started 喂入不可
            // 用），非空叙述经 emit_round_output → push_round_output 落桶
            // （生产喂入路径之一），桶对 snapshot_json 可观测。
            tool_turn_text: "先探测环境。".to_string(),
            calls: AtomicUsize::new(0),
            gate: Some(gate.clone()),
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), d_config());
        agent_loop.register_tool("echo_probe".to_string(), Box::new(DEchoTool));
        let (rig, loop_handle) = d_spawn_rig_keep(
            Arc::new(agent_loop),
            d_config(),
            tmp.path(),
            None,
            None,
            None,
        );

        rig.task_list.create_task(d_make_task("t-d-bucket-new"));
        rig.work_queue.submit("t-d-bucket-new".to_string()).unwrap();
        // 第二次 LLM 调用挂起 = begin + 工具轮已落 → 桶非空在场。
        d_wait_until(10_000, || gate.entered.load(Ordering::SeqCst)).await;
        assert!(
            loop_handle
                .current_work_timeline("sess-t-d-bucket-new")
                .is_some(),
            "执行窗口内 work 桶应在场"
        );
        gate.release.store(true, Ordering::SeqCst);

        d_wait_until(10_000, || {
            rig.task_list.get_task("t-d-bucket-new").is_none()
        })
        .await;
        rig.stop().await;
        assert!(
            loop_handle
                .current_work_timeline("sess-t-d-bucket-new")
                .is_none(),
            "任务完结后 work 桶应被 finish 取走（BUG-20261207-031）"
        );
    }

    /// 讨论臂：board:discussion:* 桶同样收口（讨论没有任务完结信号，
    /// 以桶收口本身为完成信号——finish 在 run 返回后、回帖前）。同款
    /// 工具轮先行让桶非空。
    #[tokio::test]
    async fn discussion_round_work_timeline_bucket_taken_after_round() {
        let tmp = tempfile::tempdir().unwrap();
        let gate = DGate::new(1);
        let provider = DScriptedProvider {
            first_tool_call: Some(ToolCallInfo {
                id: "tc-d-bucket-disc".to_string(),
                name: "echo_probe".to_string(),
                arguments: "{}".to_string(),
            }),
            final_text: "我的结论：先看日志。".to_string(), // 非空非 [SILENT] → 走回帖
            // 工具轮随行叙述——同上，emit 路径落桶让 snapshot 可观测。
            tool_turn_text: "先查讨论上下文。".to_string(),
            calls: AtomicUsize::new(0),
            gate: Some(gate.clone()),
        };
        let mut agent_loop = AgentLoop::new(Box::new(provider), d_config());
        agent_loop.register_tool("echo_probe".to_string(), Box::new(DEchoTool));
        let (event_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (rig, loop_handle) = d_spawn_rig_keep(
            Arc::new(agent_loop),
            d_config(),
            tmp.path(),
            None,
            None,
            Some(rx),
        );

        event_tx.send(d_make_event(1)).unwrap();
        // 第二次 LLM 调用挂起 = begin + 工具轮已落 → 桶非空在场。
        d_wait_until(10_000, || gate.entered.load(Ordering::SeqCst)).await;
        assert!(
            loop_handle
                .current_work_timeline("board:discussion:issue:7")
                .is_some(),
            "讨论窗口内 work 桶应在场"
        );
        gate.release.store(true, Ordering::SeqCst);

        // 回帖 rpc=None 诚实降级；finish 先于回帖，以桶收口为完成信号。
        d_wait_until(10_000, || {
            loop_handle
                .current_work_timeline("board:discussion:issue:7")
                .is_none()
        })
        .await;
        rig.stop().await;
    }

    // -- 出队开跑上报 ----------------------------------------------------

    /// notify_task_started fire-and-forget：无 resolver 客户端 call 快速 Err
    /// → debug 跳过；None 客户端直接返回。不炸不悬挂。
    #[tokio::test]
    async fn notify_task_started_tolerates_rpc_failure() {
        let rpc = Arc::new(RpcClient::new());
        let task = d_make_task("t-d-notify");
        notify_task_started(Some(rpc.as_ref()), &task, "test-node").await;
        notify_task_started(None, &task, "test-node").await;
    }

    // -- deliver_files_back（成功交付文件回传） ------------------------------

    /// 反引号路径解析：存在文件收（base64 组包）、不存在/目录跳过、重复去重；
    /// RPC Err 诚实降级（debug 日志 + 内联源码兜底）。rpc=None 解析后跳过。
    /// 解析结果强制过工作区围栏（BUG-20261129-049）：界外路径跳过。
    #[tokio::test]
    async fn deliver_files_parses_paths_and_degrades_on_rpc_error() {
        let tmp = tempfile::tempdir().unwrap();
        let file_a = tmp.path().join("fix_a.txt");
        std::fs::write(&file_a, b"patch").unwrap();
        let dir_b = tmp.path().join("sub");
        std::fs::create_dir_all(&dir_b).unwrap();

        let text = format!(
            "改动文件：\n- `{a}`\n- `{missing}`\n- `{dir}`\n- `{a}`\n",
            a = file_a.display(),
            missing = tmp.path().join("missing.bin").display(),
            dir = dir_b.display(),
        );

        // rpc=None：解析后诚实跳过（无客户端臂；rpc 闸先于围栏闸）。
        let task = d_make_task("t-d-df-none");
        deliver_files_back(None, &task, "test-node", &text, None, None).await;

        // rpc 有（无 resolver → call 快速 Err）→ 组包 + Err 降级臂
        // （ws=tmp：反引号里全是 tmp 内绝对路径，围栏内放行）。
        let rpc = Arc::new(RpcClient::new());
        let task = d_make_task("t-d-df-err");
        deliver_files_back(
            Some(rpc.as_ref()),
            &task,
            "test-node",
            &text,
            None,
            Some(tmp.path()),
        )
        .await;
    }

    /// 相对路径按 path_base 解析（根修：档案管线交付清单是
    /// 工作副本根相对形态，此前按进程 cwd 读=全部落空）；无 path_base 回落
    /// workspace root（BUG-20261129-049：cwd 相对读盘面移除，与文件工具
    /// 相对路径解析同源）。
    #[tokio::test]
    async fn deliver_files_resolves_relative_paths_against_path_base() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("records");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("report.md"), b"body").unwrap();

        // 相对路径 + base=tmp + ws=tmp → 命中（组包进 files；rpc Err 降级不炸）。
        let rpc = Arc::new(RpcClient::new());
        let task = d_make_task("t-d-df-rel");
        deliver_files_back(
            Some(rpc.as_ref()),
            &task,
            "test-node",
            "改动文件：\n- `records/report.md`\n",
            Some(tmp.path()),
            Some(tmp.path()),
        )
        .await;

        // 同一相对路径 + base=None + ws=tmp → 回落 workspace root 命中
        // 同一文件（不再按 cwd 读；组包后 rpc Err 降级，不 panic）。
        let task = d_make_task("t-d-df-rel-nobase");
        deliver_files_back(
            Some(rpc.as_ref()),
            &task,
            "test-node",
            "改动文件：\n- `records/report.md`\n",
            None,
            Some(tmp.path()),
        )
        .await;
    }

    /// 交付文本无路径形态片段 → 解析为空提前返回，不触 RPC。
    #[tokio::test]
    async fn deliver_files_without_paths_returns_early() {
        let rpc = Arc::new(RpcClient::new());
        let task = d_make_task("t-d-df-empty");
        deliver_files_back(
            Some(rpc.as_ref()),
            &task,
            "test-node",
            "纯文本交付：没有可解析的路径片段",
            None,
            None,
        )
        .await;
    }

    // -- 二期用量提取 -----------------------------------------------------

    /// 装配 data_store → 差值提取 Some（空库全零）；未装配 → 诚实 None。
    #[tokio::test]
    async fn task_usage_extracted_from_data_store_delta() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("usage.db");
        let ds = Arc::new(nemesis_data::DataStore::open(&db).unwrap());
        let mut agent_loop = AgentLoop::new(Box::new(plain_provider("u")), d_config());
        agent_loop.set_data_store(ds);

        let before = snapshot_session_usage(&agent_loop, "sess-u1");
        assert_eq!(before.requests, 0);
        let usage =
            extract_task_usage(&agent_loop, "sess-u1", &before).expect("data_store 已装配 → Some");
        assert_eq!(usage["requests"], serde_json::json!(0));
        assert_eq!(usage["input_tokens"], serde_json::json!(0));
        assert_eq!(usage["output_tokens"], serde_json::json!(0));
        assert_eq!(usage["cost_usd"], serde_json::json!(0.0));

        let bare = AgentLoop::new(Box::new(plain_provider("u")), d_config());
        assert!(extract_task_usage(&bare, "sess-u1", &before).is_none());
    }

    // -- 讨论 post / send_nb_bus RPC 失败臂 ----------------------------------

    /// 日志捕获（thread-local subscriber；空回复丢弃臂
    /// 的名字承诺 dropped_before_post，需要真断言丢弃日志）。
    fn capture_logs_to_buf() -> (
        tracing::subscriber::DefaultGuard,
        std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    ) {
        struct SharedBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer_buf = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || SharedBuf(writer_buf.clone()))
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        (guard, buf)
    }

    /// 空回复：post 前被丢弃，不触 RPC、不炸（丢弃日志可）。
    /// 实证：whitespace provider 走退化重试梯后返回**非空**
    /// notice，空回复丢弃臂从未执行（双重空洞）。改用恒 Err provider——
    /// loop 以 Error 事件收尾、无 Done → extract_final_message 得空串，
    /// 真正走进丢弃臂。
    #[tokio::test]
    async fn discussion_empty_reply_dropped_before_post() {
        struct AlwaysErrProvider;
        #[async_trait::async_trait]
        impl LlmProvider for AlwaysErrProvider {
            async fn chat(
                &self,
                _model: &str,
                _messages: Vec<LlmMessage>,
                _options: Option<nemesis_agent::types::ChatOptions>,
                _tools: Vec<nemesis_agent::types::ToolDefinition>,
            ) -> Result<LlmResponse, String> {
                Err("s9-empty-arm: provider unavailable".to_string())
            }
        }

        let (_guard, buf) = capture_logs_to_buf();
        let agent_loop = AgentLoop::new(Box::new(AlwaysErrProvider), d_config());
        let event = d_make_event(1);
        handle_discussion(&agent_loop, &d_config(), None, None, "node-a", None, &event).await;
        // 名字承诺 dropped_before_post——丢弃闸或日志臂回归时此处红。
        let captured = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(
            captured.contains("Discussion round produced empty reply, dropping"),
            "空回复必须在 post 前被丢弃并记录\n--- captured ---\n{captured}"
        );
    }

    /// 正文回复 + RPC 失败（无 resolver 快速 Err）→ post Err 臂诚实 warn、
    /// 单次尝试不重试；send_nb_bus 错误映射「nb_bus rpc to {target}: …」。
    #[tokio::test]
    async fn discussion_reply_delivery_failure_is_honest_no_retry() {
        let agent_loop =
            AgentLoop::new(Box::new(plain_provider("我的结论：先看日志。")), d_config());
        let event = d_make_event(2);
        let rpc = Arc::new(RpcClient::new());
        handle_discussion(
            &agent_loop,
            &d_config(),
            Some(rpc.as_ref()),
            None,
            "node-a",
            None,
            &event,
        )
        .await;

        // send_nb_bus 直测：Err 映射带目标节点名。
        let payload = build_comment_post_envelope("node-a", &event, "x");
        let err = send_nb_bus(rpc.as_ref(), "node-a", "node-master", payload)
            .await
            .unwrap_err();
        assert!(err.contains("nb_bus rpc to node-master"), "err={err}");
    }

    // -- 终态失败分类补漏（llm_rate_limit 限流形态单列） ----------------------

    /// 「rate limited」/「429」→ llm_rate_limit。
    #[test]
    fn test_classify_llm_rate_limit_variants() {
        assert_eq!(
            super::classify_terminal_failure("error", "", "Error: upstream rate limited"),
            Some("llm_rate_limit")
        );
        assert_eq!(
            super::classify_terminal_failure("error", "", "Error: HTTP 429 Too Many Requests"),
            Some("llm_rate_limit")
        );
    }
}

// ---------------------------------------------------------------------------
// 职能渲染（集群专业职能框架：task_system_prompt / load_profession_assets）
// ---------------------------------------------------------------------------

fn prof_task(slug: Option<&str>) -> ClusterTask {
    ClusterTask {
        task_id: "t-prof".into(),
        source: TaskSource {
            node_id: "node-a".into(),
            rpc_address: "127.0.0.1:21949".into(),
            session_key: "cluster_rpc:node-a/chat-1".into(),
        },
        status: TaskStatus::Pending,
        content: "do work".into(),
        conversation: None,
        waiting_for_task_id: None,
        waiting_tool_call_id: None,
        callback_result: None,
        required_profession: slug.map(str::to_string),
        async_usage_stash: None,
        mandate: None,
        dispatch_generation: None,
        board_unattended: None,
        created_at: chrono::Local::now().to_rfc3339(),
    }
}

#[test]
fn task_prompt_no_profession_keeps_prefix_unchanged() {
    let agent_loop = make_loop_without_session_store();
    // 标准有效性闸批 1：无职能子单也注入宿主环境事实段（非职能任务同样
    // 按宿主能力执行判据）——稳定前缀本身字节不变（prompt cache 契约），
    // 环境段以分隔符追加、职能契约缺席。
    let cfg = super::task_system_prompt(&make_test_config(), &agent_loop, &prof_task(None));
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    assert!(prompt.starts_with("test\n\n---\n\n"), "{prompt}");
    assert!(prompt.contains("# 宿主执行环境事实"), "{prompt}");
    assert!(
        !prompt.contains("# 执行职能"),
        "无职能不得带职能契约：{prompt}"
    );
    // 空白 slug 同样走环境段注入路径（派发端理论不产生，防御臂）。
    let cfg = super::task_system_prompt(&make_test_config(), &agent_loop, &prof_task(Some("  ")));
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    assert!(prompt.starts_with("test\n\n---\n\n"), "{prompt}");
    assert!(prompt.contains("# 宿主执行环境事实"), "{prompt}");
    assert!(
        !prompt.contains("# 执行职能"),
        "空白 slug 不得带职能契约：{prompt}"
    );
}

#[test]
fn task_prompt_builtin_appends_contract_and_prefix_stays_stable() {
    let agent_loop = make_loop_without_session_store();
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("dev:cpp")),
    );
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    // 稳定前缀字节不变（prompt cache 断言），后缀以分隔符追加。
    assert!(prompt.starts_with("test\n\n---\n\n"), "{prompt}");
    // dev 契约 + dev:cpp 专业方法论都在。
    assert!(prompt.contains("# 执行职能：开发工程师"), "{prompt}");
    assert!(prompt.contains("专业方法论：C/C++"), "{prompt}");
    // 本节点未宣告（无 cluster 引用）→ fallback 诚实注记。
    assert!(prompt.contains("职能匹配降级"), "{prompt}");
    // 大小写归一：派发端手滑大写也命中内置目录。
    let cfg2 = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("DEV:CPP")),
    );
    assert!(
        cfg2.system_prompt
            .as_deref()
            .unwrap_or("")
            .contains("# 执行职能：开发工程师")
    );
}

#[test]
fn task_prompt_unknown_slug_gets_honest_block_never_empty() {
    let agent_loop = make_loop_without_session_store();
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("ghost:team")),
    );
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    assert!(prompt.starts_with("test\n\n---\n\n"), "{prompt}");
    assert!(prompt.contains("契约缺席"), "{prompt}");
    assert!(prompt.contains("通用执行纪律"), "{prompt}");
}

#[test]
fn task_prompt_declared_profession_suppresses_fallback_note() {
    let cluster = std::sync::Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig {
            node_id: "self-node".into(),
            bind_address: "127.0.0.1:0".into(),
            peers: vec![],
            node_name: String::new(),
        },
    ));
    cluster.set_professions(vec!["dev:cpp".into()]);
    let mut agent_loop = make_loop_without_session_store();
    agent_loop.set_cluster(cluster as std::sync::Arc<dyn std::any::Any + Send + Sync>);

    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("dev:cpp")),
    );
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    assert!(prompt.contains("# 执行职能：开发工程师"), "{prompt}");
    assert!(
        !prompt.contains("职能匹配降级"),
        "已宣告节点不该有 fallback 注记：{prompt}"
    );
}

#[test]
fn task_prompt_user_workspace_extension_loaded() {
    let tmp = tempfile::tempdir().unwrap();
    let prof_dir = tmp.path().join("cluster").join("professions").join("myfam");
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::fs::write(
        prof_dir.join("myspec.md"),
        "USER-CONTRACT-BODY 我方自研职能",
    )
    .unwrap();

    let agent_loop = make_loop_without_session_store();
    agent_loop.set_workspace_root(tmp.path().to_path_buf());

    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("myfam:myspec")),
    );
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    assert!(
        prompt.contains("USER-CONTRACT-BODY 我方自研职能"),
        "{prompt}"
    );
    // 未宣告 → fallback 注记照常在。
    assert!(prompt.contains("职能匹配降级"), "{prompt}");

    // 用户文件缺失/空白 → 未知臂（诚实注记，绝不空串）。
    let cfg2 = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("myfam:nofile")),
    );
    assert!(
        cfg2.system_prompt
            .as_deref()
            .unwrap_or("")
            .contains("契约缺席")
    );
}

#[test]
fn load_profession_assets_user_override_wins_over_builtin() {
    // 翻转：用户同名档案赢过内置，部署后可热改。
    let tmp = tempfile::tempdir().unwrap();
    let prof_dir = tmp.path().join("cluster").join("professions").join("dev");
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::fs::write(
        prof_dir.join("cpp.md"),
        "USER-OVERRIDE-WINS 自研 C/C++ 纪律",
    )
    .unwrap();

    let (contract, method) = super::load_profession_assets(Some(tmp.path()), "dev:cpp");
    let contract = contract.unwrap_or_default();
    assert!(
        contract.contains("USER-OVERRIDE-WINS 自研 C/C++ 纪律"),
        "用户档案应赢：{contract}"
    );
    assert!(
        !contract.contains("# 执行职能：开发工程师"),
        "内置契约正文应被遮蔽：{contract}"
    );
    // 方法论仍取内置（与角色契约正交的专业知识，见 load_profession_assets 契约注释）。
    assert!(method.unwrap_or_default().contains("专业方法论：C/C++"));

    // 删除用户文件即回内置（热改回滚链路）。
    std::fs::remove_file(prof_dir.join("cpp.md")).unwrap();
    let (contract, _) = super::load_profession_assets(Some(tmp.path()), "dev:cpp");
    assert!(
        contract
            .unwrap_or_default()
            .contains("# 执行职能：开发工程师")
    );
}

#[test]
fn load_profession_assets_bare_family_override_wins() {
    // 裸 family（无 spec 段）遮蔽：文件名 = family 名（product → product/product.md）。
    let tmp = tempfile::tempdir().unwrap();
    let prof_dir = tmp
        .path()
        .join("cluster")
        .join("professions")
        .join("product");
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::fs::write(prof_dir.join("product.md"), "PM-CUSTOM-CONTRACT").unwrap();

    let (contract, method) = super::load_profession_assets(Some(tmp.path()), "product");
    assert_eq!(contract.unwrap_or_default(), "PM-CUSTOM-CONTRACT");
    assert!(method.is_none(), "product 无内置方法论");

    // 空白用户文件不遮蔽（回内置）。
    std::fs::write(prof_dir.join("product.md"), "   \n").unwrap();
    let (contract, _) = super::load_profession_assets(Some(tmp.path()), "product");
    assert!(
        contract
            .unwrap_or_default()
            .contains("# 执行职能：产品经理"),
        "空白档案应回内置"
    );
}

#[test]
fn extract_base_annotation_finds_version_note() {
    use nemesis_prompts::professions::render::{BUILTIN_BASE_ANNOTATION, extract_base_annotation};
    // 内置契约自身携带注记（同步纪律的提取侧验证）。
    let contract = nemesis_prompts::professions::meta::find_builtin("product").unwrap();
    assert_eq!(
        extract_base_annotation(contract.contract),
        Some(BUILTIN_BASE_ANNOTATION)
    );
    // 未注记 → None（不猜）。
    assert_eq!(extract_base_annotation("没有任何注记的档案"), None);
    // 形态不完整不算注记。
    assert_eq!(extract_base_annotation("<!-- base: 缺右括号"), None);
}

#[test]
fn load_profession_assets_invalid_slug_never_touches_disk() {
    let tmp = tempfile::tempdir().unwrap();
    // 路径穿越形态：validate_slug 先拒，不拼路径不读盘。
    let (contract, method) = super::load_profession_assets(Some(tmp.path()), "../evil:pat");
    assert!(contract.is_none());
    assert!(method.is_none());
    // 大写/空格同样落非法臂。
    let (contract, _) = super::load_profession_assets(Some(tmp.path()), "My Fam");
    assert!(contract.is_none());
}

// ---------------------------------------------------------------------------
// 职能工具围栏（profession-capability-evolution）：
// 任务装配（task_system_prompt 写 cfg.tools）+ 讨论唤醒轮交集（discussion_
// tool_fence）。解析器单测在 nemesis-prompts professions/tests.rs，此处测
// 装配语义与开关。
// ---------------------------------------------------------------------------

fn expected_default_fence() -> Vec<String> {
    [
        "read_file",
        "list_dir",
        "file_exists",
        "grep",
        "git",
        "web_fetch",
        "web_search",
        "lsp",
        "write_file",
        "edit_file",
        "board_issue",
        "board_discuss",
        // sleep（有界等待：定稿单评审轮询）入围栏；与
        // nemesis-prompts professions/tests.rs 的 common 白名单同步。
        "sleep",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[test]
fn task_prompt_builtin_fence_sets_tools_and_strips_yaml() {
    let agent_loop = make_loop_without_session_store();
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("product")),
    );
    assert_eq!(
        cfg.tools,
        expected_default_fence(),
        "product 默认围栏 12 工具"
    );
    assert_eq!(
        cfg.tool_fence_profession.as_deref(),
        Some("product"),
        "职能标注随围栏写入（拒绝文案 who 子句）"
    );
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    // 契约正文照常渲染，围栏 yaml 永不进 prompt。
    assert!(prompt.contains("# 执行职能：产品经理"), "{prompt}");
    assert!(prompt.contains("不越职能边界"), "{prompt}");
    assert!(
        !prompt.contains("nemesis-tool-fence"),
        "围栏标记泄漏进 prompt：{prompt}"
    );
    assert!(
        !prompt.contains("白名单外工具在派发闸诚实拒绝"),
        "围栏 yaml 注释泄漏进 prompt：{prompt}"
    );
    // 稳定前缀不受影响。
    assert!(prompt.starts_with("test\n\n---\n\n"), "{prompt}");
}

#[test]
fn task_prompt_no_profession_or_fenceless_slug_not_fenced() {
    let agent_loop = make_loop_without_session_store();
    let cfg = super::task_system_prompt(&make_test_config(), &agent_loop, &prof_task(None));
    assert!(cfg.tools.is_empty(), "无职能任务零成本路径，绝不写 tools");
    assert!(cfg.tool_fence_profession.is_none());

    // dev:cpp 契约无围栏块 → fail-open（不写 tools = 全量），零行为变化。
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("dev:cpp")),
    );
    assert!(cfg.tools.is_empty(), "dev:cpp fail-open");
    assert!(cfg.tool_fence_profession.is_none());
    assert!(
        cfg.system_prompt
            .as_deref()
            .unwrap_or("")
            .contains("# 执行职能：开发工程师"),
        "fail-open 不影响契约渲染"
    );
}

fn write_switch_config(dir: &std::path::Path, json: &str) -> std::path::PathBuf {
    let path = dir.join("config.json");
    std::fs::write(&path, json).unwrap();
    path
}

#[test]
fn task_prompt_fence_switch_off_disables_but_yaml_still_stripped() {
    let tmp = tempfile::tempdir().unwrap();
    let agent_loop = make_loop_without_session_store();
    agent_loop.set_config_path(write_switch_config(
        tmp.path(),
        r#"{"agents":{"profession_tool_fence":false}}"#,
    ));
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("product")),
    );
    assert!(cfg.tools.is_empty(), "开关关 = 不写 tools（不围）");
    assert!(cfg.tool_fence_profession.is_none());
    // 剥除是无条件的——开关只管装配，yaml 在任何开关态都不进 prompt。
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    assert!(!prompt.contains("nemesis-tool-fence"), "{prompt}");
    assert!(prompt.contains("# 执行职能：产品经理"), "{prompt}");
}

// ---------------------------------------------------------------------------
// 职能工具供给裁剪 trim（board.worker.tool_trim.enabled；D5 拍板做成
// 开关，默认关 = 零行为变化）。装配语义测试：声明常在、开闸才生效。
// ---------------------------------------------------------------------------

#[test]
fn apply_tool_trim_preserves_exempt_and_drops_declared() {
    // question 豁免恒保（worker 向人求助的通道不裁）；声明工具被裁；
    // 未声明的照常保留；trim 缺席 = 原样返回。
    let base: Vec<String> = ["question", "exec", "git", "read_file"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = super::apply_tool_trim(base.clone(), Some(&["exec", "git"]));
    assert_eq!(out, vec!["question".to_string(), "read_file".to_string()]);
    let out = super::apply_tool_trim(base, None);
    assert_eq!(out.len(), 4, "trim 缺席零裁剪");
}

#[test]
fn task_prompt_tool_trim_off_is_zero_change() {
    // 默认态（无 config / enabled 缺省 false）：product 围栏白名单原样
    // （含 git——trim 声明在但闸关着不生效）。
    let agent_loop = make_loop_without_session_store();
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("product")),
    );
    assert_eq!(cfg.tools, expected_default_fence(), "关闸零裁剪");
    assert_eq!(cfg.tool_fence_profession.as_deref(), Some("product"));
}

#[test]
fn task_prompt_tool_trim_on_subtracts_from_fence_whitelist() {
    let tmp = tempfile::tempdir().unwrap();
    let agent_loop = make_loop_without_session_store();
    agent_loop.set_config_path(write_switch_config(
        tmp.path(),
        r#"{"board":{"worker":{"tool_trim":{"enabled":true}}}}"#,
    ));
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("product")),
    );
    // product trim 声明 = exec/async_shell/git；fence 白名单只含 git → 裁 1。
    let expected: Vec<String> = expected_default_fence()
        .into_iter()
        .filter(|t| t != "git")
        .collect();
    assert_eq!(cfg.tools, expected, "trim 从围栏白名单补集裁掉 git");
    assert_eq!(
        cfg.tool_fence_profession.as_deref(),
        Some("product"),
        "trim 臂照常写职能标注（拒绝文案 who 子句）"
    );
}

#[test]
fn task_prompt_tool_trim_no_fence_slug_narrows_full_registry() {
    // 裸 AgentLoop::new 不跑工具装配（l10 同款前置条件）——测试自插桩，
    // 模拟生产注册表含 git/exec/read_file 的形态。
    struct TrimStubTool;
    #[async_trait::async_trait]
    impl nemesis_agent::r#loop::Tool for TrimStubTool {
        async fn execute(
            &self,
            _args: &str,
            _context: &nemesis_agent::context::RequestContext,
        ) -> Result<String, String> {
            Ok("trim-stub-ok".to_string())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut agent_loop = make_loop_without_session_store();
    for name in ["git", "exec", "read_file", "question"] {
        agent_loop.register_tool(name.to_string(), Box::new(TrimStubTool));
    }
    agent_loop.set_config_path(write_switch_config(
        tmp.path(),
        r#"{"board":{"worker":{"tool_trim":{"enabled":true}}}}"#,
    ));
    // test-blackbox：契约无围栏块（fail-open 臂）+ trim 声明 = git。
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("test-blackbox")),
    );
    // 注册表是 HashMap（键序不定）——按集合语义断言（排序后比较）。
    let mut got = cfg.tools.clone();
    got.sort();
    assert_eq!(
        got,
        vec![
            "exec".to_string(),
            "question".to_string(),
            "read_file".to_string()
        ],
        "trim 臂：全注册表 − git（question 豁免恒保）"
    );
    assert_eq!(cfg.tool_fence_profession.as_deref(), Some("test-blackbox"));

    // 对照组：同 slug 关闸 = 零变化（不写 tools，fail-open 原样）。
    let mut agent_loop2 = make_loop_without_session_store();
    for name in ["git", "exec", "read_file"] {
        agent_loop2.register_tool(name.to_string(), Box::new(TrimStubTool));
    }
    let cfg2 = super::task_system_prompt(
        &make_test_config(),
        &agent_loop2,
        &prof_task(Some("test-blackbox")),
    );
    assert!(cfg2.tools.is_empty());
    assert!(cfg2.tool_fence_profession.is_none());
}

#[test]
fn task_prompt_tool_trim_unknown_or_undeclared_slug_zero_change() {
    let tmp = tempfile::tempdir().unwrap();
    let agent_loop = make_loop_without_session_store();
    agent_loop.set_config_path(write_switch_config(
        tmp.path(),
        r#"{"board":{"worker":{"tool_trim":{"enabled":true}}}}"#,
    ));
    // 未知 slug（非内置）无 trim 声明 = 零变化。
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("ghost:team")),
    );
    assert!(cfg.tools.is_empty(), "未知职能零裁剪");
    assert!(cfg.tool_fence_profession.is_none());

    // dev:cpp 内置但 trim 声明为空 = 同样零变化。
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("dev:cpp")),
    );
    assert!(cfg.tools.is_empty(), "空 trim 声明零裁剪");
    assert!(cfg.tool_fence_profession.is_none());
}

#[test]
fn task_prompt_fence_switch_default_on_and_explicit_on() {
    let tmp = tempfile::tempdir().unwrap();
    // 键缺失 = 缺省 true（围栏开）。
    let agent_loop = make_loop_without_session_store();
    agent_loop.set_config_path(write_switch_config(tmp.path(), r#"{}"#));
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("product")),
    );
    assert_eq!(cfg.tools, expected_default_fence(), "键缺失按缺省 true");

    // 显式 true 同样生效。
    let tmp2 = tempfile::tempdir().unwrap();
    let agent_loop = make_loop_without_session_store();
    agent_loop.set_config_path(write_switch_config(
        tmp2.path(),
        r#"{"agents":{"profession_tool_fence":true}}"#,
    ));
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("product")),
    );
    assert_eq!(cfg.tools, expected_default_fence());
}

#[test]
fn task_prompt_user_contract_fence_applies() {
    let tmp = tempfile::tempdir().unwrap();
    let prof_dir = tmp.path().join("cluster").join("professions").join("myfam");
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::fs::write(
        prof_dir.join("myspec.md"),
        "USER-FENCED-CONTRACT\n\n```nemesis-tool-fence\n- read_file\n- grep\n- write_file\n```\n",
    )
    .unwrap();

    let agent_loop = make_loop_without_session_store();
    agent_loop.set_workspace_root(tmp.path().to_path_buf());
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("myfam:myspec")),
    );
    assert_eq!(
        cfg.tools,
        vec![
            "read_file".to_string(),
            "grep".to_string(),
            "write_file".to_string()
        ],
        "用户自定义契约围栏天然同款（D3：能力边界跟职能文本一处）"
    );
    assert_eq!(cfg.tool_fence_profession.as_deref(), Some("myfam:myspec"));
    let prompt = cfg.system_prompt.as_deref().expect("Some");
    assert!(prompt.contains("USER-FENCED-CONTRACT"), "{prompt}");
    assert!(!prompt.contains("nemesis-tool-fence"), "{prompt}");
}

#[test]
fn task_prompt_explicit_all_deny_becomes_question_sentinel() {
    // Some(空) = 显式全禁 → tools=["question"] 哨兵形态（AgentConfig 以
    // 「非空白名单」表达「围了」，空表是「没围」，不可混同）。
    let tmp = tempfile::tempdir().unwrap();
    let prof_dir = tmp.path().join("cluster").join("professions").join("myfam");
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::fs::write(
        prof_dir.join("deny.md"),
        "DENY-ALL-CONTRACT\n\n```nemesis-tool-fence\n# 本职能纯思考，无任何工具\n```\n",
    )
    .unwrap();

    let agent_loop = make_loop_without_session_store();
    agent_loop.set_workspace_root(tmp.path().to_path_buf());
    let cfg = super::task_system_prompt(
        &make_test_config(),
        &agent_loop,
        &prof_task(Some("myfam:deny")),
    );
    assert_eq!(
        cfg.tools,
        vec![nemesis_agent::r#loop::FENCE_EXEMPT_TOOLS[0].to_string()],
        "显式全禁 = question 哨兵（豁免通道之外全禁的最小可表示集）"
    );
    assert_eq!(cfg.tool_fence_profession.as_deref(), Some("myfam:deny"));
}

fn loop_with_declared(professions: &[&str]) -> AgentLoop {
    let cluster = std::sync::Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig {
            node_id: "self-node".into(),
            bind_address: "127.0.0.1:0".into(),
            peers: vec![],
            node_name: String::new(),
        },
    ));
    cluster.set_professions(professions.iter().map(|s| s.to_string()).collect());
    let mut agent_loop = make_loop_without_session_store();
    agent_loop.set_cluster(cluster as std::sync::Arc<dyn std::any::Any + Send + Sync>);
    agent_loop
}

#[test]
fn discussion_fence_none_without_declared_professions() {
    // 无 cluster 引用（未宣告）→ 不围。
    let agent_loop = make_loop_without_session_store();
    assert_eq!(super::discussion_tool_fence(&agent_loop), None);
    // cluster 在场但宣告为空 → 同样不围。
    let agent_loop = loop_with_declared(&[]);
    assert_eq!(super::discussion_tool_fence(&agent_loop), None);
}

#[test]
fn discussion_fence_declared_builtin_profession() {
    let agent_loop = loop_with_declared(&["product"]);
    assert_eq!(
        super::discussion_tool_fence(&agent_loop),
        Some(expected_default_fence()),
        "宣告 product 的节点讨论轮 = product 契约围栏"
    );
}

#[test]
fn discussion_fence_intersects_across_declared_professions() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("cluster").join("professions");
    for (fam, spec, tools) in [
        ("mya", "one", "- read_file\n- grep\n"),
        ("myb", "two", "- grep\n- write_file\n"),
    ] {
        let dir = base.join(fam);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{spec}.md")),
            format!("CONTRACT {fam}\n\n```nemesis-tool-fence\n{tools}```\n"),
        )
        .unwrap();
    }
    let agent_loop = loop_with_declared(&["mya:one", "myb:two"]);
    agent_loop.set_workspace_root(tmp.path().to_path_buf());
    assert_eq!(
        super::discussion_tool_fence(&agent_loop),
        Some(vec!["grep".to_string()]),
        "讨论轮能力面 = 宣告职能围栏的交集"
    );
}

#[test]
fn discussion_fence_disjoint_intersection_fails_open() {
    // 交集空 = 不围（fail-open：空交集是宣告组合的偶然形态，不是契约作者
    // 的显式全禁意志——与任务装配 Some(空) 哨兵语义刻意分流）。
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("cluster").join("professions");
    for (fam, spec, tools) in [
        ("mya", "one", "- read_file\n"),
        ("myb", "two", "- write_file\n"),
    ] {
        let dir = base.join(fam);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{spec}.md")),
            format!("CONTRACT {fam}\n\n```nemesis-tool-fence\n{tools}```\n"),
        )
        .unwrap();
    }
    let agent_loop = loop_with_declared(&["mya:one", "myb:two"]);
    agent_loop.set_workspace_root(tmp.path().to_path_buf());
    assert_eq!(super::discussion_tool_fence(&agent_loop), None);
}

#[test]
fn discussion_fence_unfenced_declared_is_identity_element() {
    // 宣告含无围栏职能（dev:cpp）→ 幺元跳过，只按有围栏的交集。
    let agent_loop = loop_with_declared(&["dev:cpp", "product"]);
    assert_eq!(
        super::discussion_tool_fence(&agent_loop),
        Some(expected_default_fence()),
        "无围栏块职能不参与收窄（幺元）"
    );
}

#[test]
fn discussion_fence_switch_off_disables() {
    let tmp = tempfile::tempdir().unwrap();
    let agent_loop = loop_with_declared(&["product"]);
    agent_loop.set_config_path(write_switch_config(
        tmp.path(),
        r#"{"agents":{"profession_tool_fence":false}}"#,
    ));
    assert_eq!(
        super::discussion_tool_fence(&agent_loop),
        None,
        "总开关关 = 讨论轮同样不围"
    );
}

// claim 竞速重试判定（实证的竞态）：master 派发行未落库时回
// UNAVAILABLE —— worker 据此退避重报；VALIDATION/成功/空 result 都不重试。
#[test]
fn started_reply_retryable_only_for_unavailable() {
    use nemesis_cluster::rpc_types::RPCResponse;

    let unavailable = RPCResponse {
        id: "r1".into(),
        result: Some(serde_json::json!({
            "v": 1, "ns": "task", "op": "started", "ok": false,
            "error": {"code": "unavailable", "message": "派发行尚未落库"}
        })),
        error: None,
    };
    assert!(super::started_reply_retryable(&unavailable));

    let validation = RPCResponse {
        id: "r2".into(),
        result: Some(serde_json::json!({
            "v": 1, "ns": "task", "op": "started", "ok": false,
            "error": {"code": "validation", "message": "不在 dispatched 态"}
        })),
        error: None,
    };
    assert!(
        !super::started_reply_retryable(&validation),
        "终态/伪造拒绝是永久的"
    );

    let success = RPCResponse {
        id: "r3".into(),
        result: Some(serde_json::json!({
            "v": 1, "ns": "task", "op": "started", "ok": true,
            "body": {"running": true}
        })),
        error: None,
    };
    assert!(!super::started_reply_retryable(&success));

    let no_result = RPCResponse {
        id: "r4".into(),
        result: None,
        error: Some("transport lost".into()),
    };
    assert!(!super::started_reply_retryable(&no_result));
}

// --：issue_number_from_cluster_chat_id ------------------------------

/// board 派发会话键（worker 侧真实形态，peer_chat_handler 原样拼接
/// `cluster_rpc:{source}/{chat_id}`，chat_id = `board:{number}`）→ 单号。
/// 回归背景：首版只认 `board:NB-` 前缀（测试写了幻想形态），生产形态
/// `board:21` 全部静默解析失败——ask 注记/远程审批单号关联双双断链。
#[test]
fn issue_number_parsed_from_cluster_rpc_board_session() {
    // 生产形态（board.rs / board_review.rs 派发点同源产出）。
    assert_eq!(
        super::issue_number_from_cluster_chat_id("cluster_rpc:node-master-x/board:21"),
        Some(21)
    );
    // 裸形态（防御性兼容）：直接 chat_id=board:n。
    assert_eq!(super::issue_number_from_cluster_chat_id("board:3"), Some(3));
    // 多段 source（节点 id 含斜杠不现实，但 rsplit 语义保证取最后一段）。
    assert_eq!(
        super::issue_number_from_cluster_chat_id("cluster_rpc:a/b/board:107"),
        Some(107)
    );
}

/// `board:NB-{n}` 形态无生产产出方，容忍兼容不信任其存在（历史测试
/// 幻想形态；防外部脚本手工构造该形态时解析退化）。
#[test]
fn issue_number_tolerates_legacy_nb_prefixed_form() {
    assert_eq!(
        super::issue_number_from_cluster_chat_id("cluster_rpc:node-x/board:NB-21"),
        Some(21)
    );
    assert_eq!(
        super::issue_number_from_cluster_chat_id("board:NB-3"),
        Some(3)
    );
}

/// 非看板会话 / 非法单号 → None（调用方静默跳过，不投注记）。
#[test]
fn issue_number_rejects_non_board_or_malformed() {
    assert_eq!(
        super::issue_number_from_cluster_chat_id("cluster_rpc:node-x/web:abc123"),
        None,
        "dashboard peer_chat 会话不是看板单"
    );
    assert_eq!(
        super::issue_number_from_cluster_chat_id("cluster_rpc:node-x/board:notanumber"),
        None
    );
    assert_eq!(
        super::issue_number_from_cluster_chat_id("cluster_rpc:node-x/board:0"),
        None,
        "单号从 1 起，0 视为非法"
    );
    assert_eq!(
        super::issue_number_from_cluster_chat_id("cluster_rpc:node-x/board:-5"),
        None
    );
    assert_eq!(super::issue_number_from_cluster_chat_id(""), None);
}

// -- resolve_delivery_path（BUG-20261129-049 交付文件工作区围栏）---------
//
// 交付回传是证据通道：模型 authored 路径（交付文本反引号清单）必须落
// worker workspace root 内，不得成为文件工具围栏的旁路。

#[test]
fn test_resolve_delivery_path_relative_joins_path_base() {
    let ws = tempfile::tempdir().unwrap();
    let exec_dir = ws.path().join("cluster").join("exec").join("task-1");
    std::fs::create_dir_all(&exec_dir).unwrap();
    let resolved = super::resolve_delivery_path("out/report.txt", Some(&exec_dir), ws.path())
        .expect("exec 副本内相对路径应在围栏内");
    // BUG-20261204-038 契约：restrict 返回已解析形态（canonicalize 真实
    // 拼写）——Windows 下 8.3 短名（LOCALA~1）会被展开为长名，两侧都按
    // canonicalize 比对（对齐 fs_boundary_return_tests 断言范式）。
    assert_eq!(
        resolved,
        nemesis_path::canonicalize_for_compare(&exec_dir)
            .join("out")
            .join("report.txt")
    );
}

#[test]
fn test_resolve_delivery_path_relative_without_path_base_falls_back_to_ws_root() {
    let ws = tempfile::tempdir().unwrap();
    let resolved = super::resolve_delivery_path("docs/notes.md", None, ws.path())
        .expect("无 path_base 的相对路径应回落 workspace root（与文件工具同源）");
    // BUG-20261204-038 契约：restrict 返回 canonicalize 真实拼写（两侧
    // canonicalize 比对，Windows 8.3 短名展开不失配）。
    assert_eq!(
        resolved,
        nemesis_path::canonicalize_for_compare(ws.path())
            .join("docs")
            .join("notes.md")
    );
}

#[test]
fn test_resolve_delivery_path_absolute_inside_workspace_allowed() {
    let ws = tempfile::tempdir().unwrap();
    let target = ws.path().join("data").join("artifact.bin");
    let resolved = super::resolve_delivery_path(target.to_string_lossy().as_ref(), None, ws.path())
        .expect("工作区内绝对路径应放行（worker 文件工具同权限）");
    // BUG-20261204-038 契约：restrict 返回 canonicalize 真实拼写（入参
    // 原样含 8.3 短名时被展开为长名，两侧 canonicalize 比对）。
    assert_eq!(resolved, nemesis_path::canonicalize_for_compare(&target));
}

#[test]
fn test_resolve_delivery_path_absolute_outside_workspace_denied() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("secret.txt");
    let resolved = super::resolve_delivery_path(
        target.to_string_lossy().as_ref(),
        Some(&ws.path().join("cluster").join("exec").join("t")),
        ws.path(),
    );
    assert!(resolved.is_none(), "工作区外绝对路径必须被围栏拒绝");
}

#[test]
fn test_resolve_delivery_path_traversal_escape_denied() {
    let ws = tempfile::tempdir().unwrap();
    let exec_dir = ws.path().join("cluster").join("exec").join("task-1");
    // 4 次 `..`：task-1 → exec → cluster → ws 根 → ws 外（TEMP 根）。
    let resolved =
        super::resolve_delivery_path("../../../../outside/secret.txt", Some(&exec_dir), ws.path());
    assert!(
        resolved.is_none(),
        "越出 workspace root 的 `..` 穿越必须被围栏拒绝"
    );
}

#[test]
fn test_resolve_delivery_path_traversal_within_workspace_allowed() {
    let ws = tempfile::tempdir().unwrap();
    let exec_dir = ws.path().join("cluster").join("exec").join("task-1");
    let resolved = super::resolve_delivery_path("../shared.txt", Some(&exec_dir), ws.path())
        .expect("围栏内 `..` 穿越应放行（与 worker 文件工具同权限）");
    // BUG-20261204-038 契约：restrict 围栏放行返回**已解析形态**（校验过
    // 的就是 IO 打开的）——`..` 出栈为真实落点，不再保留 join 原形态。
    // exec_dir 不存在 → 走「最长存在祖先（ws root）+ 归一词法尾巴」臂。
    assert_eq!(
        resolved,
        nemesis_path::canonicalize_for_compare(ws.path())
            .join("cluster")
            .join("exec")
            .join("shared.txt"),
        "restrict 返回必须是已解析形态（.. 出栈），不是原始 join"
    );
}
