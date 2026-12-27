use super::*;
use crate::engine::WorkflowEngine;
use crate::types::Workflow;

fn make_node(id: &str, node_type: &str, config: HashMap<String, serde_json::Value>) -> NodeDef {
    NodeDef {
        id: id.to_string(),
        node_type: node_type.to_string(),
        config,
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }
}

/// Helper to create an empty WorkflowContext for tests.
fn empty_wf_ctx() -> WorkflowContext {
    WorkflowContext::new(HashMap::new())
}

#[tokio::test]
async fn test_llm_node_executor() {
    let exec = LLMNodeExecutor;
    let mut config = HashMap::new();
    config.insert("prompt".to_string(), serde_json::json!("Hello"));
    let node = make_node("n1", "llm", config);
    let ctx = empty_wf_ctx();
    let result = exec.execute(&node, &HashMap::new(), &ctx).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.error.is_none());
    let text = result.output["text"].as_str().unwrap();
    assert!(text.contains("Hello"));
}

#[tokio::test]
async fn test_condition_node_executor() {
    let exec = ConditionNodeExecutor;
    let mut config = HashMap::new();
    config.insert("condition".to_string(), serde_json::json!("status == ok"));
    let node = make_node("n1", "condition", config);

    let mut ctx = HashMap::new();
    ctx.insert("status".to_string(), serde_json::json!("ok"));

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.output["condition_result"].as_bool().unwrap());
}

#[tokio::test]
async fn test_delay_node_executor() {
    let exec = DelayNodeExecutor;
    let mut config = HashMap::new();
    config.insert("seconds".to_string(), serde_json::json!(10));
    let node = make_node("n1", "delay", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
}

#[tokio::test]
async fn test_delay_node_negative_seconds_is_honest_err_not_panic() {
    // JSON 承载不了 NaN（serde_json 序列化为 null → as_f64 None → 默认 0），
    // 可达 panic 面 = 负数与超 u64 秒溢出两类。
    let exec = DelayNodeExecutor;
    for bad in [-5.0f64, 1e300] {
        let mut config = HashMap::new();
        config.insert("seconds".to_string(), serde_json::json!(bad));
        let node = make_node("n1", "delay", config);
        let result = exec.execute(&node, &HashMap::new(), &empty_wf_ctx()).await;
        assert!(result.is_err(), "seconds={bad} 必须是 Err 而非 panic/Ok");
    }
}

#[tokio::test]
async fn test_parallel_node_executor_with_registry() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "a", "node_type": "llm", "config": { "prompt": "hello" } },
            { "id": "b", "node_type": "delay", "config": { "seconds": 0 } },
        ]),
    );
    let node = make_node("n1", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    let obj = result.output.as_object().unwrap();
    // Should have branch_0 and branch_1
    assert!(obj.contains_key("branch_0"));
    assert!(obj.contains_key("branch_1"));
}

/// BUG-20261113-169 回归锁：parallel 子分支任务必须在父 executor future 被
/// 丢弃时随之 abort（JoinSet drop = abort），不得 detached 存活——scheduler
/// 的 node timeout/cancel 正是靠丢弃 executor future 停节点（`timeout(dur,
/// executor.execute(..))` / cancel select 两臂）；子分支若 detached 会带着
/// 副作用跑完（timeout+retry 组合下重试再 spawn 同一节点 = 并发双跑）。
#[tokio::test]
async fn parallel_children_aborted_when_parent_future_dropped() {
    struct SlowProbe(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl NodeExecutor for SlowProbe {
        async fn execute(
            &self,
            _node: &NodeDef,
            _context: &HashMap<String, serde_json::Value>,
            _wf_ctx: &WorkflowContext,
        ) -> Result<NodeResult, String> {
            // 睡 1s 再 +1：父 future 50ms 被丢弃（模拟 scheduler timeout 臂
            // 胜出）。修复前僵尸探针 detached 存活、1s 后 +1；修复后 JoinSet
            // drop = abort，探针的 sleep 随父死而取消、永不 +1。
            tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(NodeResult {
                node_id: "probe".to_string(),
                output: serde_json::json!({}),
                error: None,
                state: ExecutionState::Completed,
                started_at: chrono::Local::now(),
                ended_at: chrono::Local::now(),
                metadata: HashMap::new(),
            })
        }
    }

    let probe_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register("slow_probe", Arc::new(SlowProbe(probe_hits.clone())));
    let exec = registry.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "p", "node_type": "slow_probe", "config": {} },
        ]),
    );
    let node = make_node("n1", "parallel", config);

    // 模拟 scheduler timeout：50ms 后丢弃 executor future（tokio::time::
    // timeout 超时即 drop 内层 future，与 scheduler 的 timeout 臂同语义）。
    let args = HashMap::new();
    let wf_ctx = empty_wf_ctx();
    let fut = exec.execute(&node, &args, &wf_ctx);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), fut)
            .await
            .is_err(),
        "探针 50ms 内不该完成（timeout 丢弃父 future 正是修复面）"
    );

    // 修复前：僵尸探针 1s 后 +1（断言红）；修复后：abort，恒 0。
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(
        probe_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "父 future 被丢弃后子分支必须被 abort，不得 detached 跑完副作用"
    );
}

/// BUG-20261116-034 回归锁：script 节点裸 spawn 臂（无 registry / 无 world，
/// IoT/minimal 裁剪构建的 CLI 裸引擎可达）必须 kill_on_drop——scheduler 的
/// timeout / cancel 臂正是靠丢弃 executor future 停节点；无 kill_on_drop 时
/// 脚本 shell 随 future 丢弃逃逸成孤儿，工作流已判死而 shell 后续的文件
/// 副作用照常发生。断言面 = shell 内建重定向落盘的标记文件永不出现（写
/// 动作由 shell 执行，shell 被杀 ⇒ 写不发生；不再查进程表，跨平台无 PID
/// 竞态）。与 parallel_children_aborted_when_parent_future_dropped 同款
/// 「drop = 收副作用」模式。阳性对照（同形态脚本跑完必须落盘）先于负断言
/// ——防脚本机制坏掉时负断言空转变假绿（首轮实录：cmd /C 嵌套引号解析坏
/// 脚本，负断言恒过）。
#[tokio::test]
async fn script_node_bare_spawn_killed_when_future_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    // 路径不带空格（tempfile 根通常无空格），Windows 侧裸路径免引号——
    // cmd /C 的嵌套引号解析会吃掉内层引号致 type 失败（假绿根因）。
    let control = tmp.path().join("control_marker.txt");
    let marker = tmp.path().join("marker.txt");

    // 标记写法用 shell 内建重定向（写动作活在 shell 进程里），不用 touch
    // 等子进程——kill_on_drop 杀的是 shell 本体，子进程逃逸（Layer 1 跨进程
    // 疑点，见 BUG_HUNT R1492 台账观察项）不在本测试断言面内。
    #[cfg(windows)]
    let shape = |path: &std::path::Path| {
        format!("ping -n 2 127.0.0.1 >nul & type nul > {}", path.display())
    };
    #[cfg(not(windows))]
    let shape = |path: &std::path::Path| format!("sleep 1 && echo x > {}", path.display());

    let exec = ScriptNodeExecutor::new(); // 无 tools / 无 world = 裸 spawn 臂
    let wf_ctx = empty_wf_ctx();
    let args = HashMap::new();

    // 阳性对照：同形态脚本（ping/sleep 1s + 重定向）不丢弃跑完 → 标记必须
    // 落盘。对照不过 = 脚本机制坏，负断言无意义。
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!(shape(&control)));
    #[cfg(windows)]
    config.insert("language".to_string(), serde_json::json!("cmd"));
    let node = make_node("n0", "script", config);
    let result = exec
        .execute(&node, &args, &wf_ctx)
        .await
        .expect("对照脚本必须执行成功");
    assert_eq!(result.state, ExecutionState::Completed, "对照脚本执行失败");
    assert!(
        control.exists(),
        "对照标记未落盘——脚本机制无效，后续负断言空转"
    );

    // 负断言：同形态脚本模拟 scheduler timeout 臂胜出，50ms 丢弃 executor
    // future（脚本还睡在 ping/sleep 里）。
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!(shape(&marker)));
    #[cfg(windows)]
    config.insert("language".to_string(), serde_json::json!("cmd"));
    let node = make_node("n1", "script", config);
    let fut = exec.execute(&node, &args, &wf_ctx);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), fut)
            .await
            .is_err(),
        "脚本 50ms 内不该完成（timeout 丢弃 future 正是修复面）"
    );

    // 修复前：shell 孤儿存活，ping/sleep 到点后重定向落盘，标记出现（断言红）；
    // 修复后：kill_on_drop 杀 shell，标记永不出现。等待期覆盖脚本全长
    // （Windows ping -n 2 ≈ 1s，Unix sleep 1s）再断言。
    tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
    assert!(
        !marker.exists(),
        "future 被丢弃后脚本 shell 必须被收杀，不得孤儿存活落盘副作用"
    );
}

#[tokio::test]
async fn test_parallel_node_stub() {
    let exec = ParallelNodeStub;
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "a", "node_type": "delay", "config": { "seconds": 0 } },
            { "id": "b", "node_type": "delay", "config": { "seconds": 0 } },
            { "id": "c", "node_type": "delay", "config": { "seconds": 0 } },
        ]),
    );
    let node = make_node("n1", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    let obj = result.output.as_object().unwrap();
    // Should have results for each child node
    assert!(obj.contains_key("a"));
    assert!(obj.contains_key("b"));
    assert!(obj.contains_key("c"));
}

#[tokio::test]
async fn test_loop_node_executor_with_registry() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(3));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "llm", "config": { "prompt": "loop" } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 3);
}

/// BUG-20261112-115 同族回归共用假件：捕获 SecureExecutor 收到的 identity。
struct Bug115CapturingSecure {
    captured: std::sync::Arc<std::sync::Mutex<Option<crate::context::WorkflowIdentity>>>,
}

#[async_trait::async_trait]
impl SecureExecutor for Bug115CapturingSecure {
    async fn execute(
        &self,
        _node_id: &str,
        _tool_name: &str,
        _args: &serde_json::Value,
        identity: &crate::context::WorkflowIdentity,
    ) -> nemesis_tools::types::ToolResult {
        *self.captured.lock().unwrap() = Some(identity.clone());
        nemesis_tools::types::ToolResult::success("ok")
    }
}

/// 带身份的 WorkflowContext（BUG-20261112-115 测试辅助）。
fn identified_wf_ctx() -> WorkflowContext {
    WorkflowContext::new_with_identity(
        crate::context::WorkflowIdentity {
            execution_id: "exec-115".to_string(),
            workflow_name: "identity-flow".to_string(),
            trigger_label: "agent-tool".to_string(),
            session_key: "agent:main:session:s-115".to_string(),
            chat_id: "chat-115".to_string(),
            sender_id: "user-115".to_string(),
            recursion_depth: 1,
        },
        HashMap::new(),
    )
}

/// BUG-20261112-115 同族回归（parallel）：parallel 子分支的 local_wf_ctx
/// 必须继承父 identity——旧实现 `WorkflowContext::new` 落全空默认值，块内
/// tool 子节点经 SecureExecutor 透传的 RequestContext 三键全空（审批卡无法
/// 回源触发会话 / 会话级豁免不命中 / 归因清空），fresh run 即中招。
#[tokio::test]
async fn parallel_child_tool_node_inherits_workflow_identity() {
    let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register(
        "tool",
        std::sync::Arc::new(RealToolNodeExecutor::new_with_secure_executor(
            std::sync::Arc::new(nemesis_tools::registry::ToolRegistry::new()),
            std::sync::Arc::new(Bug115CapturingSecure {
                captured: captured.clone(),
            }),
        )),
    );
    let exec = registry.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "tool", "config": { "name": "anything" } }
        ]),
    );
    let node = make_node("n1", "parallel", config);
    let wf_ctx = identified_wf_ctx();
    let result = exec.execute(&node, &HashMap::new(), &wf_ctx).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let got = captured
        .lock()
        .unwrap()
        .clone()
        .expect("secure executor must have captured the child identity");
    assert_eq!(got.session_key, "agent:main:session:s-115");
    assert_eq!(got.chat_id, "chat-115");
    assert_eq!(got.sender_id, "user-115");
    assert_eq!(got.execution_id, "exec-115");
    assert_eq!(got.trigger_label, "agent-tool");
}

/// BUG-20261112-115 同族回归（loop）：loop 体子节点的 local_wf_ctx 必须
/// 继承父 identity（同 parallel——tool 子节点三键全空即 fresh run 中招）。
#[tokio::test]
async fn loop_child_tool_node_inherits_workflow_identity() {
    let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register(
        "tool",
        std::sync::Arc::new(RealToolNodeExecutor::new_with_secure_executor(
            std::sync::Arc::new(nemesis_tools::registry::ToolRegistry::new()),
            std::sync::Arc::new(Bug115CapturingSecure {
                captured: captured.clone(),
            }),
        )),
    );
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(2));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "tool", "config": { "name": "anything" } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let wf_ctx = identified_wf_ctx();
    let result = exec.execute(&node, &HashMap::new(), &wf_ctx).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 2);

    let got = captured
        .lock()
        .unwrap()
        .clone()
        .expect("secure executor must have captured the child identity");
    assert_eq!(got.session_key, "agent:main:session:s-115");
    assert_eq!(got.chat_id, "chat-115");
    assert_eq!(got.sender_id, "user-115");
    assert_eq!(got.execution_id, "exec-115");
    assert_eq!(got.trigger_label, "agent-tool");
}

#[tokio::test]
async fn test_loop_node_stub() {
    let exec = LoopNodeStub;
    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(5));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 5);
}

#[tokio::test]
async fn test_sub_workflow_node_stub() {
    let exec = SubWorkflowNodeStub;
    let mut config = HashMap::new();
    config.insert("workflow".to_string(), serde_json::json!("child_wf"));
    let node = make_node("n1", "sub_workflow", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    // Without an engine, the stub returns Failed with a descriptive error
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(result.error.unwrap().contains("engine configured"));
    assert_eq!(result.output["sub_workflow"].as_str().unwrap(), "child_wf");
}

#[tokio::test]
async fn test_sub_workflow_missing_config() {
    let exec = SubWorkflowNodeStub;
    let node = make_node("n1", "sub_workflow", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(result.error.unwrap().contains("workflow"));
}

#[tokio::test]
async fn test_http_node_executor() {
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!("http://example.com/api"),
    );
    config.insert("method".to_string(), serde_json::json!("POST"));
    let node = make_node("n1", "http", config);
    // This will attempt a real HTTP request - in tests it may fail if no server.
    // We test the error path (connection refused) gracefully.
    let result = exec.execute(&node, &HashMap::new(), &empty_wf_ctx()).await;
    // With a real URL it may succeed or fail depending on network, but it should not panic.
    match result {
        Ok(r) => {
            // If it succeeds, check structure
            assert!(r.output.get("status_code").is_some() || r.error.is_some());
        }
        Err(_) => {
            // Network error is fine for a test
        }
    }
}

#[tokio::test]
async fn test_http_node_missing_url() {
    let exec = HTTPNodeExecutor;
    let node = make_node("n1", "http", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
}

#[tokio::test]
async fn test_script_node_executor() {
    let exec = ScriptNodeExecutor::new();
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!("echo hello"));
    config.insert("language".to_string(), serde_json::json!("bash"));
    let node = make_node("n1", "script", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    // New implementation returns stdout, stderr, exit_code
    assert_eq!(result.output["exit_code"].as_i64().unwrap(), 0);
    assert!(result.output["stdout"].as_str().unwrap().contains("hello"));
}

#[tokio::test]
async fn test_human_review_node_executor() {
    let exec = HumanReviewNodeExecutor;
    let mut config = HashMap::new();
    config.insert("message".to_string(), serde_json::json!("Please review"));
    let node = make_node("n1", "human_review", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Waiting);
    assert_eq!(
        result.output["status"].as_str().unwrap(),
        "waiting_for_review"
    );
}

#[test]
fn test_registry_has_all_node_types() {
    let registry = NodeExecutorRegistry::new();
    let types = registry.node_types();
    assert!(types.contains(&"llm".to_string()));
    assert!(types.contains(&"tool".to_string()));
    assert!(types.contains(&"condition".to_string()));
    assert!(types.contains(&"parallel".to_string()));
    assert!(types.contains(&"loop".to_string()));
    assert!(types.contains(&"sub_workflow".to_string()));
    assert!(types.contains(&"transform".to_string()));
    assert!(types.contains(&"http".to_string()));
    assert!(types.contains(&"script".to_string()));
    assert!(types.contains(&"delay".to_string()));
    assert!(types.contains(&"human_review".to_string()));
    assert_eq!(types.len(), 11);
}

#[test]
fn test_registry_custom_executor() {
    let registry = NodeExecutorRegistry::new();
    registry.register("custom", Arc::new(LLMNodeExecutor));
    assert!(registry.get("custom").is_some());
}

#[test]
fn test_get_config_node_list() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "n1", "node_type": "llm", "config": { "prompt": "hello" } },
            { "id": "n2", "node_type": "tool", "config": { "tool": "grep" }, "depends_on": ["n1"] }
        ]),
    );

    let nodes = get_config_node_list(&config, "nodes");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].id, "n1");
    assert_eq!(nodes[0].node_type, "llm");
    assert_eq!(nodes[1].id, "n2");
    assert_eq!(nodes[1].node_type, "tool");
    assert_eq!(nodes[1].depends_on, vec!["n1".to_string()]);
}

#[test]
fn test_get_config_node_list_empty() {
    let config = HashMap::new();
    let nodes = get_config_node_list(&config, "nodes");
    assert!(nodes.is_empty());
}

#[test]
fn test_get_config_node_list_fallback_branches() {
    let mut config = HashMap::new();
    config.insert(
        "branches".to_string(),
        serde_json::json!([{ "id": "b1", "node_type": "llm" }]),
    );

    let nodes = get_config_node_list(&config, "branches");
    assert_eq!(nodes.len(), 1);
}

// ============================================================
// Additional nodes tests: registry, transform, template, edge cases
// ============================================================

#[test]
fn test_node_executor_registry_default() {
    let registry = NodeExecutorRegistry::default();
    let types = registry.node_types();
    assert_eq!(types.len(), 11);
}

#[test]
fn test_node_executor_registry_get_nonexistent() {
    let registry = NodeExecutorRegistry::new();
    assert!(registry.get("nonexistent").is_none());
}

#[test]
fn test_node_executor_registry_register_overwrite() {
    let registry = NodeExecutorRegistry::new();
    // Overwrite the existing "llm" executor
    registry.register("llm", Arc::new(DelayNodeExecutor));
    // Should return the new executor (no panic)
    assert!(registry.get("llm").is_some());
}

#[test]
fn test_node_executor_registry_new_with_composite() {
    let registry = NodeExecutorRegistry::new_with_composite();
    assert!(registry.get("parallel").is_some());
    assert!(registry.get("loop").is_some());
    assert!(registry.get("llm").is_some());
}

#[test]
fn test_registry_concurrent_access() {
    // Verify that the RwLock-backed registry is safe under concurrent
    // read/write access from multiple threads. Regression guard for the
    // unsafe removal refactor (1a-).
    use std::sync::Arc;
    use std::thread;

    let registry = Arc::new(NodeExecutorRegistry::new());
    let mut handles = Vec::new();

    // Writer thread: continuously register custom executors
    let writer_reg = Arc::clone(&registry);
    let writer = thread::spawn(move || {
        for i in 0..50 {
            writer_reg.register(
                &format!("custom_{}", i),
                Arc::new(crate::nodes::DelayNodeExecutor),
            );
        }
    });
    handles.push(writer);

    // Reader threads: continuously look up types
    for _ in 0..4 {
        let reader_reg = Arc::clone(&registry);
        let reader = thread::spawn(move || {
            for i in 0..50 {
                let _ = reader_reg.get(&format!("custom_{}", i));
                let _ = reader_reg.get("llm");
                let _ = reader_reg.node_types();
            }
        });
        handles.push(reader);
    }

    for h in handles {
        h.join().unwrap();
    }

    // After concurrent writes complete, all custom types should be present.
    for i in 0..50 {
        assert!(
            registry.get(&format!("custom_{}", i)).is_some(),
            "custom_{} missing",
            i
        );
    }
}

#[tokio::test]
async fn test_condition_node_false() {
    let exec = ConditionNodeExecutor;
    let mut config = HashMap::new();
    config.insert("condition".to_string(), serde_json::json!("status == ok"));
    let node = make_node("n1", "condition", config);

    let mut ctx = HashMap::new();
    ctx.insert("status".to_string(), serde_json::json!("error"));

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(!result.output["condition_result"].as_bool().unwrap());
}

#[tokio::test]
async fn test_delay_node_default_seconds() {
    let exec = DelayNodeExecutor;
    let node = make_node("n1", "delay", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
}

#[tokio::test]
async fn test_human_review_default_message() {
    let exec = HumanReviewNodeExecutor;
    let node = make_node("n1", "human_review", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Waiting);
    assert_eq!(
        result.output["message"].as_str().unwrap(),
        "Human review required"
    );
}

#[tokio::test]
async fn test_script_node_missing_script() {
    let exec = ScriptNodeExecutor::new();
    let node = make_node("n1", "script", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
}

#[test]
fn test_resolve_template_simple() {
    let mut ctx = HashMap::new();
    ctx.insert("name".to_string(), serde_json::json!("World"));
    ctx.insert("count".to_string(), serde_json::json!(42));
    let result = resolve_template("Hello {{name}}, count={{count}}", &ctx);
    assert_eq!(result, "Hello World, count=42");
}

#[test]
fn test_resolve_template_no_vars() {
    let ctx = HashMap::new();
    let result = resolve_template("No variables here", &ctx);
    assert_eq!(result, "No variables here");
}

#[test]
fn test_resolve_template_missing_var() {
    let ctx = HashMap::new();
    let result = resolve_template("Hello {{name}}", &ctx);
    // Unresolved variables remain as-is
    assert_eq!(result, "Hello {{name}}");
}

/// BUG-20261114-028 回归锁：占位符替换必须是单遍扫描——上下文**值**里
/// 内嵌的 `{{另一键}}` 不得被二次展开。旧实现按 HashMap 迭代序循环
/// replace：键 a（值含 {{b}}）先于 b 迭代时 b 会被二次展开，后于 b 时
/// 保留字面量——同输入两次构造 HashMap 输出不同（RandomState 每构造
/// 随机）。本测 128 次独立构造（每次新 RandomState = 迭代序独立掷币）
/// 钉死确定性契约：全部输出一致且等于「字面量保留」形态。旧实现下
/// 全同概率 ≈ 2^-128，必红。
#[test]
fn resolve_template_is_single_pass_values_never_reexpanded() {
    for _ in 0..128 {
        let ctx = HashMap::from([
            ("a".to_string(), serde_json::json!("see {{b}}")),
            ("b".to_string(), serde_json::json!("http://x")),
        ]);
        let out = resolve_template("{{a}}", &ctx);
        assert_eq!(
            out, "see {{b}}",
            "context value's embedded placeholder must stay literal"
        );
    }
}

/// 修复后语义钉：多占位符一次全解 / 非字符串值 JSON 形态 / 缺失键保留 /
/// 无闭合保留 / 带空格键不 trim（exact-match 契约——placeholder_refs 的
/// trim 只服务可证伪性首段提取，替换语义从不含糊）。
#[test]
fn resolve_template_single_pass_semantics_pins() {
    let ctx = HashMap::from([
        ("name".to_string(), serde_json::json!("World")),
        ("count".to_string(), serde_json::json!(42)),
        ("obj".to_string(), serde_json::json!({"k": 1})),
    ]);
    assert_eq!(
        resolve_template("Hello {{name}}, count={{count}}, obj={{obj}}", &ctx),
        "Hello World, count=42, obj={\"k\":1}"
    );
    assert_eq!(resolve_template("{{nope}}", &ctx), "{{nope}}");
    assert_eq!(resolve_template("{{unclosed", &ctx), "{{unclosed");
    assert_eq!(resolve_template("{{ name }}", &ctx), "{{ name }}");
}

/// 两处实现同源（llm 条件面 / script 面委托）：同输入同输出。
#[test]
fn resolve_prompt_template_matches_resolve_template() {
    let ctx = HashMap::from([
        ("a".to_string(), serde_json::json!("x {{b}} y")),
        ("b".to_string(), serde_json::json!("z")),
    ]);
    assert_eq!(
        resolve_prompt_template("{{a}}", &ctx),
        resolve_template("{{a}}", &ctx),
    );
    assert_eq!(resolve_prompt_template("{{a}}", &ctx), "x {{b}} y");
}

#[test]
fn test_get_config_node_list_missing_id_and_type() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "config": {} }
        ]),
    );
    let nodes = get_config_node_list(&config, "nodes");
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].id.is_empty());
    assert!(nodes[0].node_type.is_empty());
}

#[tokio::test]
async fn test_parallel_stub_empty_children() {
    let exec = ParallelNodeStub;
    let config = HashMap::new();
    let node = make_node("n1", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.output["results"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_loop_stub_default_iterations() {
    let exec = LoopNodeStub;
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    // Default max_iterations should be 1
    assert!(result.output["iterations"].as_u64().unwrap() >= 1);
}

// ============================================================
// Additional coverage tests for nodes.rs
// ============================================================

#[tokio::test]
async fn test_tool_node_executor_default_fails_loudly() {
    // (BUG -1) 裸引擎占位执行器不再伪造成功：无任何配置时也要显式
    // Failed + 指明「未配置工具执行器」，错误里带节点 id 与 unknown 工具名。
    let exec = ToolNodeExecutor;
    let node = make_node("n1", "tool", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_deref().unwrap_or_default();
    assert!(err.contains("no tool executor configured"), "got: {err}");
    assert!(err.contains("未配置工具执行器"), "got: {err}");
    assert!(err.contains("'n1'"), "error should name the node: {err}");
    assert!(
        err.contains("'unknown'"),
        "error should name the tool: {err}"
    );
}

#[tokio::test]
async fn test_tool_node_executor_names_configured_tool() {
    // (BUG -1) 错误消息引用配置的工具名；"name" 字段优先于遗留 "tool"
    // （与 RealToolNodeExecutor 同一解析顺序）。
    let exec = ToolNodeExecutor;
    let mut config = HashMap::new();
    config.insert("name".to_string(), serde_json::json!("web_search"));
    let node = make_node("t", "tool", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_deref().unwrap_or_default();
    assert!(
        err.contains("'web_search'"),
        "error should carry the requested tool name: {err}"
    );

    // 遗留 "tool" 字段同样能进错误消息。
    let mut legacy = HashMap::new();
    legacy.insert("tool".to_string(), serde_json::json!("grep"));
    let node2 = make_node("t2", "tool", legacy);
    let result2 = exec
        .execute(&node2, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result2.state, ExecutionState::Failed);
    assert!(
        result2
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("'grep'"),
        "legacy 'tool' field should surface in the error"
    );
}

#[tokio::test]
async fn test_llm_node_executor_default_prompt() {
    let exec = LLMNodeExecutor;
    let node = make_node("n1", "llm", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(
        result.output["text"]
            .as_str()
            .unwrap()
            .contains("default prompt")
    );
    assert!(
        result.output["text"]
            .as_str()
            .unwrap()
            .contains("model=default")
    );
}

#[tokio::test]
async fn test_llm_node_executor_with_model() {
    let exec = LLMNodeExecutor;
    let mut config = HashMap::new();
    config.insert("prompt".to_string(), serde_json::json!("Summarize this"));
    config.insert("model".to_string(), serde_json::json!("gpt-4"));
    let node = make_node("n1", "llm", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let text = result.output["text"].as_str().unwrap();
    assert!(text.contains("gpt-4"));
    assert!(text.contains("Summarize this"));
}

#[tokio::test]
async fn test_condition_node_default_false() {
    let exec = ConditionNodeExecutor;
    let node = make_node("n1", "condition", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(!result.output["condition_result"].as_bool().unwrap());
}

#[tokio::test]
async fn test_condition_node_true_literal() {
    let exec = ConditionNodeExecutor;
    let mut config = HashMap::new();
    config.insert("condition".to_string(), serde_json::json!("true"));
    let node = make_node("n1", "condition", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert!(result.output["condition_result"].as_bool().unwrap());
}

#[tokio::test]
async fn test_condition_node_inequality() {
    let exec = ConditionNodeExecutor;
    let mut config = HashMap::new();
    config.insert("condition".to_string(), serde_json::json!("status != ok"));
    let node = make_node("n1", "condition", config);

    let mut ctx = HashMap::new();
    ctx.insert("status".to_string(), serde_json::json!("error"));

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert!(result.output["condition_result"].as_bool().unwrap());
}

#[tokio::test]
async fn test_condition_node_truthy_variable() {
    let exec = ConditionNodeExecutor;
    let mut config = HashMap::new();
    config.insert("condition".to_string(), serde_json::json!("flag"));
    let node = make_node("n1", "condition", config);

    let mut ctx = HashMap::new();
    ctx.insert("flag".to_string(), serde_json::json!("yes"));

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert!(result.output["condition_result"].as_bool().unwrap());
}

#[tokio::test]
async fn test_transform_node_identity() {
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("identity"));
    config.insert("input".to_string(), serde_json::json!("hello world"));
    let node = make_node("n1", "transform", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["text"].as_str().unwrap(), "hello world");
}

#[tokio::test]
async fn test_transform_node_passthrough() {
    // `passthrough` is an alias for `identity`.
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("passthrough"));
    config.insert("input".to_string(), serde_json::json!("raw text"));
    let node = make_node("n1", "transform", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["text"].as_str().unwrap(), "raw text");
}

#[tokio::test]
async fn test_transform_node_default_identity() {
    // No expression → default is identity; empty input → empty text.
    let exec = TransformNodeExecutor;
    let node = make_node("n1", "transform", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["text"].as_str().unwrap(), "");
}

#[tokio::test]
async fn test_transform_node_unknown_expression_fails() {
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "expression".to_string(),
        serde_json::json!("uppercase(data)"),
    );
    let node = make_node("n1", "transform", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(result.error.unwrap().contains("unknown expression"));
}

#[tokio::test]
async fn test_transform_node_trim_first_last_split() {
    let exec = TransformNodeExecutor;

    // trim
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("trim"));
    config.insert("input".to_string(), serde_json::json!("  hi  \n"));
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.output["text"].as_str().unwrap(), "hi");

    // first_line
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("first_line"));
    config.insert(
        "input".to_string(),
        serde_json::json!("\n\nfirst\nsecond\nthird"),
    );
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.output["text"].as_str().unwrap(), "first");

    // last_line
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("last_line"));
    config.insert(
        "input".to_string(),
        serde_json::json!("first\nsecond\nthird\n"),
    );
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.output["text"].as_str().unwrap(), "third");

    // split_lines
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("split_lines"));
    config.insert("input".to_string(), serde_json::json!("a\n\nb\nc"));
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let lines: Vec<&str> = r.output["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(lines, vec!["a", "b", "c"]);
}

#[tokio::test]
async fn test_transform_node_json_extract() {
    let exec = TransformNodeExecutor;

    // Nested path with string field.
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("json_extract"));
    config.insert("arg".to_string(), serde_json::json!("data.user.name"));
    config.insert(
        "input".to_string(),
        serde_json::json!(r#"{"data": {"user": {"name": "alice", "age": 30}}}"#),
    );
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Completed);
    assert_eq!(r.output["text"].as_str().unwrap(), "alice");

    // Numeric field → wrapped as `value`.
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("json_extract"));
    config.insert("arg".to_string(), serde_json::json!("data.user.age"));
    config.insert(
        "input".to_string(),
        serde_json::json!(r#"{"data": {"user": {"name": "alice", "age": 30}}}"#),
    );
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.output["value"].as_u64().unwrap(), 30);

    // Array indexing (incl. negative).
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("json_extract"));
    config.insert("arg".to_string(), serde_json::json!("items[-1].id"));
    config.insert(
        "input".to_string(),
        serde_json::json!(r#"{"items": [{"id": "a"}, {"id": "b"}, {"id": "c"}]}"#),
    );
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.output["text"].as_str().unwrap(), "c");
}

#[tokio::test]
async fn test_transform_node_regex_match() {
    let exec = TransformNodeExecutor;

    // No capture group → full match.
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("regex_match"));
    config.insert("arg".to_string(), serde_json::json!(r#"\d+"#));
    config.insert("input".to_string(), serde_json::json!("order 42 ready"));
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.output["text"].as_str().unwrap(), "42");

    // Capture group → first capture.
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("regex_match"));
    config.insert("arg".to_string(), serde_json::json!(r#"key=(\w+)"#));
    config.insert("input".to_string(), serde_json::json!("key=hello world"));
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.output["text"].as_str().unwrap(), "hello");

    // No match → empty string.
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("regex_match"));
    config.insert("arg".to_string(), serde_json::json!(r#"zzz"#));
    config.insert("input".to_string(), serde_json::json!("no match here"));
    let node = make_node("n1", "transform", config);
    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.output["text"].as_str().unwrap(), "");
}

#[tokio::test]
async fn test_transform_node_input_var_substitution() {
    // {{var}} in input should resolve from context.
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("identity"));
    config.insert("input".to_string(), serde_json::json!("hello {{name}}"));
    let node = make_node("n1", "transform", config);

    let mut ctx = HashMap::new();
    ctx.insert("name".to_string(), serde_json::json!("world"));
    let r = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(r.output["text"].as_str().unwrap(), "hello world");
}

#[tokio::test]
async fn test_transform_output_type_text_unwraps_bare_string() {
    // output_type=text must produce a bare JSON string, not {text: "..."}.
    // This is what makes workflow_chat replies show clean text instead of
    // JSON envelopes.
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("identity"));
    config.insert("input".to_string(), serde_json::json!("hello world"));
    config.insert("output_type".to_string(), serde_json::json!("text"));
    let node = make_node("n1", "transform", config);

    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Completed);
    assert_eq!(r.output.as_str().unwrap(), "hello world");
}

#[tokio::test]
async fn test_transform_output_type_markdown_unwraps_bare_string() {
    // markdown behaves like text at the data level — bare string. The
    // distinction is semantic, surfaced to the chat UI for rendering.
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("identity"));
    config.insert("input".to_string(), serde_json::json!("**bold** reply"));
    config.insert("output_type".to_string(), serde_json::json!("markdown"));
    let node = make_node("n1", "transform", config);

    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Completed);
    assert_eq!(r.output.as_str().unwrap(), "**bold** reply");
}

#[tokio::test]
async fn test_transform_output_type_xml_unwraps_bare_string() {
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("identity"));
    config.insert("input".to_string(), serde_json::json!("<root>value</root>"));
    config.insert("output_type".to_string(), serde_json::json!("xml"));
    let node = make_node("n1", "transform", config);

    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Completed);
    assert_eq!(r.output.as_str().unwrap(), "<root>value</root>");
}

#[tokio::test]
async fn test_transform_output_type_json_keeps_object_shape() {
    // output_type=json is a no-op — leaves the {text:...} envelope in
    // place. Same as not setting output_type at all.
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("identity"));
    config.insert("input".to_string(), serde_json::json!("payload"));
    config.insert("output_type".to_string(), serde_json::json!("json"));
    let node = make_node("n1", "transform", config);

    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Completed);
    assert_eq!(r.output["text"].as_str().unwrap(), "payload");
}

#[tokio::test]
async fn test_transform_no_output_type_preserves_envelope() {
    // Backward compat: without output_type, behavior is identical to today.
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("identity"));
    config.insert("input".to_string(), serde_json::json!("payload"));
    let node = make_node("n1", "transform", config);

    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Completed);
    assert!(r.output.is_object());
    assert_eq!(r.output["text"].as_str().unwrap(), "payload");
}

#[tokio::test]
async fn test_transform_output_type_text_with_incompatible_expression_falls_back() {
    // output_type=text tries to unwrap {text: "..."}, but split_lines
    // produces {lines: array}. Rather than failing the workflow, the
    // node returns the original output as-is — the workflow_chat reply
    // observer then JSON-dumps it via the existing fallback path.
    // Same effective behavior as if output_type had not been set.
    let exec = TransformNodeExecutor;
    let mut config = HashMap::new();
    config.insert("expression".to_string(), serde_json::json!("split_lines"));
    config.insert("input".to_string(), serde_json::json!("line1\nline2"));
    config.insert("output_type".to_string(), serde_json::json!("text"));
    let node = make_node("n1", "transform", config);

    let r = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(
        r.state,
        ExecutionState::Completed,
        "best-effort unwrap should not fail the node, got state {:?} error {:?}",
        r.state,
        r.error
    );
    // Output preserves the original {lines: [...]} shape.
    let lines = r
        .output
        .get("lines")
        .and_then(|v| v.as_array())
        .expect("fallback should preserve the {lines: array} envelope");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].as_str(), Some("line1"));
    assert_eq!(lines[1].as_str(), Some("line2"));
}

#[tokio::test]
async fn test_delay_node_with_seconds() {
    let exec = DelayNodeExecutor;
    let mut config = HashMap::new();
    config.insert("seconds".to_string(), serde_json::json!(0));
    let node = make_node("n1", "delay", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    // Field is named `delayed_seconds` (was `delayed_ms` before fix).
    // Value is f64 since the executor now supports fractional seconds.
    assert_eq!(result.output["delayed_seconds"].as_f64().unwrap(), 0.0);
}

#[tokio::test]
async fn test_parallel_node_with_branches_key() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("parallel").unwrap();

    // Use "branches" key instead of "nodes"
    let mut config = HashMap::new();
    config.insert(
        "branches".to_string(),
        serde_json::json!([
            { "id": "b1", "node_type": "delay", "config": { "seconds": 0 } },
        ]),
    );
    let node = make_node("n1", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.output.as_object().unwrap().contains_key("branch_0"));
}

#[tokio::test]
async fn test_parallel_node_empty_children() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("parallel").unwrap();

    let node = make_node("n1", "parallel", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.output["results"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_parallel_node_with_unknown_child_type() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "bad", "node_type": "nonexistent_type", "config": {} },
        ]),
    );
    let node = make_node("n1", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    // Should fail because child type is unknown
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(result.error.is_some());
}

#[tokio::test]
async fn test_loop_node_empty_children() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();

    let node = make_node("n1", "loop", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 0);
    assert!(result.output["last_output"].is_null());
}

#[tokio::test]
async fn test_loop_node_with_condition_stops_early() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(10));
    config.insert("condition".to_string(), serde_json::json!("false"));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    // condition is "false", so after first iteration it should stop
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 1);
}

#[tokio::test]
async fn test_loop_stub_empty_children() {
    let exec = LoopNodeStub;
    let node = make_node("n1", "loop", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 0);
}

#[tokio::test]
async fn test_loop_stub_with_condition_stops() {
    let exec = LoopNodeStub;
    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(10));
    config.insert("condition".to_string(), serde_json::json!("false"));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 1);
}

#[tokio::test]
async fn test_loop_node_with_unknown_child_type() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(2));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "bad", "node_type": "nonexistent_type", "config": {} }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert!(result.error.is_some());
    assert!(result.error.unwrap().contains("unknown node type"));
}

// ---------------------------------------------------------------------------
// 缺陷 15 同类清账：condition 节点 / loop 条件表达式的幻觉字段守卫
//（守卫求值单一真相源 eval_condition_with_falsifiability，与条件边共用）
// ---------------------------------------------------------------------------

fn wf_ctx_with_completed_condition(check_id: &str, result: bool) -> WorkflowContext {
    let wf_ctx = WorkflowContext::new(HashMap::new());
    wf_ctx.set_node_result(
        check_id,
        NodeResult {
            node_id: check_id.to_string(),
            output: serde_json::json!({ "condition_result": result }),
            error: None,
            state: ExecutionState::Completed,
            started_at: chrono::Local::now(),
            ended_at: chrono::Local::now(),
            metadata: HashMap::new(),
        },
    );
    wf_ctx
}

/// condition 节点幻觉字段（首段命中已完成节点）→ 节点 Failed 点名。
/// 三种写法旧实现分别落恒真（非空即真）/ 字符串比较垃圾值 / 取反恒假，
/// 路由由字面量残骸决定。
#[tokio::test]
async fn test_condition_node_hallucinated_field_fails_loud() {
    let exec = ConditionNodeExecutor;
    let wf_ctx = wf_ctx_with_completed_condition("check", true);
    for cond in [
        "{{check.passed}} == \"yes\"",
        "{{check.passed}}",
        "!{{check.passed}}",
    ] {
        let mut config = HashMap::new();
        config.insert("condition".to_string(), serde_json::json!(cond));
        let node = make_node("n1", "condition", config);
        let result = exec.execute(&node, &HashMap::new(), &wf_ctx).await.unwrap();
        assert_eq!(result.state, ExecutionState::Failed, "cond={cond}");
        let err = result.error.unwrap_or_default();
        assert!(
            err.contains("n1") && err.contains("check.passed"),
            "cond={cond}: {err}"
        );
    }
}

/// condition 节点真实字段不误伤：照常布尔路由进 condition_result。
#[tokio::test]
async fn test_condition_node_real_field_routes_normally() {
    let exec = ConditionNodeExecutor;
    let wf_ctx = wf_ctx_with_completed_condition("check", true);
    // build_executor_context 同源形态：上游输出字段以 {{节点id.字段}} 暴露。
    let mut ctx = HashMap::new();
    ctx.insert(
        "check.condition_result".to_string(),
        serde_json::json!(true),
    );
    let mut config = HashMap::new();
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{check.condition_result}}"),
    );
    let node = make_node("n1", "condition", config);
    let result = exec.execute(&node, &ctx, &wf_ctx).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["condition_result"], serde_json::json!(true));
}

/// condition 节点不可证残留（首段不是任何已完成节点）→ 整条条件按
/// 不成立（false），保留 s12b 跳过语义，节点照常 Completed。
#[tokio::test]
async fn test_condition_node_unprovable_leftover_is_false() {
    let exec = ConditionNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{payload.flag}}"),
    );
    let node = make_node("n1", "condition", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["condition_result"], serde_json::json!(false));
}

/// BUG-20261129-005 回归：**混合引用**条件（A 已完成、B 未执行——菱形
/// 里被自身条件丢弃的分支）。可证性判定只查解析后**残留**的占位符：
/// 旧实现查原文全部占位符，A 命中 completed 就把「被丢弃分支」形态
/// 误升级为执行 Failed；契约（Err 臂 = 「上游输出已完全落定、字段不
/// 存在可证」）下 B 未落定 → B.x 存在性不可证 → 应落不可证臂
/// Ok(false)，节点照常 Completed 且条件按不成立。
#[tokio::test]
async fn test_condition_node_mixed_refs_unresolved_branch_is_false_not_failed() {
    let exec = ConditionNodeExecutor;
    let wf_ctx = wf_ctx_with_completed_condition("check", true);
    let mut ctx = HashMap::new();
    ctx.insert(
        "check.condition_result".to_string(),
        serde_json::json!(true),
    );
    let mut config = HashMap::new();
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{check.condition_result}} == {{dropped_branch.x}}"),
    );
    let node = make_node("n1", "condition", config);
    let result = exec.execute(&node, &ctx, &wf_ctx).await.unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Completed,
        "混合引用中未落定的分支不可证 → 跳过语义，不得 Failed；error={:?}",
        result.error
    );
    assert_eq!(result.output["condition_result"], serde_json::json!(false));
}

/// BUG-20261129-005 反向锚：混合引用的**残留段**命中已完成节点（真字段
/// 幻觉，如同节点引用写错的字段）仍诚实 Failed——修复不得把幻觉放走。
#[tokio::test]
async fn test_condition_node_mixed_refs_resolved_head_hallucination_still_fails() {
    let exec = ConditionNodeExecutor;
    let wf_ctx = wf_ctx_with_completed_condition("check", true);
    let mut ctx = HashMap::new();
    ctx.insert(
        "check.condition_result".to_string(),
        serde_json::json!(true),
    );
    let mut config = HashMap::new();
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{check.condition_result}} == {{check.nonexistent}}"),
    );
    let node = make_node("n1", "condition", config);
    let result = exec.execute(&node, &ctx, &wf_ctx).await.unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Failed,
        "残留段命中已完成节点（真幻觉）必须保持诚实 Failed"
    );
    let err = result.error.unwrap_or_default();
    assert!(
        err.contains("check.nonexistent"),
        "错误消息应点名残留的条件原文，got: {err}"
    );
}

/// BUG-20261126-088 回归：padded 占位符（`{{ check.condition_result }}`，
/// Go template / Jinja 书写习惯）在**字段拼写完全正确**时也必然解析不到
/// ——替换语义是裁决过的 exact-match（不 trim）。旧实现错误消息把原因
/// 单一归到「字段不存在」并引导作者核对本无问题的节点 id/字段名（排查
/// 死路）；修复后消息追加空白归因提示。lint 草稿期同步预警见 lint/tests.rs
/// 同号用例。
#[tokio::test]
async fn test_condition_node_padded_placeholder_error_names_whitespace() {
    let exec = ConditionNodeExecutor;
    let wf_ctx = wf_ctx_with_completed_condition("check", true);
    let mut config = HashMap::new();
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{ check.condition_result }}"),
    );
    let node = make_node("n1", "condition", config);
    let result = exec.execute(&node, &HashMap::new(), &wf_ctx).await.unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap_or_default();
    assert!(err.contains("首尾空白"), "{err}");
    assert!(err.contains("{{ check.condition_result }}"), "{err}");
    assert!(err.contains("exact-match"), "{err}");

    // 对照：无空白的幻觉字段（真·字段不存在）错误**不含**空白归因——
    // 提示只在确有 padding 时出现，不冒认。
    let mut config2 = HashMap::new();
    config2.insert(
        "condition".to_string(),
        serde_json::json!("{{check.passed}}"),
    );
    let node2 = make_node("n1", "condition", config2);
    let result2 = exec
        .execute(&node2, &HashMap::new(), &wf_ctx)
        .await
        .unwrap();
    assert_eq!(result2.state, ExecutionState::Failed);
    let err2 = result2.error.unwrap_or_default();
    assert!(!err2.contains("首尾空白"), "{err2}");
}

/// padded_placeholders 纯函数契约：只收含首尾空白的占位符**原文**；
/// 无空白 / 全空白键 / 无闭合不收。
#[test]
fn padded_placeholders_picks_only_whitespace_padded() {
    assert_eq!(padded_placeholders("{{ flag }} == 1"), vec!["{{ flag }}"]);
    assert_eq!(
        padded_placeholders("{{a}} {{ b.c }} {{  d  }}"),
        vec!["{{ b.c }}", "{{  d  }}"]
    );
    // 无空白不收；全空白内文（trim 后空键）不收——「去掉空白」建议对其
    // 无修复意义；无闭合扫描终止不 panic。
    assert!(padded_placeholders("{{a}} + {{b}}").is_empty());
    assert!(padded_placeholders("{{ }}").is_empty());
    assert!(padded_placeholders("{{unclosed").is_empty());
}

/// 真实 LoopNodeExecutor：条件幻觉字段（body 子节点输出中不存在的字段）
/// → 第 1 轮条件检查即诚实失败（旧实现残留「非空即真」恒真，静默跑满
/// safety_cap）。
#[tokio::test]
async fn test_loop_condition_hallucinated_field_fails_loud() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();
    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(10));
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{inner.passed}} != \"stop\""),
    );
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap_or_default();
    assert!(err.contains("n1") && err.contains("inner.passed"), "{err}");
    // 第 0 轮已跑完（条件检查从第 2 轮开始）。
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 1);
}

/// 真实 LoopNodeExecutor：不可证残留 → 条件按不成立，第 1 轮后停止
/// Completed（旧实现「非空即真」恒真，静默跑满 max_iterations=3）。
#[tokio::test]
async fn test_loop_condition_unprovable_leftover_stops_early() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();
    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(3));
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{outer.stop}} != true"),
    );
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 1);
}

/// LoopNodeStub 与真实执行器镜像：同一幻觉字段形态 → Failed 点名。
#[tokio::test]
async fn test_loop_stub_condition_hallucinated_field_fails_loud() {
    let exec = LoopNodeStub;
    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(10));
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{inner.passed}} != \"stop\""),
    );
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap_or_default();
    assert!(err.contains("n1") && err.contains("inner.passed"), "{err}");
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 1);
}

/// LoopNodeStub 镜像：不可证残留 → 按不成立提前停止。
#[tokio::test]
async fn test_loop_stub_condition_unprovable_leftover_stops_early() {
    let exec = LoopNodeStub;
    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(3));
    config.insert(
        "condition".to_string(),
        serde_json::json!("{{outer.stop}} != true"),
    );
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 1);
}

// ---------------------------------------------------------------------------
// BUG-20261206-083：composite body 内 condition 子节点的可证性判定视野——
// local_wf_ctx 以空 node_results 起步且 body 子节点从不记账，外层已完成
// 节点不在 completed 集合：引用已完成节点输出中不存在的字段（能力表承诺
// 运行期直接 Failed、绝不静默选边）在 body 内静默降级 Ok(false) 按不成立。
// 修复 = composite 的 local_wf_ctx 完整继承父 wf_ctx（Clone 含 node_results）。
// ---------------------------------------------------------------------------

/// loop body 内 condition 子节点引用已完成节点的幻觉字段 → loop 诚实
/// Failed（对齐顶层 condition 节点契约）；修复前静默 condition_result=false
/// 跑满轮数 Completed。
#[tokio::test]
async fn test_loop_body_condition_child_inherits_parent_node_results() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();
    let wf_ctx = wf_ctx_with_completed_condition("a", true);
    // 模拟顶层 build_executor_context 合并视图：整体键 + 展开键。
    let mut context = HashMap::new();
    context.insert(
        "a".to_string(),
        serde_json::json!({ "condition_result": true }),
    );
    context.insert("a.condition_result".to_string(), serde_json::json!(true));

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(3));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "chk", "node_type": "condition",
              "config": { "condition": "{{a.missing_field}} == \"y\"" } }
        ]),
    );
    let node = make_node("n1", "loop", config);
    let result = exec.execute(&node, &context, &wf_ctx).await.unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Failed,
        "body 内 condition 子节点引用已完成节点的幻觉字段必须诚实失败：{result:?}"
    );
    let err = result.error.unwrap_or_default();
    assert!(err.contains("a.missing_field"), "{err}");
}

/// parallel body 内同形态 → Failed（per-branch local_wf_ctx 同缺陷面）。
#[tokio::test]
async fn test_parallel_body_condition_child_inherits_parent_node_results() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("parallel").unwrap();
    let wf_ctx = wf_ctx_with_completed_condition("a", true);
    let mut context = HashMap::new();
    context.insert(
        "a".to_string(),
        serde_json::json!({ "condition_result": true }),
    );
    context.insert("a.condition_result".to_string(), serde_json::json!(true));

    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "chk", "node_type": "condition",
              "config": { "condition": "{{a.missing_field}} == \"y\"" } }
        ]),
    );
    let node = make_node("n1", "parallel", config);
    let result = exec.execute(&node, &context, &wf_ctx).await.unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Failed,
        "parallel 分支内 condition 子节点引用已完成节点的幻觉字段必须诚实失败：{result:?}"
    );
    let err = result.error.unwrap_or_default();
    assert!(err.contains("a.missing_field"), "{err}");
}

#[tokio::test]
async fn test_sub_workflow_node_with_engine() {
    let engine = WorkflowEngine::new_arc();
    let exec = SubWorkflowNodeExecutor::new(engine);

    let mut config = HashMap::new();
    config.insert("workflow".to_string(), serde_json::json!("child_wf"));
    let node = make_node("n1", "sub_workflow", config);
    let result = exec.execute(&node, &HashMap::new(), &empty_wf_ctx()).await;
    // child_wf is not registered, so this should fail
    assert!(result.is_err());
}

#[tokio::test]
async fn test_sub_workflow_node_with_engine_success() {
    let engine = WorkflowEngine::new_arc();
    // Register a child workflow
    engine
        .register_workflow(Workflow {
            name: "child_wf".to_string(),
            description: String::new(),
            version: "1.0.0".to_string(),
            triggers: vec![],
            nodes: vec![NodeDef {
                id: "cn1".to_string(),
                node_type: "llm".to_string(),
                config: HashMap::new(),
                depends_on: vec![],
                retry_count: 0,
                timeout: None,
                is_terminal: false,
            }],
            edges: vec![],
            variables: HashMap::new(),
            metadata: HashMap::new(),
        })
        .unwrap();

    let exec = SubWorkflowNodeExecutor::new(engine);
    let mut config = HashMap::new();
    config.insert("workflow".to_string(), serde_json::json!("child_wf"));
    let node = make_node("n1", "sub_workflow", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.metadata.contains_key("execution_id"));
}

#[tokio::test]
async fn test_sub_workflow_node_missing_workflow_config() {
    let engine = WorkflowEngine::new_arc();
    let exec = SubWorkflowNodeExecutor::new(engine);
    let node = make_node("n1", "sub_workflow", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(result.error.unwrap().contains("workflow"));
}

#[tokio::test]
async fn test_sub_workflow_stub_with_input_config() {
    let exec = SubWorkflowNodeStub;
    let mut config = HashMap::new();
    config.insert("workflow".to_string(), serde_json::json!("child_wf"));
    config.insert(
        "input".to_string(),
        serde_json::json!({
            "query": "search_term",
            "limit": 10,
        }),
    );
    let node = make_node("n1", "sub_workflow", config);

    let mut ctx = HashMap::new();
    ctx.insert(
        "search_term".to_string(),
        serde_json::json!("resolved_value"),
    );

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    // Check that input was resolved from context
    let input_obj = result.output["input"].as_object().unwrap();
    assert_eq!(input_obj.get("query").unwrap(), "resolved_value");
    assert_eq!(input_obj.get("limit").unwrap(), 10);
}

#[tokio::test]
async fn test_http_node_post_method() {
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!("http://127.0.0.1:1/nonexistent"),
    );
    config.insert("method".to_string(), serde_json::json!("POST"));
    config.insert("body".to_string(), serde_json::json!("test_body"));
    let node = make_node("n1", "http", config);
    // Should fail to connect, not panic
    let result = exec.execute(&node, &HashMap::new(), &empty_wf_ctx()).await;
    // Connection will fail - that's expected
    match result {
        Err(e) => assert!(e.contains("HTTP request failed")),
        Ok(r) => {
            // Might succeed on some systems, verify structure
            assert!(r.output.get("status_code").is_some());
        }
    }
}

#[tokio::test]
async fn test_http_node_with_headers() {
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!("http://127.0.0.1:1/test"),
    );
    config.insert("method".to_string(), serde_json::json!("GET"));
    config.insert(
        "headers".to_string(),
        serde_json::json!({
            "Content-Type": "application/json",
            "X-Custom": "value",
        }),
    );
    let node = make_node("n1", "http", config);
    // Should attempt the request with headers
    let _ = exec.execute(&node, &HashMap::new(), &empty_wf_ctx()).await;
}

#[tokio::test]
async fn test_http_node_various_methods() {
    let exec = HTTPNodeExecutor;

    for method in &["PUT", "PATCH", "DELETE", "HEAD"] {
        let mut config = HashMap::new();
        config.insert(
            "url".to_string(),
            serde_json::json!("http://127.0.0.1:1/test"),
        );
        config.insert("method".to_string(), serde_json::json!(*method));
        let node = make_node("n1", "http", config);
        // Should not panic for any method
        let _ = exec.execute(&node, &HashMap::new(), &empty_wf_ctx()).await;
    }
}

#[tokio::test]
async fn test_script_node_with_context_variables() {
    let exec = ScriptNodeExecutor::new();
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!("echo {{name}}"));
    config.insert("language".to_string(), serde_json::json!("bash"));
    let node = make_node("n1", "script", config);

    let mut ctx = HashMap::new();
    ctx.insert("name".to_string(), serde_json::json!("World"));

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.output["stdout"].as_str().unwrap().contains("World"));
}

/// BUG-20261114-028 功能级回归锁（真 spawn 链路）：上下文**值**内嵌
/// `{{x}}` 时，被执行脚本看到的必须是字面量——值是数据不是模板，永不
/// 二次展开。旧实现按 HashMap 迭代序循环 replace，同输入可能把 `{{x}}`
/// 展开成 `bare`（若 x 键后迭代），被执行脚本内容随进程随机漂移。
#[tokio::test]
async fn test_script_node_context_value_placeholders_stay_literal() {
    let exec = ScriptNodeExecutor::new();
    let mut config = HashMap::new();
    // 脚本把 a 的值原样回显（printf %s 避免 shell 对花括号做任何解释）。
    config.insert(
        "script".to_string(),
        serde_json::json!("printf '%s' \"{{a}}\""),
    );
    config.insert("language".to_string(), serde_json::json!("bash"));
    let node = make_node("n1", "script", config);

    let ctx = HashMap::from([
        ("a".to_string(), serde_json::json!("value {{x}} tail")),
        ("x".to_string(), serde_json::json!("bare")),
    ]);

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    let stdout = result.output["stdout"].as_str().unwrap();
    assert!(
        stdout.contains("value {{x}} tail"),
        "script must see the literal placeholder, got: {stdout:?}"
    );
    assert!(
        !stdout.contains("bare"),
        "context value's embedded placeholder must NOT be expanded, got: {stdout:?}"
    );
}

#[tokio::test]
async fn test_script_node_failing_script() {
    let exec = ScriptNodeExecutor::new();
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!("exit 1"));
    config.insert("language".to_string(), serde_json::json!("bash"));
    let node = make_node("n1", "script", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert_eq!(result.output["exit_code"].as_i64().unwrap(), 1);
}

#[tokio::test]
async fn test_script_node_sh_language() {
    let exec = ScriptNodeExecutor::new();
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!("echo sh_test"));
    config.insert("language".to_string(), serde_json::json!("sh"));
    let node = make_node("n1", "script", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(
        result.output["stdout"]
            .as_str()
            .unwrap()
            .contains("sh_test")
    );
}

#[tokio::test]
async fn test_human_review_with_message() {
    let exec = HumanReviewNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "message".to_string(),
        serde_json::json!("Please approve deployment"),
    );
    let node = make_node("n1", "human_review", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Waiting);
    assert_eq!(
        result.output["message"].as_str().unwrap(),
        "Please approve deployment"
    );
    assert_eq!(
        result.output["status"].as_str().unwrap(),
        "waiting_for_review"
    );
}

#[tokio::test]
async fn test_inline_node_execution_for_unknown_type() {
    // Unknown node types must surface as Failed (not silently Completed) so
    // tests built on the stub path blow up loudly. The "type not registered"
    // scenario in production is a real bug, not a soft skip.
    let node = NodeDef {
        id: "test".to_string(),
        node_type: "custom_unknown".to_string(),
        config: HashMap::new(),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    let result = execute_inline_node(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .expect("Failed state must carry error")
            .contains("custom_unknown"),
        "error should mention the unknown node type"
    );
}

#[tokio::test]
async fn test_inline_node_execution_transform() {
    let node = NodeDef {
        id: "test".to_string(),
        node_type: "transform".to_string(),
        config: HashMap::new(),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    let result = execute_inline_node(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
}

#[tokio::test]
async fn test_inline_node_execution_condition() {
    let mut config = HashMap::new();
    config.insert("condition".to_string(), serde_json::json!("true"));
    let node = NodeDef {
        id: "test".to_string(),
        node_type: "condition".to_string(),
        config,
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    let result = execute_inline_node(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
}

#[test]
fn test_evaluate_condition_truthy_values() {
    let mut ctx = HashMap::new();
    ctx.insert("bool_true".to_string(), serde_json::json!(true));
    ctx.insert("number_nonzero".to_string(), serde_json::json!(42));
    ctx.insert("string_nonempty".to_string(), serde_json::json!("hello"));
    ctx.insert("array_nonempty".to_string(), serde_json::json!([1, 2, 3]));
    ctx.insert(
        "object_nonempty".to_string(),
        serde_json::json!({"key": "val"}),
    );
    ctx.insert("null_val".to_string(), serde_json::Value::Null);
    ctx.insert("bool_false".to_string(), serde_json::json!(false));
    ctx.insert("number_zero".to_string(), serde_json::json!(0));
    ctx.insert("string_empty".to_string(), serde_json::json!(""));
    ctx.insert("array_empty".to_string(), serde_json::json!([]));
    ctx.insert("object_empty".to_string(), serde_json::json!({}));

    assert!(evaluate_condition("bool_true", &ctx));
    assert!(evaluate_condition("number_nonzero", &ctx));
    assert!(evaluate_condition("string_nonempty", &ctx));
    assert!(evaluate_condition("array_nonempty", &ctx));
    assert!(evaluate_condition("object_nonempty", &ctx));
    assert!(!evaluate_condition("null_val", &ctx));
    assert!(!evaluate_condition("bool_false", &ctx));
    assert!(!evaluate_condition("number_zero", &ctx));
    assert!(!evaluate_condition("string_empty", &ctx));
    assert!(!evaluate_condition("array_empty", &ctx));
    assert!(!evaluate_condition("object_empty", &ctx));
}

/// 缺陷 14 回归：前导 `!` 取反。LLM 生成器表达否定分支的
/// 自然写法 `!{{check.passed}}` 在旧实现里四步全不匹配落到「非空即真」，
/// "!true" 恒为真——否定分支无条件放行。
#[test]
fn test_evaluate_condition_negation_prefix() {
    let mut ctx = HashMap::new();
    ctx.insert("flag".to_string(), serde_json::json!(true));
    ctx.insert("off".to_string(), serde_json::json!(false));
    ctx.insert("status_code".to_string(), serde_json::json!(404));

    // 字面布尔取反。
    assert!(!evaluate_condition("!{{flag}}", &ctx));
    assert!(evaluate_condition("!{{off}}", &ctx));
    assert!(!evaluate_condition("!true", &ctx));
    assert!(evaluate_condition("!false", &ctx));
    // 与比较组合。
    assert!(!evaluate_condition("!{{status_code}} == 404", &ctx));
    assert!(evaluate_condition("!{{status_code}} == 200", &ctx));
    // 双重取反。
    assert!(evaluate_condition("!!{{flag}}", &ctx));
}

#[test]
fn test_evaluate_condition_equality_different_value() {
    let mut ctx = HashMap::new();
    ctx.insert("count".to_string(), serde_json::json!(5));
    // Numeric comparison: count (=5) == 5 → true.
    assert!(evaluate_condition("count == 5", &ctx));
    // Also works via {{var}} form.
    assert!(evaluate_condition("{{count}} == 5", &ctx));
    // Mismatched numeric comparison → false.
    assert!(!evaluate_condition("count == 6", &ctx));
}

#[test]
fn test_evaluate_condition_numeric_comparisons() {
    let mut ctx = HashMap::new();
    ctx.insert("count".to_string(), serde_json::json!(5));

    assert!(evaluate_condition("count > 3", &ctx));
    assert!(!evaluate_condition("count > 5", &ctx));
    assert!(evaluate_condition("count >= 5", &ctx));
    assert!(evaluate_condition("count <= 5", &ctx));
    assert!(evaluate_condition("count < 10", &ctx));
    assert!(!evaluate_condition("count < 5", &ctx));
    // {{var}} form.
    assert!(evaluate_condition("{{count}} > 3", &ctx));
}

#[test]
fn test_evaluate_condition_inequality_missing_key() {
    let ctx = HashMap::new();
    // When left side is not in context, != returns true
    let result = evaluate_condition("missing != something", &ctx);
    assert!(result);
}

#[test]
fn test_evaluate_condition_literal_true() {
    let ctx = HashMap::new();
    assert!(evaluate_condition("true", &ctx));
    assert!(evaluate_condition("TRUE", &ctx));
    assert!(evaluate_condition("True", &ctx));
}

#[test]
fn test_evaluate_condition_literal_false() {
    let ctx = HashMap::new();
    assert!(!evaluate_condition("false", &ctx));
    assert!(!evaluate_condition("FALSE", &ctx));
    assert!(!evaluate_condition("False", &ctx));
}

#[test]
fn test_get_config_node_list_with_type_fallback() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "n1", "type": "llm", "config": {} }
        ]),
    );
    let nodes = get_config_node_list(&config, "nodes");
    assert_eq!(nodes.len(), 1);
    // Should fall back to "type" if "node_type" is not present
    assert_eq!(nodes[0].node_type, "llm");
}

#[test]
fn test_get_config_node_list_with_retry_and_timeout() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "n1", "node_type": "llm", "config": {}, "retry_count": 3, "timeout": "30s" }
        ]),
    );
    let nodes = get_config_node_list(&config, "nodes");
    assert_eq!(nodes[0].retry_count, 3);
    assert_eq!(nodes[0].timeout, Some("30s".to_string()));
}

#[test]
fn test_get_config_node_list_non_array() {
    let mut config = HashMap::new();
    config.insert("nodes".to_string(), serde_json::json!("not an array"));
    let nodes = get_config_node_list(&config, "nodes");
    assert!(nodes.is_empty());
}

#[test]
fn test_get_config_node_list_non_object_items() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!(["string_item", 123, true]),
    );
    let nodes = get_config_node_list(&config, "nodes");
    // Non-object items should be skipped
    assert!(nodes.is_empty());
}

#[tokio::test]
async fn test_parallel_stub_with_named_children() {
    let exec = ParallelNodeStub;
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "alpha", "node_type": "delay", "config": { "seconds": 0 } },
            { "id": "", "node_type": "delay", "config": { "seconds": 0 } },
        ]),
    );
    let node = make_node("n1", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let obj = result.output.as_object().unwrap();
    assert!(obj.contains_key("alpha"));
    // Empty-id child should use branch_0 style key
    assert!(obj.contains_key("branch_1"));
}

#[tokio::test]
async fn test_new_with_engine_registry() {
    let engine = WorkflowEngine::new_arc();
    let registry = NodeExecutorRegistry::new_with_engine(engine);
    assert!(registry.get("sub_workflow").is_some());
    assert!(registry.get("parallel").is_some());
    assert!(registry.get("loop").is_some());
    assert!(registry.get("llm").is_some());
}

// ---------------------------------------------------------------------------
// RealLLMNodeExecutor (1a-)
// ---------------------------------------------------------------------------

use async_trait::async_trait;
use nemesis_providers::failover::FailoverError;
use nemesis_providers::router::LLMProvider;
use nemesis_providers::types::{ChatOptions, LLMResponse, Message, ToolDefinition};

/// Provider stub that returns a fixed response and records the request.
struct StubProvider {
    name: String,
    default_model: String,
    response: String,
    fail_with: Option<String>,
    finish_reason: String,
    reasoning: Option<String>,
    last_model: std::sync::Mutex<Option<String>>,
    last_options: std::sync::Mutex<Option<ChatOptions>>,
    last_messages: std::sync::Mutex<Vec<Message>>,
}

impl StubProvider {
    fn success(name: &str, model: &str, response: &str) -> Self {
        Self {
            name: name.to_string(),
            default_model: model.to_string(),
            response: response.to_string(),
            fail_with: None,
            finish_reason: "stop".to_string(),
            reasoning: None,
            last_model: std::sync::Mutex::new(None),
            last_options: std::sync::Mutex::new(None),
            last_messages: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Override finish_reason (e.g. "length" for reasoning-budget exhaustion).
    fn with_finish_reason(mut self, fr: &str) -> Self {
        self.finish_reason = fr.to_string();
        self
    }

    /// Attach reasoning_content (thinking-mode models).
    fn with_reasoning(mut self, r: &str) -> Self {
        self.reasoning = Some(r.to_string());
        self
    }

    fn failing(name: &str, model: &str, err: &str) -> Self {
        Self {
            name: name.to_string(),
            default_model: model.to_string(),
            response: String::new(),
            fail_with: Some(err.to_string()),
            finish_reason: "stop".to_string(),
            reasoning: None,
            last_model: std::sync::Mutex::new(None),
            last_options: std::sync::Mutex::new(None),
            last_messages: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl LLMProvider for StubProvider {
    async fn chat(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        *self.last_model.lock().unwrap() = Some(model.to_string());
        *self.last_options.lock().unwrap() = Some(options.clone());
        *self.last_messages.lock().unwrap() = messages.to_vec();

        if let Some(err) = &self.fail_with {
            return Err(FailoverError::Unknown {
                provider: self.name.clone(),
                message: err.clone(),
            });
        }

        Ok(LLMResponse {
            content: self.response.clone(),
            tool_calls: Vec::new(),
            finish_reason: self.finish_reason.clone(),
            usage: Some(nemesis_providers::types::UsageInfo {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                ..Default::default()
            }),
            reasoning_content: self.reasoning.clone(),
            extra: HashMap::new(),
            raw_request_body: None,
            raw_response_body: None,
        })
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    fn name(&self) -> &str {
        &self.name
    }
}

fn llm_config_prompt_only(prompt: &str) -> HashMap<String, serde_json::Value> {
    let mut c = HashMap::new();
    c.insert("prompt".to_string(), serde_json::json!(prompt));
    c
}

#[tokio::test]
async fn test_real_llm_executor_success_path() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "hello world"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node("n1", "llm", llm_config_prompt_only("Hi"));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.error.is_none());

    let out = result.output.as_object().unwrap();
    assert_eq!(out.get("text").unwrap(), "hello world");
    assert_eq!(out.get("model").unwrap(), "stub-model");
    assert_eq!(out.get("finish_reason").unwrap(), "stop");
    let usage = out.get("usage").unwrap().as_object().unwrap();
    assert_eq!(usage.get("total_tokens").unwrap(), 15);
}

#[tokio::test]
async fn test_real_llm_executor_passes_temperature_and_max_tokens() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "ok"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);

    let mut config = llm_config_prompt_only("Hi");
    config.insert("temperature".to_string(), serde_json::json!(0.7));
    config.insert("max_tokens".to_string(), serde_json::json!(256u64));
    let node = make_node("n1", "llm", config);

    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    let captured = provider
        .last_options
        .lock()
        .unwrap()
        .clone()
        .expect("provider should have captured ChatOptions");
    assert_eq!(captured.temperature, Some(0.7));
    assert_eq!(captured.max_tokens, Some(256));
}

#[tokio::test]
async fn test_real_llm_executor_honors_explicit_model() {
    let provider = Arc::new(StubProvider::success("stub", "default-model", "ok"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);

    let mut config = llm_config_prompt_only("Hi");
    config.insert("model".to_string(), serde_json::json!("custom-7b"));
    let node = make_node("n1", "llm", config);

    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    let captured = provider.last_model.lock().unwrap().clone();
    assert_eq!(captured.as_deref(), Some("custom-7b"));
}

#[tokio::test]
async fn test_real_llm_executor_falls_back_to_default_model() {
    let provider = Arc::new(StubProvider::success("stub", "stub-default", "ok"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);

    let node = make_node("n1", "llm", llm_config_prompt_only("Hi"));
    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    let captured = provider.last_model.lock().unwrap().clone().unwrap();
    assert_eq!(captured, "stub-default");
}

#[tokio::test]
async fn test_real_llm_executor_provider_error_returns_failed_node_result() {
    // Provider errors are surfaced as a Failed NodeResult (not Err), so the
    // workflow can capture and branch on the failure state.
    let provider = Arc::new(StubProvider::failing("stub", "stub-model", "timeout"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node("n1", "llm", llm_config_prompt_only("Hi"));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.expect("Failed state should carry an error");
    assert!(err.contains("LLM provider error"));
    assert!(err.contains("timeout"));
}

#[tokio::test]
async fn test_real_llm_executor_missing_prompt_fails() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "ok"));
    let exec = RealLLMNodeExecutor::new(provider as Arc<dyn LLMProvider>);
    let node = make_node("n1", "llm", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap();
    assert!(err.contains("missing required 'prompt'"));
}

#[tokio::test]
async fn test_real_llm_executor_resolves_prompt_template() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "ok"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);

    let node = make_node("n1", "llm", llm_config_prompt_only("Hello {{name}}!"));
    let mut ctx = HashMap::new();
    ctx.insert("name".to_string(), serde_json::json!("Alice"));

    let _ = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();

    let captured = provider.last_messages.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].content, "Hello Alice!");
}

#[tokio::test]
async fn test_real_llm_executor_prepends_system_prompt() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "ok"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);

    let mut config = llm_config_prompt_only("Hi");
    config.insert(
        "system_prompt".to_string(),
        serde_json::json!("You are a robot."),
    );
    let node = make_node("n1", "llm", config);

    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    let captured = provider.last_messages.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].role, "system");
    assert_eq!(captured[0].content, "You are a robot.");
    assert_eq!(captured[1].role, "user");
}

#[tokio::test]
async fn test_real_llm_executor_can_be_registered_as_llm_node() {
    // Verifies the real executor can override the default mock via
    // NodeExecutorRegistry::register("llm",...).
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "real-response"));
    let registry = NodeExecutorRegistry::new();
    registry.register(
        "llm",
        Arc::new(RealLLMNodeExecutor::new(provider as Arc<dyn LLMProvider>)),
    );

    let executor = registry
        .get("llm")
        .expect("llm executor should be registered");
    let node = make_node("n1", "llm", llm_config_prompt_only("Hi"));
    let result = executor
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let out = result.output.as_object().unwrap();
    assert_eq!(out.get("text").unwrap(), "real-response");
}

// ===========================================================================
// RealToolNodeExecutor tests
// ===========================================================================

use nemesis_tools::registry::{Tool, ToolRegistry};
use nemesis_tools::types::ToolResult;

/// Minimal in-memory Tool implementation for tests.
///
/// Captures the last args it was called with and returns either a
/// pre-canned success result or an error result.
struct StubTool {
    name: String,
    canned_output: String,
    fail_with: Option<String>,
    last_args: std::sync::Mutex<Option<serde_json::Value>>,
}

impl StubTool {
    fn success(name: &str, output: &str) -> Self {
        Self {
            name: name.to_string(),
            canned_output: output.to_string(),
            fail_with: None,
            last_args: std::sync::Mutex::new(None),
        }
    }

    fn failing(name: &str, err: &str) -> Self {
        Self {
            name: name.to_string(),
            canned_output: String::new(),
            fail_with: Some(err.to_string()),
            last_args: std::sync::Mutex::new(None),
        }
    }

    fn captured_args(&self) -> Option<serde_json::Value> {
        self.last_args.lock().unwrap().clone()
    }
}

#[async_trait]
impl Tool for StubTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "stub tool for workflow tests"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        *self.last_args.lock().unwrap() = Some(args.clone());
        if let Some(err) = &self.fail_with {
            return ToolResult::error(err);
        }
        ToolResult::success(&self.canned_output)
    }
}

fn tool_config_name_only(name: &str) -> HashMap<String, serde_json::Value> {
    let mut c = HashMap::new();
    c.insert("name".to_string(), serde_json::json!(name));
    c
}

fn tool_config_with_args(
    name: &str,
    args: serde_json::Value,
) -> HashMap<String, serde_json::Value> {
    let mut c = HashMap::new();
    c.insert("name".to_string(), serde_json::json!(name));
    c.insert("args".to_string(), args);
    c
}

#[tokio::test]
async fn test_real_tool_executor_calls_registered_tool() {
    let registry = Arc::new(ToolRegistry::new());
    let stub = Arc::new(StubTool::success("weather", "sunny, 22C"));
    registry.register(stub as Arc<dyn Tool>);

    let exec = RealToolNodeExecutor::new(Arc::clone(&registry));
    let node = make_node("n1", "tool", tool_config_name_only("weather"));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Completed);
    assert!(result.error.is_none());
    let out = result.output.as_object().unwrap();
    assert_eq!(out.get("tool").unwrap(), "weather");
    assert_eq!(out.get("result").unwrap(), "sunny, 22C");
}

#[tokio::test]
async fn test_real_tool_executor_passes_args_through() {
    let registry = Arc::new(ToolRegistry::new());
    let stub = Arc::new(StubTool::success("echo", ""));
    registry.register(stub.clone() as Arc<dyn Tool>);

    let exec = RealToolNodeExecutor::new(Arc::clone(&registry));
    let args = serde_json::json!({"city": "Tokyo", "units": "metric"});
    let node = make_node("n1", "tool", tool_config_with_args("echo", args));
    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    let captured = stub.captured_args().expect("tool should have been invoked");
    assert_eq!(captured["city"], "Tokyo");
    assert_eq!(captured["units"], "metric");
}

/// ScriptNodeExecutor WITH a tool registry that has `run_script` must delegate
/// to it (the sandbox-aware path — run_script is a MOVE_TOOL, so it is
/// contained by RemoteExecutorTool when executor separation is on). This test
/// mocks run_script's structured {stdout,stderr,exit_code} contract (no
/// Sandboxie box needed) and verifies:
///   1. the node actually calls run_script (not the direct-spawn fallback),
///   2. it passes language-resolved interpreter/flag + the script,
///   3. the structured output is mapped back into {stdout,stderr,exit_code,language}.
#[tokio::test]
async fn test_script_node_delegates_to_run_script_tool() {
    let registry = Arc::new(ToolRegistry::new());
    let stub = Arc::new(StubTool::success(
        "run_script",
        r#"{"stdout":"delegated-out\n","stderr":"","exit_code":0}"#,
    ));
    let stub_handle = stub.clone();
    registry.register(stub as Arc<dyn Tool>);

    let exec = ScriptNodeExecutor::with_tools(Arc::clone(&registry));
    let mut config = HashMap::new();
    config.insert(
        "script".to_string(),
        serde_json::json!("echo delegated-out"),
    );
    config.insert("language".to_string(), serde_json::json!("bash"));
    let node = make_node("n1", "script", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    // (1) run_script was actually called (not the fallback)…
    let captured = stub_handle
        .captured_args()
        .expect("run_script should have been called via the registry");
    // (2) …with the language-resolved interpreter/flag + the script body.
    // interpreter 经 resolve_posix_shell_path 二次解析（Windows
    // 上裸 "bash" 经 PATH 恒命中 System32 的 WSL launcher 空壳），断言对齐
    // 单一真相源而非钉住平台相关字面量。
    assert_eq!(
        captured["interpreter"].as_str(),
        Some(nemesis_tools::shell::resolve_posix_shell_path("bash").as_str())
    );
    assert_eq!(captured["flag"].as_str(), Some("-c"));
    assert_eq!(captured["script"].as_str(), Some("echo delegated-out"));

    // (3) structured output mapped back, Completed state, no error.
    assert_eq!(result.state, ExecutionState::Completed);
    assert!(
        result.error.is_none(),
        "unexpected error: {:?}",
        result.error
    );
    assert_eq!(
        result.output["stdout"].as_str().unwrap().trim(),
        "delegated-out"
    );
    assert_eq!(result.output["stderr"].as_str(), Some(""));
    assert_eq!(result.output["exit_code"].as_i64(), Some(0));
    assert_eq!(result.output["language"].as_str(), Some("bash"));
}

/// When run_script returns a nonzero exit code (encoded in the struct, not an
/// Err), the script node must surface Failed state + an error message — same
/// as the direct-spawn path does.
#[tokio::test]
async fn test_script_node_run_script_failure_marks_node_failed() {
    let registry = Arc::new(ToolRegistry::new());
    registry.register(Arc::new(StubTool::success(
        "run_script",
        r#"{"stdout":"partial\n","stderr":"boom","exit_code":3}"#,
    )) as Arc<dyn Tool>);

    let exec = ScriptNodeExecutor::with_tools(registry);
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!("failing cmd"));
    config.insert("language".to_string(), serde_json::json!("bash"));
    let node = make_node("n1", "script", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    assert_eq!(result.output["exit_code"].as_i64(), Some(3));
    assert_eq!(result.output["stderr"].as_str(), Some("boom"));
    assert!(result.error.as_ref().unwrap().contains("3"));
}

#[tokio::test]
async fn test_real_tool_executor_resolves_template_in_args() {
    let registry = Arc::new(ToolRegistry::new());
    let stub = Arc::new(StubTool::success("echo", ""));
    registry.register(stub.clone() as Arc<dyn Tool>);

    let exec = RealToolNodeExecutor::new(Arc::clone(&registry));

    let mut ctx = HashMap::new();
    ctx.insert("city".to_string(), serde_json::json!("Paris"));

    // String field with {{city}} placeholder + nested object.
    let args = serde_json::json!({
        "query": "weather in {{city}}",
        "nested": {"location": "{{city}}", "count": 3},
        "plain": 42,
    });
    let node = make_node("n1", "tool", tool_config_with_args("echo", args));
    let _ = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();

    let captured = stub.captured_args().expect("tool should have been invoked");
    assert_eq!(captured["query"], "weather in Paris");
    assert_eq!(captured["nested"]["location"], "Paris");
    assert_eq!(captured["nested"]["count"], 3);
    assert_eq!(captured["plain"], 42);
}

#[tokio::test]
async fn test_real_tool_executor_surfaces_tool_error_as_failed_state() {
    let registry = Arc::new(ToolRegistry::new());
    let stub = Arc::new(StubTool::failing("db", "connection refused"));
    registry.register(stub as Arc<dyn Tool>);

    let exec = RealToolNodeExecutor::new(Arc::clone(&registry));
    let node = make_node("n1", "tool", tool_config_name_only("db"));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    // Tool errors become a Failed NodeResult (not Err) so the workflow can
    // branch on failure.
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.expect("Failed state should carry an error");
    assert!(err.contains("tool 'db' error"));
    assert!(err.contains("connection refused"));
}

#[tokio::test]
async fn test_real_tool_executor_missing_name_fails() {
    let registry = Arc::new(ToolRegistry::new());
    let exec = RealToolNodeExecutor::new(Arc::clone(&registry));
    let node = make_node("n1", "tool", HashMap::new());
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap();
    assert!(err.contains("missing required 'name'"));
}

#[tokio::test]
async fn test_real_tool_executor_unknown_tool_returns_failed() {
    let registry = Arc::new(ToolRegistry::new());
    // Registry is empty - tool lookup will fail inside ToolRegistry::execute.
    let exec = RealToolNodeExecutor::new(Arc::clone(&registry));
    let node = make_node("n1", "tool", tool_config_name_only("does_not_exist"));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap();
    // ToolRegistry::error result: "tool \"does_not_exist\" not found"
    assert!(err.contains("does_not_exist"));
}

#[tokio::test]
async fn test_real_tool_executor_accepts_legacy_tool_key() {
    // Existing workflows use config["tool"] instead of config["name"].
    // Both should work.
    let registry = Arc::new(ToolRegistry::new());
    let stub = Arc::new(StubTool::success("legacy_tool", "ok"));
    registry.register(stub as Arc<dyn Tool>);

    let exec = RealToolNodeExecutor::new(Arc::clone(&registry));
    let mut config = HashMap::new();
    config.insert("tool".to_string(), serde_json::json!("legacy_tool"));
    let node = make_node("n1", "tool", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Completed);
    let out = result.output.as_object().unwrap();
    assert_eq!(out.get("tool").unwrap(), "legacy_tool");
}

#[tokio::test]
async fn test_real_tool_executor_can_be_registered_as_tool_node() {
    // Verifies the real executor can override the default mock via
    // NodeExecutorRegistry::register("tool",...).
    let registry = Arc::new(ToolRegistry::new());
    let stub = Arc::new(StubTool::success("ping", "pong"));
    registry.register(stub as Arc<dyn Tool>);

    let node_registry = NodeExecutorRegistry::new();
    node_registry.register(
        "tool",
        Arc::new(RealToolNodeExecutor::new(Arc::clone(&registry))),
    );

    let executor = node_registry
        .get("tool")
        .expect("tool executor should be registered");
    let node = make_node("n1", "tool", tool_config_name_only("ping"));
    let result = executor
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let out = result.output.as_object().unwrap();
    assert_eq!(out.get("result").unwrap(), "pong");
}

#[tokio::test]
async fn test_real_tool_executor_defaults_args_to_null() {
    // If config has no "args" key, the tool still gets called (with null).
    let registry = Arc::new(ToolRegistry::new());
    let stub = Arc::new(StubTool::success("noop", "done"));
    registry.register(stub.clone() as Arc<dyn Tool>);

    let exec = RealToolNodeExecutor::new(Arc::clone(&registry));
    let node = make_node("n1", "tool", tool_config_name_only("noop"));
    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    let captured = stub.captured_args().expect("tool should have been invoked");
    assert!(captured.is_null());
}

// ---------------------------------------------------------------------------
// QuestionClassifierNodeExecutor tests (1b-)
// ---------------------------------------------------------------------------

fn classifier_config(
    question: &str,
    classes: &[(&str, &str)],
) -> HashMap<String, serde_json::Value> {
    let classes_json: Vec<serde_json::Value> = classes
        .iter()
        .map(|(id, desc)| serde_json::json!({"id": id, "description": desc}))
        .collect();
    HashMap::from([
        ("question".to_string(), serde_json::json!(question)),
        (
            "classes".to_string(),
            serde_json::Value::Array(classes_json),
        ),
    ])
}

#[tokio::test]
async fn test_question_classifier_success_first_attempt() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "billing"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "classify",
        "question_classifier",
        classifier_config(
            "I want a refund",
            &[
                ("billing", "questions about invoices, refunds, payments"),
                ("support", "technical issues"),
                ("sales", "purchase inquiries"),
            ],
        ),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Completed);
    let out = result.output.as_object().unwrap();
    assert_eq!(out.get("class_id").unwrap(), "billing");
    assert_eq!(out.get("attempts").unwrap(), 1);
    // First-attempt confidence is 1.0.
    let confidence = out.get("confidence").unwrap().as_f64().unwrap();
    assert!(
        confidence > 0.99,
        "expected confidence 1.0, got {}",
        confidence
    );
}

#[tokio::test]
async fn test_question_classifier_strips_wrapper_punctuation() {
    // LLM often wraps the id in quotes / periods. The parser should clean it.
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "\"sales.\""));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "classify",
        "question_classifier",
        classifier_config(
            "How much is the pro plan?",
            &[("billing", "..."), ("sales", "...")],
        ),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["class_id"], "sales");
}

#[tokio::test]
async fn test_question_classifier_takes_first_token_when_prose_follows() {
    // Defensive parse: "billing\n(because invoice)" → "billing"
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        "billing\n(because the user mentioned invoices)",
    ));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "classify",
        "question_classifier",
        classifier_config("refund please", &[("billing", "..."), ("support", "...")]),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["class_id"], "billing");
}

#[tokio::test]
async fn test_question_classifier_fails_on_unknown_class() {
    // Stub returns "hr" but only ["billing","support"] are valid.
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "hr"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = classifier_config("help", &[("billing", "..."), ("support", "...")]);
    config.insert("max_attempts".to_string(), serde_json::json!(2));
    let node = make_node("classify", "question_classifier", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("failed after 2 attempts")
    );
}

#[tokio::test]
async fn test_question_classifier_missing_question_fails() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "billing"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = HashMap::new();
    config.insert(
        "classes".to_string(),
        serde_json::json!([{"id": "billing", "description": "..."}]),
    );
    let node = make_node("classify", "question_classifier", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("missing required 'question'")
    );
}

#[tokio::test]
async fn test_question_classifier_missing_classes_fails() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "billing"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = HashMap::new();
    config.insert("question".to_string(), serde_json::json!("hello"));
    let node = make_node("classify", "question_classifier", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("missing required 'classes'")
    );
}

#[tokio::test]
async fn test_question_classifier_empty_classes_fails() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "billing"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "classify",
        "question_classifier",
        classifier_config("hello", &[]),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(result.error.as_ref().unwrap().contains("empty 'classes'"));
}

#[tokio::test]
async fn test_question_classifier_resolves_template_in_question() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "support"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "classify",
        "question_classifier",
        classifier_config("{{user_msg}}", &[("support", "...")]),
    );
    let ctx = HashMap::from([("user_msg".to_string(), serde_json::json!("the app crashed"))]);

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["class_id"], "support");
}

#[tokio::test]
async fn test_question_classifier_provider_error_retries_then_fails() {
    let provider = Arc::new(StubProvider::failing("stub", "stub-model", "rate limited"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = classifier_config("hello", &[("billing", "...")]);
    config.insert("max_attempts".to_string(), serde_json::json!(2));
    let node = make_node("classify", "question_classifier", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_ref().unwrap();
    assert!(err.contains("failed after 2 attempts"));
    assert!(err.contains("rate limited"));
}

#[tokio::test]
async fn test_question_classifier_uses_default_temperature_zero() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "billing"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "classify",
        "question_classifier",
        classifier_config("hi", &[("billing", "...")]),
    );

    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let last_options = provider.last_options.lock().unwrap().clone().unwrap();
    assert_eq!(last_options.temperature, Some(0.0));
}

#[test]
fn parse_classifier_output_handles_bare_id() {
    assert_eq!(
        parse_classifier_output("billing"),
        Some("billing".to_string())
    );
}

#[test]
fn parse_classifier_output_trims_punctuation() {
    assert_eq!(
        parse_classifier_output("  \"billing.\"  "),
        Some("billing".to_string())
    );
    assert_eq!(
        parse_classifier_output("'sales',"),
        Some("sales".to_string())
    );
}

#[test]
fn parse_classifier_output_takes_first_token_from_prose() {
    assert_eq!(
        parse_classifier_output("billing because invoice"),
        Some("billing".to_string())
    );
}

#[test]
fn parse_classifier_output_returns_none_for_empty() {
    assert_eq!(parse_classifier_output("   "), None);
    assert_eq!(parse_classifier_output(""), None);
}

// ---------------------------------------------------------------------------
// ParameterExtractorNodeExecutor tests (1b-)
// ---------------------------------------------------------------------------

/// Build a parameter_extractor config from a text + a list of
/// `(name, type, description, required)` tuples.
fn extractor_config(
    text: &str,
    params: &[(&str, &str, &str, bool)],
) -> HashMap<String, serde_json::Value> {
    let params_json: Vec<serde_json::Value> = params
        .iter()
        .map(|(name, ty, desc, req)| {
            serde_json::json!({
                "name": name,
                "type": ty,
                "description": desc,
                "required": req,
            })
        })
        .collect();
    HashMap::from([
        ("text".to_string(), serde_json::json!(text)),
        (
            "parameters".to_string(),
            serde_json::Value::Array(params_json),
        ),
    ])
}

#[tokio::test]
async fn test_extractor_returns_valid_json() {
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        r#"{"name":"Alice","age":30}"#,
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config(
            "Hi, I'm Alice and I'm 30 years old.",
            &[
                ("name", "string", "user's name", true),
                ("age", "number", "user's age", false),
            ],
        ),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Completed);
    let out = result.output.as_object().unwrap();
    let params = out.get("parameters").unwrap().as_object().unwrap();
    assert_eq!(params.get("name").unwrap(), "Alice");
    assert_eq!(params.get("age").unwrap(), 30);
    assert_eq!(out.get("attempts").unwrap(), 1);
}

#[tokio::test]
async fn test_extractor_handles_partial_data() {
    // Only name is extractable; the optional `email` field should be filled
    // with null (not omitted) so downstream nodes see a stable shape.
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        r#"{"name":"Bob"}"#,
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config(
            "I'm Bob.",
            &[
                ("name", "string", "name", true),
                ("email", "string", "email", false),
            ],
        ),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    let params = result.output["parameters"].as_object().unwrap();
    assert_eq!(params.get("name").unwrap(), "Bob");
    assert!(params.get("email").unwrap().is_null());
}

#[tokio::test]
async fn test_extractor_fills_missing_optional_with_null() {
    // LLM returns only the required field; optional ones are added by normalizer.
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        r#"{"city":"NYC"}"#,
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config(
            "lives in NYC",
            &[
                ("city", "string", "city", true),
                ("country", "string", "country", false),
                ("zip", "string", "zip code", false),
            ],
        ),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let params = result.output["parameters"].as_object().unwrap();
    assert_eq!(params.len(), 3, "all declared fields should appear");
    assert_eq!(params.get("city").unwrap(), "NYC");
    assert!(params.get("country").unwrap().is_null());
    assert!(params.get("zip").unwrap().is_null());
}

#[tokio::test]
async fn test_extractor_strips_markdown_fence() {
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        "```json\n{\"name\":\"Carol\"}\n```",
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config("Carol", &[("name", "string", "name", true)]),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["parameters"]["name"], "Carol");
}

#[tokio::test]
async fn test_extractor_extracts_json_from_prose() {
    // LLM wraps the JSON with chatty text — parser should still find the {...} region.
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        "Sure, here's the JSON:\n{\"name\":\"Dave\"}\nLet me know if you need anything else!",
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config("Dave", &[("name", "string", "name", true)]),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["parameters"]["name"], "Dave");
}

#[tokio::test]
async fn test_extractor_retry_on_invalid_json() {
    use std::sync::atomic::AtomicUsize;

    // First call returns junk; second call returns valid JSON.
    struct TwoPhase {
        attempts: AtomicUsize,
        first: String,
        second: String,
    }
    #[async_trait]
    impl LLMProvider for TwoPhase {
        fn name(&self) -> &str {
            "two-phase"
        }
        fn default_model(&self) -> &str {
            "stub-model"
        }
        async fn chat(
            &self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
            _model: &str,
            _options: &ChatOptions,
        ) -> Result<LLMResponse, FailoverError> {
            let n = self
                .attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let content = if n == 0 {
                self.first.clone()
            } else {
                self.second.clone()
            };
            Ok(LLMResponse {
                content,
                tool_calls: Vec::new(),
                finish_reason: "stop".to_string(),
                usage: None,
                reasoning_content: None,
                extra: HashMap::new(),
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    let provider = Arc::new(TwoPhase {
        attempts: AtomicUsize::new(0),
        first: "this is not json at all".to_string(),
        second: r#"{"name":"Eve"}"#.to_string(),
    });
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config("Eve", &[("name", "string", "name", true)]),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["parameters"]["name"], "Eve");
    assert_eq!(result.output["attempts"], 2);
}

#[tokio::test]
async fn test_extractor_fails_when_required_missing_after_retries() {
    // LLM never emits the required field — should exhaust retries and fail.
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        r#"{"email":"a@b.com"}"#,
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut cfg = extractor_config(
        "contact info",
        &[
            ("name", "string", "name", true),
            ("email", "string", "email", false),
        ],
    );
    cfg.insert("max_attempts".to_string(), serde_json::json!(2));
    let node = make_node("extract", "parameter_extractor", cfg);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_ref().unwrap();
    assert!(err.contains("failed after 2 attempts"), "got: {}", err);
    assert!(err.contains("missing required"), "got: {}", err);
    assert!(err.contains("name"), "got: {}", err);
}

#[tokio::test]
async fn test_extractor_missing_text_fails() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "{}"));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut cfg = HashMap::new();
    cfg.insert(
        "parameters".to_string(),
        serde_json::json!([{"name": "x", "type": "string", "description": "", "required": false}]),
    );
    let node = make_node("extract", "parameter_extractor", cfg);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("missing required 'text'")
    );
}

#[tokio::test]
async fn test_extractor_missing_parameters_fails() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "{}"));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut cfg = HashMap::new();
    cfg.insert("text".to_string(), serde_json::json!("hello"));
    let node = make_node("extract", "parameter_extractor", cfg);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("missing required 'parameters'")
    );
}

#[tokio::test]
async fn test_extractor_empty_parameters_fails() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "{}"));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config("hello", &[]),
    );

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("empty 'parameters'")
    );
}

#[tokio::test]
async fn test_extractor_resolves_template_in_text() {
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        r#"{"name":"Frank"}"#,
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config("{{user_input}}", &[("name", "string", "name", true)]),
    );
    let ctx = HashMap::from([(
        "user_input".to_string(),
        serde_json::json!("My name is Frank"),
    )]);

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["parameters"]["name"], "Frank");

    // The provider should have seen the resolved text, not the raw template.
    let last = provider.last_messages.lock().unwrap().clone();
    assert_eq!(last[1].content, "My name is Frank");
}

#[tokio::test]
async fn test_extractor_default_temperature_zero() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "{}"));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config("hi", &[("x", "string", "", false)]),
    );

    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let last_options = provider.last_options.lock().unwrap().clone().unwrap();
    assert_eq!(last_options.temperature, Some(0.0));
}

#[tokio::test]
async fn test_extractor_provider_error_retries_then_fails() {
    let provider = Arc::new(StubProvider::failing("stub", "stub-model", "rate limited"));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut cfg = extractor_config("hi", &[("x", "string", "", true)]);
    cfg.insert("max_attempts".to_string(), serde_json::json!(2));
    let node = make_node("extract", "parameter_extractor", cfg);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_ref().unwrap();
    assert!(err.contains("failed after 2 attempts"));
    assert!(err.contains("rate limited"));
}

#[test]
fn parse_json_object_handles_bare_object() {
    let v = parse_json_object(r#"{"a":1}"#).unwrap();
    assert_eq!(v["a"], 1);
}

#[test]
fn parse_json_object_strips_fences() {
    let v = parse_json_object("```json\n{\"a\":1}\n```").unwrap();
    assert_eq!(v["a"], 1);
    let v = parse_json_object("```\n{\"a\":1}\n```").unwrap();
    assert_eq!(v["a"], 1);
}

#[test]
fn parse_json_object_extracts_from_prose() {
    let v = parse_json_object("here you go:\n{\"a\":1}\nenjoy!").unwrap();
    assert_eq!(v["a"], 1);
}

#[test]
fn parse_json_object_rejects_non_object() {
    // Array parses as JSON but is rejected because we need an object.
    assert!(parse_json_object("[1,2,3]").is_err());
    assert!(parse_json_object("\"string\"").is_err());
    assert!(parse_json_object("not json at all").is_err());
    assert!(parse_json_object("").is_err());
}

// ---------------------------------------------------------------------------
// AgentNodeExecutor tests (1b-)
// ---------------------------------------------------------------------------

/// Records each `run_direct` invocation so tests can assert against them.
#[derive(Clone)]
struct CapturedCall {
    prompt: String,
    agent_id: String,
    max_turns: u32,
    model: Option<String>,
}

/// Test runner that returns a queued response and remembers the last call.
struct StubAgentRunner {
    response: String,
    fail_with: Option<String>,
    tools_used: Vec<String>,
    last_call: std::sync::Mutex<Option<CapturedCall>>,
    call_count: std::sync::atomic::AtomicUsize,
}

impl StubAgentRunner {
    fn success(response: &str, tools: &[&str]) -> Self {
        Self {
            response: response.to_string(),
            fail_with: None,
            tools_used: tools.iter().map(|s| s.to_string()).collect(),
            last_call: std::sync::Mutex::new(None),
            call_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn failing(err: &str) -> Self {
        Self {
            response: String::new(),
            fail_with: Some(err.to_string()),
            tools_used: Vec::new(),
            last_call: std::sync::Mutex::new(None),
            call_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.call_count.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl AgentRunner for StubAgentRunner {
    async fn run_direct(
        &self,
        prompt: &str,
        agent_id: &str,
        max_turns: u32,
        model: Option<&str>,
    ) -> Result<AgentRunResult, String> {
        self.call_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *self.last_call.lock().unwrap() = Some(CapturedCall {
            prompt: prompt.to_string(),
            agent_id: agent_id.to_string(),
            max_turns,
            model: model.map(|s| s.to_string()),
        });
        if let Some(e) = &self.fail_with {
            return Err(e.clone());
        }
        Ok(AgentRunResult {
            response: self.response.clone(),
            tools_used: self.tools_used.clone(),
        })
    }
}

fn agent_config(prompt: &str) -> HashMap<String, serde_json::Value> {
    HashMap::from([("prompt".to_string(), serde_json::json!(prompt))])
}

#[tokio::test]
async fn test_agent_node_executes() {
    let runner = Arc::new(StubAgentRunner::success("all done", &["weather", "memory"]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);
    let node = make_node("agent", "agent", agent_config("What's the weather?"));

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Completed);
    let out = result.output.as_object().unwrap();
    assert_eq!(out.get("response").unwrap(), "all done");
    let tools = out.get("tools_used").unwrap().as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0], "weather");
    assert_eq!(tools[1], "memory");

    // Default agent_id and max_turns.
    assert_eq!(out.get("agent_id").unwrap(), "workflow_agent");
    assert_eq!(out.get("max_turns").unwrap(), 5);

    // The runner saw the resolved prompt.
    let captured = runner.last_call.lock().unwrap().clone().unwrap();
    assert_eq!(captured.prompt, "What's the weather?");
    assert_eq!(captured.agent_id, "workflow_agent");
    assert_eq!(captured.max_turns, 5);
}

#[tokio::test]
async fn test_agent_node_max_turns_out_of_u32_domain_loud_fail() {
    // BUG-20261227-067：max_turns=2^32+10 裸 as u32 会回绕成 10（轮次预算
    // 语义悄悄变成另一个合法值）；修复后节点 loud 失败并携带域说明，
    // runner 不得被调用。
    let runner = Arc::new(StubAgentRunner::success("done", &[]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);
    let mut cfg = agent_config("p");
    cfg.insert(
        "max_turns".to_string(),
        serde_json::json!(u32::MAX as u64 + 10),
    );
    let node = make_node("agent", "agent", cfg);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .as_deref()
            .unwrap_or("")
            .contains("超出 u32 域"),
        "错误须携带域说明: {:?}",
        result.error
    );
    assert_eq!(runner.calls(), 0, "runner 不得被调用");
}

#[tokio::test]
async fn test_agent_node_role_prepends_template() {
    // role 字段：模板前置进 prompt（模板在前、节点指令在后），未知 slug
    // 诚实节点失败并列合法清单；空/缺省 = 无模板（旧行为）。
    let runner = Arc::new(StubAgentRunner::success("done", &[]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);

    // 已知角色：prompt = 模板 + 分隔 + 原 prompt。
    let mut cfg = agent_config("审计这次提交");
    cfg.insert("role".to_string(), serde_json::json!("reviewer"));
    let node = make_node("agent", "agent", cfg);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    let captured = runner.last_call.lock().unwrap().clone().unwrap();
    assert!(
        captured.prompt.starts_with("# 角色：评审员"),
        "模板必须前置，实际开头: {:.40}",
        captured.prompt
    );
    assert!(captured.prompt.contains("## 硬边界"));
    assert!(
        captured.prompt.ends_with("审计这次提交"),
        "节点指令必须在模板之后"
    );

    // 未知角色：节点 Failed，错误信息列合法角色。
    let mut bad = agent_config("x");
    bad.insert("role".to_string(), serde_json::json!("nope"));
    let node = make_node("agent", "agent", bad);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap_or_default();
    assert!(err.contains("未知角色 'nope'"), "实际: {err}");
    assert!(err.contains("test_runner"), "错误应列合法清单，实际: {err}");
    assert_eq!(runner.calls(), 1, "未知角色不得触达 runner");

    // 空/缺省 role：prompt 原样（旧行为不回归）。
    let mut blank = agent_config("原样任务");
    blank.insert("role".to_string(), serde_json::json!(""));
    let node = make_node("agent", "agent", blank);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    let captured = runner.last_call.lock().unwrap().clone().unwrap();
    assert_eq!(captured.prompt, "原样任务");
}

#[tokio::test]
async fn test_agent_node_respects_max_turns() {
    let runner = Arc::new(StubAgentRunner::success("ok", &[]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);
    let mut cfg = agent_config("hello");
    cfg.insert("max_turns".to_string(), serde_json::json!(12));
    cfg.insert("agent_id".to_string(), serde_json::json!("custom_agent"));
    let node = make_node("agent", "agent", cfg);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let captured = runner.last_call.lock().unwrap().clone().unwrap();
    assert_eq!(captured.max_turns, 12);
    assert_eq!(captured.agent_id, "custom_agent");
}

#[tokio::test]
async fn test_agent_node_error_propagation() {
    let runner = Arc::new(StubAgentRunner::failing("model timeout"));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);
    let node = make_node("agent", "agent", agent_config("hello"));

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_ref().unwrap();
    assert!(err.contains("agent error"), "got: {}", err);
    assert!(err.contains("model timeout"), "got: {}", err);
}

#[tokio::test]
async fn test_agent_node_missing_prompt_fails() {
    let runner = Arc::new(StubAgentRunner::success("never called", &[]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);
    let node = make_node("agent", "agent", HashMap::new());

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("missing required 'prompt'")
    );
    // The runner should NOT have been called.
    assert_eq!(runner.calls(), 0);
}

#[tokio::test]
async fn test_agent_node_resolves_template_in_prompt() {
    let runner = Arc::new(StubAgentRunner::success("ok", &[]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);
    let node = make_node(
        "agent",
        "agent",
        agent_config("Tell {{name}} about {{topic}}"),
    );
    let ctx = HashMap::from([
        ("name".to_string(), serde_json::json!("Alice")),
        ("topic".to_string(), serde_json::json!("quantum physics")),
    ]);

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let captured = runner.last_call.lock().unwrap().clone().unwrap();
    assert_eq!(captured.prompt, "Tell Alice about quantum physics");
}

// ===========================================================================
// Regression tests for audit bug fixes
// ===========================================================================

/// Delay executor must use seconds (not millis) for the `seconds`
/// field — the form label is "等待秒数" and the previous `from_millis(secs)`
/// made `seconds=2` wait only 2ms.
#[tokio::test]
async fn test_delay_uses_seconds_unit_for_output_field() {
    let exec = DelayNodeExecutor;
    let mut config = HashMap::new();
    config.insert("seconds".to_string(), serde_json::json!(3));
    let node = make_node("delay", "delay", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    // Field name + value both reflect "seconds" semantics (f64 — fractional ok).
    assert_eq!(result.output["delayed_seconds"].as_f64().unwrap(), 3.0);
    // Old (buggy) field name must NOT be present — tests following this
    // contract shouldn't see ghost data from the millis era.
    assert!(result.output.get("delayed_ms").is_none());
}

/// Script executor must route "bat" / "cmd" languages to cmd.exe,
/// not fall through to bash. Verified at the pure helper level so the test
/// doesn't need to actually spawn cmd.exe.
#[test]
fn test_script_interpreter_for_bat_language() {
    let (interpreter, ext, flag) = select_script_interpreter("bat");
    assert_eq!(interpreter, "cmd");
    assert_eq!(ext, ".bat");
    assert_eq!(flag, "/C");

    // "cmd" spelling should also work.
    let (interpreter2, _, _) = select_script_interpreter("cmd");
    assert_eq!(interpreter2, "cmd");
}

/// HumanReview executor must resolve `{{var}}` in the `message`
/// field so reviewers see actual content (placeholder shows
/// `请审核是否发送给客户：{{draft}}`).
#[tokio::test]
async fn test_human_review_resolves_template_in_message() {
    let exec = HumanReviewNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "message".to_string(),
        serde_json::json!("Review draft: {{draft}}"),
    );
    let node = make_node("review", "human_review", config);
    let ctx = HashMap::from([("draft".to_string(), serde_json::json!("hello world"))]);

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Waiting);
    assert_eq!(
        result.output["message"].as_str().unwrap(),
        "Review draft: hello world"
    );
}

/// RealLLMNodeExecutor must resolve `{{var}}` in system_prompt
/// (form provides a variable picker on the system_prompt field).
#[tokio::test]
async fn test_real_llm_executor_resolves_system_prompt_template() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "ok"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);

    let mut config = HashMap::new();
    config.insert("prompt".to_string(), serde_json::json!("Hi"));
    config.insert(
        "system_prompt".to_string(),
        serde_json::json!("You are talking to {{user_name}}"),
    );
    let node = make_node("n1", "llm", config);
    let ctx = HashMap::from([("user_name".to_string(), serde_json::json!("Alice"))]);

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    // First message should be the resolved system prompt.
    let messages = provider.last_messages.lock().unwrap();
    assert_eq!(messages[0].role, "system");
    assert_eq!(messages[0].content, "You are talking to Alice");
}

/// SubWorkflowNodeExecutor must resolve `{{var}}` inside string
/// values of the `input` config map (form placeholder is `{{user_input}}`).
/// Older code did exact-key lookup so `{{user_input}}` never matched.
#[tokio::test]
async fn test_sub_workflow_resolves_template_in_input_values() {
    use crate::engine::WorkflowEngine;
    use crate::types::Workflow;

    let engine = WorkflowEngine::new();
    let child_wf = Workflow {
        name: "child".to_string(),
        description: String::new(),
        version: "1.0.0".to_string(),
        triggers: vec![],
        nodes: vec![NodeDef {
            id: "delay1".to_string(),
            node_type: "delay".to_string(),
            config: HashMap::from([("seconds".to_string(), serde_json::json!(0))]),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        }],
        edges: vec![],
        variables: HashMap::new(),
        metadata: HashMap::new(),
    };
    engine.register_workflow(child_wf).unwrap();

    // Wrap engine in Arc once — WorkflowEngine doesn't impl Clone.
    let engine_arc = Arc::new(engine);
    let sub_exec = SubWorkflowNodeExecutor::new(engine_arc.clone());

    // input map: { topic: "{{user_input}}" } — placeholder syntax.
    let mut config = HashMap::new();
    config.insert("workflow".to_string(), serde_json::json!("child"));
    config.insert(
        "input".to_string(),
        serde_json::json!({ "topic": "{{user_input}}" }),
    );
    let node = make_node("call", "sub_workflow", config);
    let parent_ctx = HashMap::from([("user_input".to_string(), serde_json::json!("alice"))]);

    let result = sub_exec
        .execute(&node, &parent_ctx, &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    // Verify the child execution received the resolved value in its input
    // map (sub_input → engine.run → Execution.input).
    let exec_id = result
        .metadata
        .get("execution_id")
        .unwrap()
        .as_str()
        .unwrap();
    let child_exec = engine_arc.get_execution(exec_id).await.unwrap();
    assert_eq!(
        child_exec.input.get("topic"),
        Some(&serde_json::json!("alice")),
        "input map values must resolve {{var}} placeholders against parent context"
    );
}

/// AgentNodeExecutor must pass the optional `model` config field
/// through to the runner. Previously the form collected it but the trait
/// signature didn't accept it.
#[tokio::test]
async fn test_agent_node_passes_model_to_runner() {
    let runner = Arc::new(StubAgentRunner::success("ok", &[]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);

    let mut config = agent_config("Hi");
    config.insert("model".to_string(), serde_json::json!("zhipu/glm-4.7"));
    let node = make_node("agent", "agent", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let captured = runner.last_call.lock().unwrap().clone().unwrap();
    assert_eq!(captured.model.as_deref(), Some("zhipu/glm-4.7"));
}

/// corollary: empty model field should pass None (not Some("")).
#[tokio::test]
async fn test_agent_node_omits_empty_model() {
    let runner = Arc::new(StubAgentRunner::success("ok", &[]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);

    let mut config = agent_config("Hi");
    config.insert("model".to_string(), serde_json::json!(""));
    let node = make_node("agent", "agent", config);

    let _ = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let captured = runner.last_call.lock().unwrap().clone().unwrap();
    assert!(captured.model.is_none());
}

/// Loop executor must publish `{{i}}` so condition expressions like
/// `{{i}} < 3` actually iterate the right number of times. Previously only
/// `loop_index` was inserted, so `{{i}} < 3` never resolved and the loop
/// bailed out after iter 0.
#[tokio::test]
async fn test_loop_resolves_i_template_in_condition() {
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    // No max_iterations → rely solely on condition; safety cap is 100.
    config.insert("condition".to_string(), serde_json::json!("{{i}} < 3"));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("loop1", "loop", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    // iter 0 runs unconditionally (i=0, condition skipped on i==0).
    // iter 1: i=1, cond `1 < 3` true → run.
    // iter 2: i=2, cond `2 < 3` true → run.
    // iter 3: i=3, cond `3 < 3` false → break.
    // → 3 iterations total.
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 3);
}

/// (stub path): same regression check for LoopNodeStub, since both
/// executors must honour the form contract.
#[tokio::test]
async fn test_loop_stub_resolves_i_template_in_condition() {
    let exec = LoopNodeStub;
    let mut config = HashMap::new();
    config.insert("condition".to_string(), serde_json::json!("{{i}} < 2"));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "inner", "node_type": "delay", "config": { "seconds": 0 } }
        ]),
    );
    let node = make_node("loop1", "loop", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 2);
}

/// `WorkflowEngine::new_integrated` (the gateway's entry point)
/// must register REAL parallel/loop executors that dispatch children
/// through the registry. The previous wiring left the stubs in place,
/// causing child nodes of type llm/tool/agent/etc to be silently skipped
/// with a `"status":"skipped"` marker.
///
/// We verify by inserting a custom marker executor and checking the
/// parallel child runs through it (real) vs. producing a skip marker (stub).
#[tokio::test]
async fn test_new_integrated_wires_real_parallel_executor() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let marker_calls = Arc::new(AtomicUsize::new(0));
    let marker_calls_clone = Arc::clone(&marker_calls);

    struct MarkerExec {
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl NodeExecutor for MarkerExec {
        async fn execute(
            &self,
            _node: &NodeDef,
            _context: &HashMap<String, serde_json::Value>,
            _wf_ctx: &WorkflowContext,
        ) -> Result<NodeResult, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(NodeResult {
                node_id: "marker".to_string(),
                output: serde_json::json!({ "marker_ran": true }),
                error: None,
                state: ExecutionState::Completed,
                started_at: Local::now(),
                ended_at: Local::now(),
                metadata: HashMap::new(),
            })
        }
    }

    let provider =
        Arc::new(StubProvider::success("stub", "stub-model", "ok")) as Arc<dyn LLMProvider>;
    let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
    let engine = WorkflowEngine::new_integrated(provider, tools, None);

    // Register our marker node type on the engine's registry.
    engine.node_executors.register(
        "marker",
        Arc::new(MarkerExec {
            calls: marker_calls_clone,
        }),
    );

    // Get the parallel executor the engine actually uses.
    let parallel_exec = engine.node_executors.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "m1", "node_type": "marker", "config": {} }
        ]),
    );
    let node = make_node("par", "parallel", config);

    let result = parallel_exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    // Real executor dispatched via registry → marker was called.
    // Stub would have called execute_inline_node which has no "marker" arm
    // and would have returned {status:"skipped"} without touching the
    // marker executor.
    assert_eq!(marker_calls.load(Ordering::SeqCst), 1);
    let branch_out = result.output.get("branch_0").unwrap();
    assert!(branch_out["marker_ran"].as_bool().unwrap());
}

/// corollary: same wiring check for loop.
#[tokio::test]
async fn test_new_integrated_wires_real_loop_executor() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let marker_calls = Arc::new(AtomicUsize::new(0));
    let marker_calls_clone = Arc::clone(&marker_calls);

    struct MarkerExec {
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl NodeExecutor for MarkerExec {
        async fn execute(
            &self,
            _node: &NodeDef,
            _context: &HashMap<String, serde_json::Value>,
            _wf_ctx: &WorkflowContext,
        ) -> Result<NodeResult, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(NodeResult {
                node_id: "marker".to_string(),
                output: serde_json::json!({ "marker_ran": true }),
                error: None,
                state: ExecutionState::Completed,
                started_at: Local::now(),
                ended_at: Local::now(),
                metadata: HashMap::new(),
            })
        }
    }

    let provider =
        Arc::new(StubProvider::success("stub", "stub-model", "ok")) as Arc<dyn LLMProvider>;
    let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
    let engine = WorkflowEngine::new_integrated(provider, tools, None);
    engine.node_executors.register(
        "marker",
        Arc::new(MarkerExec {
            calls: marker_calls_clone,
        }),
    );

    let loop_exec = engine.node_executors.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(2));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "m", "node_type": "marker", "config": {} }
        ]),
    );
    let node = make_node("loop1", "loop", config);

    let result = loop_exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    // 2 iterations × 1 marker child = 2 calls.
    assert_eq!(marker_calls.load(Ordering::SeqCst), 2);
}

/// QuestionClassifier system_prompt must resolve `{{var}}` so user
/// overrides can reference context (same pattern as — the executor
/// previously read system_prompt but skipped `resolve_prompt_template`).
#[tokio::test]
async fn test_question_classifier_resolves_template_in_system_prompt() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "support"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = classifier_config("the app crashed", &[("support", "...")]);
    config.insert(
        "system_prompt".to_string(),
        serde_json::json!("Classify for tenant {{tenant_id}}"),
    );
    let node = make_node("classify", "question_classifier", config);
    let ctx = HashMap::from([("tenant_id".to_string(), serde_json::json!("acme-corp"))]);

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let captured = provider.last_messages.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].role, "system");
    assert_eq!(captured[0].content, "Classify for tenant acme-corp");
}

/// ParameterExtractor system_prompt must resolve `{{var}}` so user
/// overrides can reference context (same pattern as).
#[tokio::test]
async fn test_parameter_extractor_resolves_template_in_system_prompt() {
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        r#"{"name":"Alice"}"#,
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = extractor_config("Hi, I'm Alice", &[("name", "string", "user's name", true)]);
    config.insert(
        "system_prompt".to_string(),
        serde_json::json!("Extract for locale {{locale}}"),
    );
    let node = make_node("extract", "parameter_extractor", config);
    let ctx = HashMap::from([("locale".to_string(), serde_json::json!("en-US"))]);

    let result = exec.execute(&node, &ctx, &empty_wf_ctx()).await.unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let captured = provider.last_messages.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].role, "system");
    assert_eq!(captured[0].content, "Extract for locale en-US");
}

/// HTTP executor must apply a timeout so a hung URL doesn't block
/// the workflow forever. We hit a non-routable TEST-NET-1 address that
/// won't respond, then check the executor returns within roughly the
/// configured `timeout_secs` (not the OS default ~75s). The return value
/// may be Ok or Err depending on platform — what matters is the wall clock.
#[tokio::test]
async fn test_http_executor_accepts_timeout_secs_config() {
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!("http://192.0.2.1/example"),
    );
    config.insert("method".to_string(), serde_json::json!("GET"));
    config.insert("timeout_secs".to_string(), serde_json::json!(1));
    let node = make_node("http", "http", config);

    let started = std::time::Instant::now();
    let _ = exec.execute(&node, &HashMap::new(), &empty_wf_ctx()).await;
    let elapsed = started.elapsed();

    // timeout_secs=1 should fire well under the OS-default ~75s. We allow
    // up to 5s as headroom for connection-setup latency on slow CI.
    assert!(
        elapsed.as_secs() < 5,
        "HTTP executor did not honor timeout_secs=1 — elapsed {:?}",
        elapsed
    );
}

/// On Windows, "powershell" / "pwsh" config MUST map to
/// `powershell.exe` (always pre-installed) rather than `pwsh.exe` (PowerShell
/// Core, requires separate download). Non-Windows keeps `pwsh` since that's
/// the only way to get PowerShell there.
#[test]
fn test_script_interpreter_for_powershell() {
    let (interpreter, ext, flag) = select_script_interpreter("powershell");
    assert_eq!(ext, ".ps1");
    assert_eq!(flag, "-Command");
    #[cfg(windows)]
    assert_eq!(interpreter, "powershell");
    #[cfg(not(windows))]
    assert_eq!(interpreter, "pwsh");

    // "pwsh" spelling also routes through the same arm.
    let (interpreter2, _, _) = select_script_interpreter("pwsh");
    assert_eq!(interpreter2, interpreter);
}

// ---------------------------------------------------------------------------
// LLM usage tracking (usage_store wiring for llm/question_classifier/
// parameter_extractor node executors)
// ---------------------------------------------------------------------------

/// Build a tempfile-backed DataStore so tests can verify RequestLog writes
/// without touching the user's real nemesisbot_data.db.
fn make_test_data_store() -> Arc<nemesis_data::DataStore> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("test_usage.db");
    let store = nemesis_data::DataStore::open(&db_path).expect("DataStore::open");
    // Leak the temp dir so the DB file survives for the test's lifetime —
    // SQLite keeps the file handle open via the Connection inside DataStore,
    // and the OS will reap the file when the process exits.
    std::mem::forget(tmp);
    Arc::new(store)
}

/// Wait for `created_at` to strictly exceed `before` so logs land in the
/// expected second. DataStore stores `created_at` as seconds (not ms).
fn roll_to_next_second(before: i64) {
    let target = before + 1;
    loop {
        let now = chrono::Local::now().timestamp();
        if now >= target {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[tokio::test]
async fn llm_node_records_usage_when_store_set() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "hello"));
    let store = make_test_data_store();
    let slot = new_usage_store_slot();
    {
        let mut g = slot.write();
        *g = Some(Arc::clone(&store));
    }
    let exec =
        RealLLMNodeExecutor::with_usage_store(Arc::clone(&provider) as Arc<dyn LLMProvider>, slot);

    let before = chrono::Local::now().timestamp();
    roll_to_next_second(before);
    let started = chrono::Local::now();
    let node = make_node("n1", "llm", llm_config_prompt_only("Hi"));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let end = started.timestamp() + 5;
    let summary = store.query_summary(before, end).expect("query_summary");
    assert_eq!(summary.total_requests, 1);
    assert_eq!(summary.total_input_tokens, 10);
    assert_eq!(summary.total_output_tokens, 5);
}

#[tokio::test]
async fn llm_node_does_not_panic_without_store() {
    // Default constructor — slot stays empty. Execution must succeed and
    // skip recording silently.
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "ok"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node("n1", "llm", llm_config_prompt_only("Hi"));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
}

#[tokio::test]
async fn question_classifier_records_usage_when_store_set() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "billing"));
    let store = make_test_data_store();
    let slot = new_usage_store_slot();
    {
        let mut g = slot.write();
        *g = Some(Arc::clone(&store));
    }
    let exec = QuestionClassifierNodeExecutor::with_usage_store(
        Arc::clone(&provider) as Arc<dyn LLMProvider>,
        slot,
    );

    let before = chrono::Local::now().timestamp();
    roll_to_next_second(before);
    let started = chrono::Local::now();
    let node = make_node(
        "classify",
        "question_classifier",
        classifier_config("refund please", &[("billing", "..."), ("support", "...")]),
    );
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let end = started.timestamp() + 5;
    let summary = store.query_summary(before, end).expect("query_summary");
    assert_eq!(summary.total_requests, 1);
    assert_eq!(summary.total_input_tokens, 10);
    assert_eq!(summary.total_output_tokens, 5);
}

#[tokio::test]
async fn parameter_extractor_records_usage_when_store_set() {
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        r#"{"name":"Alice","age":30}"#,
    ));
    let store = make_test_data_store();
    let slot = new_usage_store_slot();
    {
        let mut g = slot.write();
        *g = Some(Arc::clone(&store));
    }
    let exec = ParameterExtractorNodeExecutor::with_usage_store(
        Arc::clone(&provider) as Arc<dyn LLMProvider>,
        slot,
    );

    let before = chrono::Local::now().timestamp();
    roll_to_next_second(before);
    let started = chrono::Local::now();
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config(
            "Alice is 30",
            &[
                ("name", "string", "user name", true),
                ("age", "number", "user age", false),
            ],
        ),
    );
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let end = started.timestamp() + 5;
    let summary = store.query_summary(before, end).expect("query_summary");
    assert_eq!(summary.total_requests, 1);
    assert_eq!(summary.total_input_tokens, 10);
    assert_eq!(summary.total_output_tokens, 5);
}

// ---------------------------------------------------------------------------
// Regression: each retry attempt must produce a distinct RequestLog row with
// its own trace_id and per-call latency. Pre-fix, both classifier and
// extractor passed the node-level `started` into record_llm_usage inside the
// retry loop, which made every attempt collide on trace_id and report
// cumulative latency on later retries.
// ---------------------------------------------------------------------------

/// Stub provider that returns a different string on each successive chat()
/// call. Used to simulate "first attempt invalid, second attempt valid" so
/// the retry loop writes 2 RequestLog rows.
struct SequentialStubProvider {
    name: String,
    default_model: String,
    responses: std::sync::Mutex<Vec<String>>,
}

impl SequentialStubProvider {
    fn new(name: &str, model: &str, responses: Vec<String>) -> Self {
        Self {
            name: name.to_string(),
            default_model: model.to_string(),
            responses: std::sync::Mutex::new(responses),
        }
    }
}

#[async_trait]
impl LLMProvider for SequentialStubProvider {
    async fn chat(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _model: &str,
        _options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        let resp = self
            .responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| String::from("default"));
        Ok(LLMResponse {
            content: resp,
            tool_calls: Vec::new(),
            finish_reason: "stop".to_string(),
            usage: Some(nemesis_providers::types::UsageInfo {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                ..Default::default()
            }),
            reasoning_content: None,
            extra: HashMap::new(),
            raw_request_body: None,
            raw_response_body: None,
        })
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    fn name(&self) -> &str {
        &self.name
    }
}

#[tokio::test]
async fn question_classifier_records_each_retry_attempt_separately() {
    // First call returns "garbage" (not a valid class id), forcing a retry.
    // Second call returns "billing". The Vec is treated as a stack
    // (pop from end) so we list them in reverse order of intended delivery.
    let provider = Arc::new(SequentialStubProvider::new(
        "seq-stub",
        "stub-model",
        vec![String::from("billing"), String::from("garbage")],
    ));
    let store = make_test_data_store();
    let slot = new_usage_store_slot();
    {
        let mut g = slot.write();
        *g = Some(Arc::clone(&store));
    }
    let exec = QuestionClassifierNodeExecutor::with_usage_store(
        Arc::clone(&provider) as Arc<dyn LLMProvider>,
        slot,
    );

    let before = chrono::Local::now().timestamp();
    roll_to_next_second(before);
    let started = chrono::Local::now();
    let node = make_node(
        "classify",
        "question_classifier",
        classifier_config("refund please", &[("billing", "..."), ("support", "...")]),
    );
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["class_id"], "billing");

    let end = started.timestamp() + 5;
    // Two LLM calls -> two rows. Pre-fix this was still 2 rows but with the
    // same trace_id; we additionally verify distinctness below.
    let summary = store.query_summary(before, end).expect("query_summary");
    assert_eq!(summary.total_requests, 2);
    assert_eq!(summary.total_input_tokens, 20);
    assert_eq!(summary.total_output_tokens, 10);

    // Verify trace_ids are distinct (the bug pre-fix: they collided).
    let (logs, _) = store
        .query_logs(before, end, 1, 50, &nemesis_data::LogFilter::default())
        .expect("query_logs");
    assert_eq!(logs.len(), 2, "expected exactly 2 RequestLog rows");
    assert_ne!(logs[0].trace_id, logs[1].trace_id);
    for log in &logs {
        assert!(
            log.trace_id.starts_with("wf:classify:"),
            "trace_id should be prefixed with node id, got: {}",
            log.trace_id
        );
    }
}

#[tokio::test]
async fn parameter_extractor_records_each_retry_attempt_separately() {
    // First call returns invalid JSON, forcing a retry. Second call returns
    // a valid object. Stack semantics: last item is popped first.
    let provider = Arc::new(SequentialStubProvider::new(
        "seq-stub",
        "stub-model",
        vec![
            String::from(r#"{"name":"Alice","age":30}"#),
            String::from("not json at all"),
        ],
    ));
    let store = make_test_data_store();
    let slot = new_usage_store_slot();
    {
        let mut g = slot.write();
        *g = Some(Arc::clone(&store));
    }
    let exec = ParameterExtractorNodeExecutor::with_usage_store(
        Arc::clone(&provider) as Arc<dyn LLMProvider>,
        slot,
    );

    let before = chrono::Local::now().timestamp();
    roll_to_next_second(before);
    let started = chrono::Local::now();
    let node = make_node(
        "extract",
        "parameter_extractor",
        extractor_config(
            "Alice is 30",
            &[
                ("name", "string", "user name", true),
                ("age", "number", "user age", false),
            ],
        ),
    );
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let end = started.timestamp() + 5;
    let summary = store.query_summary(before, end).expect("query_summary");
    assert_eq!(summary.total_requests, 2);

    let (logs, _) = store
        .query_logs(before, end, 1, 50, &nemesis_data::LogFilter::default())
        .expect("query_logs");
    assert_eq!(logs.len(), 2);
    assert_ne!(logs[0].trace_id, logs[1].trace_id);
}

// ---------------------------------------------------------------------------
// forEach loop mode (`mode: foreach`) + `resolve_items_list` helper
// ---------------------------------------------------------------------------

/// Test-only executor that echoes the current `{{item}}` / `{{item_index}}`
/// from the loop context, so forEach element binding is observable. (The
/// built-in `LLMNodeExecutor` stub doesn't resolve templates, so it can't
/// surface the bound value.)
struct LoopEchoItemExecutor;

#[async_trait::async_trait]
impl NodeExecutor for LoopEchoItemExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let now = Local::now();
        let item = context
            .get("item")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let idx = context
            .get("item_index")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({ "item": item, "item_index": idx }),
            error: None,
            state: ExecutionState::Completed,
            started_at: now,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

#[test]
fn test_resolve_items_list_array_literal() {
    let ctx = HashMap::new();
    let raw = serde_json::json!(["a", "b", "c"]);
    let list = resolve_items_list(&raw, &ctx).unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].as_str().unwrap(), "a");
}

#[test]
fn test_resolve_items_list_single_ref_to_array() {
    // A `{{node.field}}` key stored in context holds the raw array; the single
    // ref must extract it without stringifying.
    let mut ctx = HashMap::new();
    ctx.insert("node.output".to_string(), serde_json::json!(["x", "y"]));
    let raw = serde_json::json!("{{node.output}}");
    let list = resolve_items_list(&raw, &ctx).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[1].as_str().unwrap(), "y");
}

#[test]
fn test_resolve_items_list_json_array_string() {
    let ctx = HashMap::new();
    let raw = serde_json::json!("[1, 2, 3]");
    let list = resolve_items_list(&raw, &ctx).unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[2].as_i64().unwrap(), 3);
}

#[test]
fn test_resolve_items_list_line_split() {
    let ctx = HashMap::new();
    let raw = serde_json::json!("https://a.com\nhttps://b.com\n\nhttps://c.com");
    let list = resolve_items_list(&raw, &ctx).unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].as_str().unwrap(), "https://a.com");
}

#[test]
fn test_resolve_items_list_empty() {
    let ctx = HashMap::new();
    assert!(
        resolve_items_list(&serde_json::json!(""), &ctx)
            .unwrap()
            .is_empty()
    );
    assert!(
        resolve_items_list(&serde_json::json!([]), &ctx)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn test_loop_foreach_string_array() {
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register("echo_item", std::sync::Arc::new(LoopEchoItemExecutor));
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("foreach"));
    config.insert("items".to_string(), serde_json::json!(["a", "b", "c"]));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "echo", "node_type": "echo_item", "config": {} }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["mode"].as_str().unwrap(), "foreach");
    assert_eq!(result.output["items_count"].as_u64().unwrap(), 3);
    assert_eq!(result.output["items_iterated"].as_u64().unwrap(), 3);
    // last_output = last iteration's child output → item == "c", index == 2.
    assert_eq!(result.output["last_output"]["item"].as_str().unwrap(), "c");
    assert_eq!(
        result.output["last_output"]["item_index"].as_u64().unwrap(),
        2
    );
}

#[tokio::test]
async fn test_loop_foreach_object_array_item_field() {
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register("echo_item", std::sync::Arc::new(LoopEchoItemExecutor));
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("foreach"));
    config.insert(
        "items".to_string(),
        serde_json::json!([{ "url": "https://1" }, { "url": "https://2" }]),
    );
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "echo", "node_type": "echo_item", "config": {} }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.output["items_iterated"].as_u64().unwrap(), 2);
    assert_eq!(
        result.output["last_output"]["item"]["url"]
            .as_str()
            .unwrap(),
        "https://2"
    );
}

#[tokio::test]
async fn test_loop_foreach_empty_array() {
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register("echo_item", std::sync::Arc::new(LoopEchoItemExecutor));
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("foreach"));
    config.insert("items".to_string(), serde_json::json!([]));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "echo", "node_type": "echo_item", "config": {} }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["items_count"].as_u64().unwrap(), 0);
    assert_eq!(result.output["items_iterated"].as_u64().unwrap(), 0);
}

#[tokio::test]
async fn test_loop_foreach_capped_by_max_iterations() {
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register("echo_item", std::sync::Arc::new(LoopEchoItemExecutor));
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("foreach"));
    config.insert(
        "items".to_string(),
        serde_json::json!(["a", "b", "c", "d", "e"]),
    );
    config.insert("max_iterations".to_string(), serde_json::json!(2));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "echo", "node_type": "echo_item", "config": {} }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.output["items_count"].as_u64().unwrap(), 5);
    assert_eq!(result.output["items_iterated"].as_u64().unwrap(), 2);
}

#[tokio::test]
async fn test_loop_foreach_items_via_ref() {
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register("echo_item", std::sync::Arc::new(LoopEchoItemExecutor));
    let exec = registry.get("loop").unwrap();

    let mut context = HashMap::new();
    context.insert(
        "upstream.output".to_string(),
        serde_json::json!(["p", "q", "r"]),
    );
    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("foreach"));
    config.insert(
        "items".to_string(),
        serde_json::json!("{{upstream.output}}"),
    );
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "echo", "node_type": "echo_item", "config": {} }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &context, &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.output["items_iterated"].as_u64().unwrap(), 3);
}

// BUG-20261204-009 回归锁：whole-ref 指向缺失键 → 诚实失败并点名键
// （旧行为 = 残留字面量被行拆分成单元素垃圾迭代，循环体带 `{{...}}`
// 原文静默跑一轮）。命中非数组引用的既有回落（标量 → 单行）不受影响。
#[test]
fn test_bug_20261204_009_items_missing_ref_fails_honestly() {
    let ctx = HashMap::new();
    let err = resolve_items_list(&serde_json::json!("{{collect.items}}"), &ctx).unwrap_err();
    assert!(err.contains("collect.items"), "错误须点名缺失键: {err}");

    let mut ctx2 = HashMap::new();
    ctx2.insert("ref".to_string(), serde_json::json!(42));
    assert_eq!(
        resolve_items_list(&serde_json::json!("{{ref}}"), &ctx2).unwrap(),
        vec![serde_json::json!("42")]
    );
}

#[tokio::test]
async fn test_bug_20261204_009_loop_foreach_missing_ref_node_failed() {
    let registry = NodeExecutorRegistry::new_with_composite();
    registry.register("echo_item", std::sync::Arc::new(LoopEchoItemExecutor));
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("foreach"));
    config.insert(
        "items".to_string(),
        serde_json::json!("{{upstream.missing}}"),
    );
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "echo", "node_type": "echo_item", "config": {} }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_deref().unwrap_or("");
    assert!(
        err.contains("upstream.missing"),
        "节点错误须点名缺失键: {err}"
    );
}

#[tokio::test]
async fn test_loop_counter_mode_still_works() {
    // Regression: default counter mode must behave as before, now with a
    // `mode` field in the output.
    let registry = NodeExecutorRegistry::new_with_composite();
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(2));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "inner", "node_type": "llm", "config": { "prompt": "x" } }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 2);
    assert_eq!(result.output["mode"].as_str().unwrap(), "counter");
}

// ---------------------------------------------------------------------------
// 统一执行世界：script 节点车道路由（world 工具车道 / per-node
// sandbox:false Spawn 车道 / DirectWorld 无工具车道回退裸 spawn）
// ---------------------------------------------------------------------------

/// 记录型假世界：捕获收到的 ExecOp，回放预设结局（不真 spawn）。
struct FakeWorld {
    ops: std::sync::Arc<parking_lot::Mutex<Vec<String>>>,
    preset_stdout: String,
    supports_tools: bool,
}

#[async_trait::async_trait]
impl nemesis_sandbox::exec_world::ExecutionWorld for FakeWorld {
    fn name(&self) -> &str {
        "fake-world"
    }
    fn writable_roots(&self) -> Vec<std::path::PathBuf> {
        vec![]
    }
    fn spawn_semantics(&self) -> nemesis_sandbox::exec_world::SpawnSemantics {
        nemesis_sandbox::exec_world::SpawnSemantics::SandboxBoxed
    }
    fn supports_tool_calls(&self) -> bool {
        self.supports_tools
    }
    async fn run(
        &self,
        op: nemesis_sandbox::exec_world::ExecOp,
    ) -> Result<nemesis_sandbox::exec_world::ExecOutcome, String> {
        use nemesis_sandbox::exec_world::ExecOp;
        let tag = match &op {
            ExecOp::Tool(t) => format!("tool:{}:{}", t.tool, t.args),
            ExecOp::Spawn(s) => format!("spawn:{}:{:?}", s.program, s.args),
        };
        self.ops.lock().push(tag);
        Ok(nemesis_sandbox::exec_world::ExecOutcome {
            exit_code: Some(0),
            stdout: self.preset_stdout.clone(),
            stderr: String::new(),
            timed_out: false,
        })
    }
}

fn script_node_config(script: &str, sandbox: Option<bool>) -> HashMap<String, serde_json::Value> {
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!(script));
    config.insert("language".to_string(), serde_json::json!("bash"));
    if let Some(s) = sandbox {
        config.insert("sandbox".to_string(), serde_json::json!(s));
    }
    config
}

/// 无 registry + world 有工具车道 → run_script 走 world（CLI 装配路径，
/// 不再有「CLI 直 spawn 绕过沙盒」的逃逸）。
#[tokio::test]
async fn u10_script_routes_through_world_tool_lane() {
    let ops = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let world = FakeWorld {
        ops: ops.clone(),
        preset_stdout: "from-world".to_string(),
        supports_tools: true,
    };
    let exec = ScriptNodeExecutor::with_world(std::sync::Arc::new(world));
    let node = make_node("n1", "script", script_node_config("echo hi", None));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Completed,
        "err={:?}",
        result.error
    );
    assert!(
        result.output["stdout"]
            .as_str()
            .unwrap()
            .contains("from-world")
    );
    let recorded = ops.lock();
    assert_eq!(recorded.len(), 1, "exactly one world op: {recorded:?}");
    assert!(
        recorded[0].starts_with("tool:run_script:"),
        "recorded={:?}",
        recorded[0]
    );
    // args 里的 script 内容完整传到世界（executor 子进程拿到的就是它）。
    assert!(
        recorded[0].contains("echo hi"),
        "recorded={:?}",
        recorded[0]
    );
}

/// per-node `sandbox: false` 显式 opt-out → 受守卫 Spawn 车道（本进程直跑
/// 语义，不进子进程/盒）——即使 world 有工具车道。
#[tokio::test]
async fn u10_script_sandbox_false_uses_spawn_lane() {
    let ops = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let world = FakeWorld {
        ops: ops.clone(),
        preset_stdout: "direct".to_string(),
        supports_tools: true,
    };
    let exec = ScriptNodeExecutor::with_world(std::sync::Arc::new(world));
    let node = make_node("n1", "script", script_node_config("echo hi", Some(false)));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Completed,
        "err={:?}",
        result.error
    );
    let recorded = ops.lock();
    assert_eq!(recorded.len(), 1);
    assert!(
        recorded[0].starts_with("spawn:"),
        "opt-out must take the Spawn lane: {recorded:?}"
    );
}

/// per-node `sandbox: true`（显式跟随全局）→ 仍走工具车道。
#[tokio::test]
async fn u10_script_sandbox_true_follows_tool_lane() {
    let ops = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let world = FakeWorld {
        ops: ops.clone(),
        preset_stdout: "x".to_string(),
        supports_tools: true,
    };
    let exec = ScriptNodeExecutor::with_world(std::sync::Arc::new(world));
    let node = make_node("n1", "script", script_node_config("echo hi", Some(true)));
    exec.execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    let recorded = ops.lock();
    assert!(recorded[0].starts_with("tool:run_script:"), "{recorded:?}");
}

/// world 无工具车道（DirectWorld 形态）且无 registry → 回退裸 spawn
/// （旧行为保留，不 Err 不 panic）。
#[tokio::test]
async fn u10_script_world_without_tool_lane_falls_back_to_bare_spawn() {
    let ops = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let world = FakeWorld {
        ops: ops.clone(),
        preset_stdout: "never".to_string(),
        supports_tools: false,
    };
    let exec = ScriptNodeExecutor::with_world(std::sync::Arc::new(world));
    let node = make_node("n1", "script", script_node_config("echo hi", None));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    // 裸 spawn 真跑 bash（同既有 test_script_node_executor 环境）。
    assert_eq!(
        result.state,
        ExecutionState::Completed,
        "err={:?}",
        result.error
    );
    assert!(ops.lock().is_empty(), "no world op should be recorded");
}

/// world 工具车道执行失败（Err）→ 节点 Failed + stderr 带 world 错误
/// （不是 panic / 不是静默成功）。
#[tokio::test]
async fn u10_script_world_tool_lane_error_surfaces() {
    struct ErrWorld;
    #[async_trait::async_trait]
    impl nemesis_sandbox::exec_world::ExecutionWorld for ErrWorld {
        fn name(&self) -> &str {
            "err-world"
        }
        fn writable_roots(&self) -> Vec<std::path::PathBuf> {
            vec![]
        }
        fn spawn_semantics(&self) -> nemesis_sandbox::exec_world::SpawnSemantics {
            nemesis_sandbox::exec_world::SpawnSemantics::ExecutorChild
        }
        fn supports_tool_calls(&self) -> bool {
            true
        }
        async fn run(
            &self,
            _op: nemesis_sandbox::exec_world::ExecOp,
        ) -> Result<nemesis_sandbox::exec_world::ExecOutcome, String> {
            Err("executor channel unavailable".to_string())
        }
    }
    let exec = ScriptNodeExecutor::with_world(std::sync::Arc::new(ErrWorld));
    let node = make_node("n1", "script", script_node_config("echo hi", None));
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap();
    assert!(err.contains("executor channel unavailable"), "err={err}");
}

// ---------------------------------------------------------------------------
// coverage gap closure (accessors, template/items/json_path arms, loop
// item_var + failed-child fallback, HTTP success vs local server, script
// interpreter failure, tool-result error arm, classifier/extractor explicit
// model+temperature, parse_json_object/normalize/validate/type_name helpers,
// execute_inline_node dispatch, evaluate_condition/compare_values/
// resolve_operand/is_truthy_str arms)
// ---------------------------------------------------------------------------

/// Minimal ExecutionWorld double for constructor wiring tests.
struct W4aWorld;

#[async_trait]
impl nemesis_sandbox::exec_world::ExecutionWorld for W4aWorld {
    fn name(&self) -> &str {
        "w4a-world"
    }
    fn writable_roots(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    fn spawn_semantics(&self) -> nemesis_sandbox::exec_world::SpawnSemantics {
        nemesis_sandbox::exec_world::SpawnSemantics::InProcess
    }
    async fn run(
        &self,
        _op: nemesis_sandbox::exec_world::ExecOp,
    ) -> Result<nemesis_sandbox::exec_world::ExecOutcome, String> {
        Err("w4a world run not implemented".to_string())
    }
}

#[test]
fn w4a_executor_accessors_expose_wired_internals() {
    // RealLLMNodeExecutor::provider (with_usage_store is pub(crate), shared slot)
    let provider: Arc<dyn LLMProvider> = Arc::new(StubProvider::success("stub", "m", "x"));
    let llm = RealLLMNodeExecutor::with_usage_store(Arc::clone(&provider), new_usage_store_slot());
    assert!(std::sync::Arc::ptr_eq(llm.provider(), &provider));

    // RealToolNodeExecutor::tools
    let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
    let tool_exec = RealToolNodeExecutor::new(Arc::clone(&tools));
    assert!(std::sync::Arc::ptr_eq(tool_exec.tools(), &tools));

    // classifier / extractor provider accessors
    let cls = QuestionClassifierNodeExecutor::new(Arc::clone(&provider));
    assert!(std::sync::Arc::ptr_eq(cls.provider(), &provider));
    let ext = ParameterExtractorNodeExecutor::new(Arc::clone(&provider));
    assert!(std::sync::Arc::ptr_eq(ext.provider(), &provider));
}

#[test]
fn w4a_script_executor_default_and_with_tools_and_world_ctors() {
    // Default == new() (no tools, no world): direct-spawn lane
    let _default = ScriptNodeExecutor::default();
    // with_tools_and_world: registry + world both wired
    let _both = ScriptNodeExecutor::with_tools_and_world(
        Arc::new(nemesis_tools::registry::ToolRegistry::new()),
        Arc::new(W4aWorld),
    );
    // with_tools keeps world empty
    let _tools_only =
        ScriptNodeExecutor::with_tools(Arc::new(nemesis_tools::registry::ToolRegistry::new()));
}

#[test]
fn w4a_resolve_template_value_array_arm() {
    let mut ctx = HashMap::new();
    ctx.insert("a".to_string(), serde_json::json!("v"));
    let out = resolve_template_value(
        &serde_json::json!(["{{a}}", 1, {"k": "{{a}}"}, null]),
        &ctx,
        "test",
    )
    .unwrap();
    assert_eq!(out, serde_json::json!(["v", 1, {"k": "v"}, null]));
}

#[test]
fn w4a_resolve_items_list_ref_variants() {
    let mut ctx = HashMap::new();
    // {{ref}} where ref IS an array -> raw array pulled (no stringification)
    ctx.insert("ref".to_string(), serde_json::json!([1, 2]));
    assert_eq!(
        resolve_items_list(&serde_json::json!("{{ref}}"), &ctx).unwrap(),
        vec![serde_json::json!(1), serde_json::json!(2)]
    );
    // {{ref}} where ref is a JSON-array STRING -> falls through, parses back
    ctx.insert("ref".to_string(), serde_json::json!("[3, 4]"));
    assert_eq!(
        resolve_items_list(&serde_json::json!("{{ref}}"), &ctx).unwrap(),
        vec![serde_json::json!(3), serde_json::json!(4)]
    );
    // {{ref}} where ref is a scalar -> fall-through -> single-element line
    ctx.insert("ref".to_string(), serde_json::json!(42));
    assert_eq!(
        resolve_items_list(&serde_json::json!("{{ref}}"), &ctx).unwrap(),
        vec![serde_json::json!("42")]
    );
    // literal array input is template-resolved per element; note template
    // resolution stringifies ({{x}} -> "1"), it does not preserve JSON types
    ctx.insert("x".to_string(), serde_json::json!(1));
    assert_eq!(
        resolve_items_list(&serde_json::json!(["{{x}}", 2]), &ctx).unwrap(),
        vec![serde_json::json!("1"), serde_json::json!(2)]
    );
    // neither array nor string -> error
    assert!(resolve_items_list(&serde_json::json!(17), &ctx).is_err());
}

#[test]
fn w4a_json_path_lookup_edge_paths() {
    let root = serde_json::json!({"a": [7, 8], "o": {"b": 1}, "nested": [[10, 20], [30, 40]]});
    // empty path -> whole root
    assert_eq!(json_path_lookup(&root, ""), root.clone());
    // key lookup on non-object (array) -> Null
    assert_eq!(
        json_path_lookup(&serde_json::json!([1]), "a"),
        serde_json::Value::Null
    );
    // trailing junk after ] -> stops applying, returns current
    assert_eq!(json_path_lookup(&root, "a[0]x"), serde_json::json!(7));
    // unterminated [ -> stops, returns the array itself
    assert_eq!(json_path_lookup(&root, "a[0"), serde_json::json!([7, 8]));
    // non-parse index -> Null
    assert_eq!(json_path_lookup(&root, "a[x]"), serde_json::Value::Null);
    // positive index
    assert_eq!(json_path_lookup(&root, "a[1]"), serde_json::json!(8));
    // negative index (last)
    assert_eq!(json_path_lookup(&root, "a[-1]"), serde_json::json!(8));
    // index applied to non-array -> Null
    assert_eq!(json_path_lookup(&root, "o[0]"), serde_json::Value::Null);
    // whitespace between indices still chains
    assert_eq!(
        json_path_lookup(&root, "nested[0] [1]"),
        serde_json::json!(20)
    );
    // dotted field + index combo
    assert_eq!(json_path_lookup(&root, "o.b"), serde_json::json!(1));
}

/// Node executor that records the values its context had for a given key.
struct W4aCapturingExecutor {
    key: &'static str,
    seen: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
}

#[async_trait]
impl NodeExecutor for W4aCapturingExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let v = context
            .get(self.key)
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        self.seen.lock().unwrap().push(v.clone());
        let now = Local::now();
        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({ "seen": v }),
            error: None,
            state: ExecutionState::Completed,
            started_at: now,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

/// Executor that FAILS with error: None (forces the loop's generic fallback).
struct W4aSilentFailExecutor;

#[async_trait]
impl NodeExecutor for W4aSilentFailExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        _context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let now = Local::now();
        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::Value::Null,
            error: None,
            state: ExecutionState::Failed,
            started_at: now,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

#[tokio::test]
async fn w4a_loop_foreach_custom_item_var() {
    let registry = Arc::new(NodeExecutorRegistry::new());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    registry.register(
        "w4a_capture",
        Arc::new(W4aCapturingExecutor {
            key: "elem",
            seen: Arc::clone(&seen),
        }),
    );
    let exec = LoopNodeExecutor::new(Arc::clone(&registry));

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("foreach"));
    config.insert("items".to_string(), serde_json::json!([10, 20]));
    config.insert("item_var".to_string(), serde_json::json!("elem"));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "c1", "node_type": "w4a_capture" }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    // The custom item_var carried each element to the child context
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen, vec![serde_json::json!(10), serde_json::json!(20)]);
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 2);
    // last_output is the final child's output
    assert_eq!(result.output["last_output"]["seen"], serde_json::json!(20));
}

#[tokio::test]
async fn w4a_loop_child_failed_without_error_uses_generic_message() {
    let registry = Arc::new(NodeExecutorRegistry::new());
    registry.register("w4a_silent_fail", Arc::new(W4aSilentFailExecutor));
    let exec = LoopNodeExecutor::new(Arc::clone(&registry));

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(3));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "boom", "node_type": "w4a_silent_fail" }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    // Actual contract: the loop node reports Failed when it aborted mid-run
    // (honest failure, mirroring every other executor). The scheduler keys
    // off `state != Failed` — an error string alone would be silently
    // dropped on the success arm. B62 后 Failed+None 的合成文案由共用函数
    // （scheduler 同源）提供，loop 侧包位置上下文。
    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap();
    assert!(
        err.contains("loop iteration 0 node boom")
            && err.contains("reported Failed state without an error detail"),
        "unexpected fallback error: {err}"
    );
    // failed before completing iteration 1
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 0);
}

#[tokio::test]
async fn r151_loop_midway_failure_reports_failed_state() {
    // Iteration 1 succeeds, iteration 2 hits a failing child: the loop node
    // must report Failed (not Completed) with partial progress preserved —
    // downstream branching and the scheduler's retry path key off `state`.
    let registry = Arc::new(NodeExecutorRegistry::new());
    let fail_after = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    struct FailEveryThird {
        count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    #[async_trait]
    impl NodeExecutor for FailEveryThird {
        async fn execute(
            &self,
            node: &NodeDef,
            _context: &HashMap<String, serde_json::Value>,
            _wf_ctx: &WorkflowContext,
        ) -> Result<NodeResult, String> {
            let now = Local::now();
            let n = self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 2 {
                Ok(NodeResult {
                    node_id: node.id.clone(),
                    output: serde_json::Value::Null,
                    error: Some("iteration 2 exploded".to_string()),
                    state: ExecutionState::Failed,
                    started_at: now,
                    ended_at: Local::now(),
                    metadata: HashMap::new(),
                })
            } else {
                Ok(NodeResult {
                    node_id: node.id.clone(),
                    output: serde_json::json!({ "n": n }),
                    error: None,
                    state: ExecutionState::Completed,
                    started_at: now,
                    ended_at: Local::now(),
                    metadata: HashMap::new(),
                })
            }
        }
    }
    registry.register(
        "r151_fail_every_third",
        Arc::new(FailEveryThird {
            count: Arc::clone(&fail_after),
        }),
    );
    let exec = LoopNodeExecutor::new(Arc::clone(&registry));

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(5));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([{ "id": "child", "node_type": "r151_fail_every_third" }]),
    );
    let node = make_node("loop1", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    // The child's own error message is passed through verbatim (the
    // "loop iteration N node X" prefix is only synthesized for Err paths or
    // silent child failures).
    let err = result.error.unwrap();
    assert!(
        err.contains("iteration 2 exploded"),
        "unexpected error: {err}"
    );
    // Iterations i=0 and i=1 completed; the run aborted at i=2 (before
    // counting it), and last_output keeps the last successful iteration's
    // output.
    assert_eq!(result.output["iterations"].as_u64().unwrap(), 2);
    assert_eq!(result.output["last_output"]["n"], serde_json::json!(1));
}

/// Spawn a one-shot raw HTTP server on 127.0.0.1 returning `body`.
/// Handles `conns` connections; returns the bound port.
fn w4a_one_shot_http_server(body: &'static str, conns: usize) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..conns {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // Drain the request head (and any body) so the client can finish.
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    port
}

#[tokio::test]
async fn w4a_http_node_success_against_local_server() {
    let port = w4a_one_shot_http_server("hello", 1);
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!(format!("http://127.0.0.1:{}/x", port)),
    );
    config.insert("method".to_string(), serde_json::json!("GET"));
    let node = make_node("n1", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["status_code"].as_u64().unwrap(), 200);
    assert_eq!(result.output["body"].as_str().unwrap(), "hello");
    let headers = result.output["headers"].as_object().unwrap();
    assert!(headers.contains_key("content-type"));
}

#[tokio::test]
async fn w4a_execute_inline_node_dispatches_basic_types() {
    // http
    let port = w4a_one_shot_http_server("inline-body", 1);
    let http_def = NodeDef {
        id: "ih".to_string(),
        node_type: "http".to_string(),
        config: HashMap::from([
            (
                "url".to_string(),
                serde_json::json!(format!("http://127.0.0.1:{}/y", port)),
            ),
            ("method".to_string(), serde_json::json!("GET")),
        ]),
        depends_on: Vec::new(),
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    let r = execute_inline_node(&http_def, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Completed);
    assert_eq!(r.output["body"].as_str().unwrap(), "inline-body");

    // script (direct-spawn lane: new() has no tools/world)
    let script_def = NodeDef {
        id: "is".to_string(),
        node_type: "script".to_string(),
        config: script_node_config("echo inline-hi", None),
        depends_on: Vec::new(),
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    let r = execute_inline_node(&script_def, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Completed);
    assert!(r.output["stdout"].as_str().unwrap().contains("inline-hi"));

    // human_review
    let review_def = NodeDef {
        id: "ir".to_string(),
        node_type: "human_review".to_string(),
        config: HashMap::from([("message".to_string(), serde_json::json!("check this"))]),
        depends_on: Vec::new(),
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    let r = execute_inline_node(&review_def, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(r.state, ExecutionState::Waiting);
    assert_eq!(r.output["status"].as_str().unwrap(), "waiting_for_review");
}

#[tokio::test]
async fn w4a_script_missing_interpreter_errors() {
    // python2 is not installed on this host; the direct-spawn lane's
    // Command::new fails and must surface as an Err string.
    let exec = ScriptNodeExecutor::new();
    let mut config = HashMap::new();
    config.insert("script".to_string(), serde_json::json!("print(1)"));
    config.insert("language".to_string(), serde_json::json!("python2"));
    let node = make_node("n1", "script", config);
    let err = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap_err();
    assert!(
        err.starts_with("failed to execute script:"),
        "unexpected error: {err}"
    );
}

#[test]
fn w4a_script_tool_result_to_node_result_error_arm() {
    let started = Local::now();
    let tool_result = nemesis_tools::types::ToolResult {
        for_llm: "spawn timed out".to_string(),
        for_user: None,
        silent: false,
        is_error: true,
        is_async: false,
        task_id: None,
    };
    let nr = script_tool_result_to_node_result("n9", started, "bash", tool_result);
    assert_eq!(nr.state, ExecutionState::Failed);
    assert_eq!(nr.error.as_deref(), Some("run_script: spawn timed out"));
    assert!(nr.output.is_null());
}

#[tokio::test]
async fn w4a_classifier_explicit_model_and_temperature() {
    let provider = Arc::new(StubProvider::success("stub", "stub-model", "billing"));
    let exec = QuestionClassifierNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = classifier_config("refund please", &[("billing", "..."), ("support", "...")]);
    config.insert("model".to_string(), serde_json::json!("custom-x"));
    config.insert("temperature".to_string(), serde_json::json!(0.7));
    let node = make_node("classify", "question_classifier", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["class_id"].as_str().unwrap(), "billing");
    // Explicit config overrode the provider default model + temperature
    assert_eq!(
        provider.last_model.lock().unwrap().as_deref(),
        Some("custom-x")
    );
    let opts = provider.last_options.lock().unwrap().clone().unwrap();
    assert_eq!(opts.temperature, Some(0.7));
}

#[tokio::test]
async fn w4a_extractor_explicit_model_and_temperature() {
    let provider = Arc::new(StubProvider::success(
        "stub",
        "stub-model",
        r#"{"name":"Alice"}"#,
    ));
    let exec = ParameterExtractorNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = extractor_config("book Alice", &[("name", "string", "who", true)]);
    config.insert("model".to_string(), serde_json::json!("custom-y"));
    config.insert("temperature".to_string(), serde_json::json!(0.5));
    let node = make_node("extract", "parameter_extractor", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(
        result.output["parameters"]["name"].as_str().unwrap(),
        "Alice"
    );
    assert_eq!(
        provider.last_model.lock().unwrap().as_deref(),
        Some("custom-y")
    );
    let opts = provider.last_options.lock().unwrap().clone().unwrap();
    assert_eq!(opts.temperature, Some(0.5));
}

#[test]
fn w4a_parse_json_object_all_recovery_arms() {
    // direct plain object
    let v = parse_json_object(r#"{ "a": 1 }"#).unwrap();
    assert_eq!(v, serde_json::json!({"a": 1}));
    // fenced (```json... ```)
    let v = parse_json_object("```json\n{\"a\": 2}\n```").unwrap();
    assert_eq!(v, serde_json::json!({"a": 2}));
    // prose-wrapped: outermost {...} extraction
    let v = parse_json_object("Sure, here's the JSON:\n{ \"name\": \"foo\" }\nHope this helps!")
        .unwrap();
    assert_eq!(v, serde_json::json!({"name": "foo"}));
    // non-object JSON values rejected
    assert!(parse_json_object("[1, 2]").is_err());
    assert!(parse_json_object("42").is_err());
    assert!(parse_json_object("not json at all").is_err());
}

#[test]
fn w4a_normalize_object_wraps_non_object_and_fills_missing() {
    // non-object parsed value is wrapped under "_value"
    let out = normalize_object(&serde_json::json!("scalar"), &[]);
    assert_eq!(out, serde_json::json!({ "_value": "scalar" }));
    // missing declared params are filled with null
    let params = vec![
        serde_json::from_value::<ParamDef>(serde_json::json!({"name": "a"})).unwrap(),
        serde_json::from_value::<ParamDef>(serde_json::json!({"name": "b"})).unwrap(),
    ];
    let out = normalize_object(&serde_json::json!({"a": 1}), &params);
    assert_eq!(out, serde_json::json!({"a": 1, "b": null}));
}

#[test]
fn w4a_validate_required_params_arms() {
    let required: ParamDef =
        serde_json::from_value(serde_json::json!({"name": "a", "required": true})).unwrap();
    let optional: ParamDef = serde_json::from_value(serde_json::json!({"name": "b"})).unwrap();
    // non-object -> Err
    assert_eq!(
        validate_required_params(&serde_json::json!("x"), std::slice::from_ref(&required)),
        Err("output is not an object".to_string())
    );
    // required missing -> Err naming it
    let err = validate_required_params(&serde_json::json!({"b": 1}), &[required.clone(), optional])
        .unwrap_err();
    assert_eq!(err, "a");
    // required present but null -> still Err
    assert!(validate_required_params(&serde_json::json!({"a": null}), &[required]).is_err());
    // satisfied -> Ok
    assert!(
        validate_required_params(
            &serde_json::json!({"a": 0}),
            &[serde_json::from_value::<ParamDef>(
                serde_json::json!({"name": "a", "required": true})
            )
            .unwrap()]
        )
        .is_ok()
    );
}

#[test]
fn w4a_type_name_all_variants() {
    assert_eq!(type_name(&serde_json::Value::Null), "null");
    assert_eq!(type_name(&serde_json::json!(true)), "bool");
    assert_eq!(type_name(&serde_json::json!(1)), "number");
    assert_eq!(type_name(&serde_json::json!("s")), "string");
    assert_eq!(type_name(&serde_json::json!([1])), "array");
    assert_eq!(type_name(&serde_json::json!({})), "object");
}

#[test]
fn w4a_evaluate_condition_edge_arms() {
    let mut ctx = HashMap::new();
    ctx.insert("flag_true".to_string(), serde_json::json!(true));
    ctx.insert("flag_false".to_string(), serde_json::json!(false));
    // empty / whitespace-only -> false
    assert!(!evaluate_condition("", &ctx));
    assert!(!evaluate_condition("   ", &ctx));
    // bare variable truthiness via context
    assert!(evaluate_condition("flag_true", &ctx));
    assert!(!evaluate_condition("flag_false", &ctx));
    // unknown bare name falls back to string truthiness
    assert!(evaluate_condition("some_unknown_name", &ctx));
    // falsy string literals
    assert!(!evaluate_condition("0", &ctx));
    assert!(!evaluate_condition("false", &ctx));
    assert!(evaluate_condition("true", &ctx));
}

#[test]
fn w4a_compare_values_string_fallbacks() {
    let ctx = HashMap::new();
    // Quoted non-numeric operands force the lexicographic arms
    assert!(evaluate_condition("'apple' < 'banana'", &ctx));
    assert!(!evaluate_condition("'banana' < 'apple'", &ctx));
    assert!(evaluate_condition("'b' >= 'a'", &ctx));
    assert!(evaluate_condition("'a' <= 'a'", &ctx));
    assert!(evaluate_condition("'a' == 'a'", &ctx));
    assert!(evaluate_condition("'a' != 'b'", &ctx));
    assert!(evaluate_condition("'b' > 'a'", &ctx));
    // numeric comparisons still take the numeric path
    assert!(evaluate_condition("5 >= 5", &ctx));
    assert!(evaluate_condition("3 != 4", &ctx));
}

/// BUG-20261112-105 回归锁：字符串型数值的比较走数值路径——LLM 节点
/// 输出天然是 JSON 字符串（提取的数字字段以 "10" 形态进上下文），裸名
/// 比较（`count > 5`，count="10"）修复前落字典序（"10" > "5" = false，
/// 数值应为 true），与同条件的 `{{count}} > 5` 模板形（字面量代入 →
/// 数值 → true）结论相反。修后两形同结论；引号非数值操作数照旧字典序
/// （w4a 钉住的形态不变）；数值字符串引号形也走数值（引号被剥后与裸
/// 值同域，与 w4a 注记「非数值才落字典序臂」自洽）。
#[test]
fn bug_105_numeric_string_context_compare() {
    let mut ctx = HashMap::new();
    ctx.insert("count".to_string(), serde_json::json!("10"));

    // 裸名形：数值路径（修复前字典序 false）。
    assert!(evaluate_condition("count > 5", &ctx));
    assert!(evaluate_condition("count >= 10", &ctx));
    assert!(!evaluate_condition("count < 5", &ctx));
    assert!(!evaluate_condition("count < 10", &ctx));
    assert!(evaluate_condition("count == 10", &ctx));
    // 模板形同结论（既有行为，两形一致性钉死）。
    assert!(evaluate_condition("{{count}} > 5", &ctx));
    assert!(!evaluate_condition("{{count}} < 5", &ctx));
    // 非数值字符串照旧字典序。
    assert!(evaluate_condition("'apple' < 'banana'", &ctx));
    assert!(evaluate_condition("'b' > 'a'", &ctx));
    // 数值字符串引号形：剥引号后与裸值同域 → 数值路径。
    assert!(evaluate_condition("'10' > '5'", &ctx));
    // 带空白的数值字符串 trim 后解析。
    ctx.insert("ws".to_string(), serde_json::json!(" 42 "));
    assert!(evaluate_condition("ws >= 42", &ctx));
    // 真数值上下文不受影响（既有形态回归面）。
    ctx.insert("n".to_string(), serde_json::json!(7));
    assert!(evaluate_condition("n > 5", &ctx));
    assert!(!evaluate_condition("n > 7", &ctx));
}

/// BUG-20261126-086 回归锁：裸名真值与模板形同表对齐。LLM 节点输出天然
/// 是 JSON 字符串（BUG-105 注释自述），布尔字段以 "false"/"no" 字符串形态
/// 进上下文是常态。修复前裸名 `flag`（flag="false"）走 `!is_empty` 恒真、
/// 同数据模板形 `{{flag}}`（字符串化 → Step 2 布尔字面量表）恒假——两种
/// 文档形态给相反路由（BUG-105/195 同族第三例）。修后裸名字符串值走
/// is_truthy_str（falsy 表 = Step 2 表 ∪ "0.0"），两形同结论。
#[test]
fn bug_086_bare_name_string_truthy_matches_template_form() {
    let mut ctx = HashMap::new();

    // 字符串布尔拼写：两形同结论。
    ctx.insert("flag_f".to_string(), serde_json::json!("false"));
    ctx.insert("flag_no".to_string(), serde_json::json!("no"));
    ctx.insert("flag_zero".to_string(), serde_json::json!("0"));
    ctx.insert("flag_t".to_string(), serde_json::json!("true"));
    ctx.insert("flag_yes".to_string(), serde_json::json!("yes"));

    // 裸名形（修复前 "false"/"no" 恒真、模板形恒假）。
    assert!(!evaluate_condition("flag_f", &ctx));
    assert!(!evaluate_condition("flag_no", &ctx));
    assert!(!evaluate_condition("flag_zero", &ctx));
    assert!(evaluate_condition("flag_t", &ctx));
    assert!(evaluate_condition("flag_yes", &ctx));

    // 模板形同结论（既有行为，两形一致性钉死）。
    assert!(!evaluate_condition("{{flag_f}}", &ctx));
    assert!(!evaluate_condition("{{flag_no}}", &ctx));
    assert!(!evaluate_condition("{{flag_zero}}", &ctx));
    assert!(evaluate_condition("{{flag_t}}", &ctx));
    assert!(evaluate_condition("{{flag_yes}}", &ctx));

    // 大小写不敏感与空白容忍（is_truthy_str 表口径）。
    ctx.insert("flag_caps".to_string(), serde_json::json!("FALSE"));
    ctx.insert("flag_ws".to_string(), serde_json::json!("  false  "));
    assert!(!evaluate_condition("flag_caps", &ctx));
    assert!(!evaluate_condition("flag_ws", &ctx));

    // 非布尔字符串照旧非空即真（普通文本字段不受影响）。
    ctx.insert("name".to_string(), serde_json::json!("hello"));
    assert!(evaluate_condition("name", &ctx));
    assert!(evaluate_condition("{{name}}", &ctx));

    // Bool / 数值 / Null / 容器形态回归面（既有语义不变）。
    ctx.insert("b".to_string(), serde_json::json!(false));
    ctx.insert("num".to_string(), serde_json::json!(0));
    ctx.insert("num2".to_string(), serde_json::json!(3));
    ctx.insert("z".to_string(), serde_json::json!(null));
    ctx.insert("arr".to_string(), serde_json::json!([]));
    ctx.insert("obj".to_string(), serde_json::json!({"k": 1}));
    assert!(!evaluate_condition("b", &ctx));
    assert!(!evaluate_condition("num", &ctx));
    assert!(evaluate_condition("num2", &ctx));
    assert!(!evaluate_condition("z", &ctx));
    assert!(!evaluate_condition("arr", &ctx));
    assert!(evaluate_condition("obj", &ctx));
}

/// BUG-20261119-195 回归锁：模板替换值内的运算符字符不得劫持条件切分。
/// 修复前 `{{msg}} >= 5` 遇 msg="3>=1" → resolved="3>=1 >= 5"，`>=`
/// 切在数据内位置 1 → left="3" right="1 >= 5" 字典序 → true；裸名形态
/// `msg >= 5` 同数据走 context 查询得 "3>=1" 字典序 → false——两种文档
/// 形态给相反路由。修后切分跳过数据值区间，模板形与裸名形同结论。
#[test]
fn bug_195_template_value_operator_not_split() {
    let mut ctx = HashMap::new();
    ctx.insert("msg".to_string(), serde_json::json!("3>=1"));

    // 模板形：整个 "3>=1" 作左操作数，字典序 "3>=1" < "5" → false
    //（修复前 true）。
    assert!(!evaluate_condition("{{msg}} >= 5", &ctx));
    // 裸名形（既有行为锚，两形一致性钉死）。
    assert!(!evaluate_condition("msg >= 5", &ctx));
    // 数据值含 `==` 同族劫持面。
    ctx.insert("eq".to_string(), serde_json::json!("x==y"));
    assert!(!evaluate_condition("{{eq}} == 5", &ctx));
    // 数据干净时模板形照常数值比较（既有行为回归面）。
    ctx.insert("count".to_string(), serde_json::json!("10"));
    assert!(evaluate_condition("{{count}} >= 5", &ctx));
    // 邻接无空格形态（切点落在数据区间终点上，边界外合法）。
    ctx.insert("n".to_string(), serde_json::json!("3"));
    assert!(evaluate_condition("{{n}}>=2", &ctx));
}

/// BUG-20261119-195 引号臂：引号字面量内的运算符不是切点（与
/// resolve_operand 首尾配对剥引号同口径）。修复前 `{{x}} == "a>=b"`
/// 遇 x="a>=b"：`>=` 先命中数据内位置 1（split_once 取第一个出现）→
/// 切分错位 → false；修后数据区间与引号段双双跳过，切在真正的 `==`
/// → 引号剥离后两侧相等 → true。
#[test]
fn bug_195_quoted_operand_operator() {
    let mut ctx = HashMap::new();
    ctx.insert("x".to_string(), serde_json::json!("a>=b"));
    // 修复前 false（数据内 >= 劫持切分），修后 true。
    assert!(evaluate_condition("{{x}} == \"a>=b\"", &ctx));
    // 纯字面量引号臂（无占位符）：引号内运算符不参与切分。
    assert!(evaluate_condition("'a>b' == 'a>b'", &ctx));
    assert!(!evaluate_condition("'a>b' == 'b>a'", &ctx));
}

/// BUG-20261119-195 整占位符形态锚：`{{expr}}`（值本身是表达式文本）
/// 的运算符在数据区间内被跳过 → 无切点 → Step 4 truthy（非空即真）。
/// 「数据不参与运算符语法」的定向推论：整值占位符按 truthy 处理，
/// 不被二次解析成表达式（与劫持形态同一根因的另一半）。
#[test]
fn bug_195_whole_placeholder_truthy_fallback() {
    let mut ctx = HashMap::new();
    ctx.insert("expr".to_string(), serde_json::json!("count > 5"));
    assert!(evaluate_condition("{{expr}}", &ctx));
    // 空串数据仍 false（truthy 空值臂）。
    ctx.insert("empty".to_string(), serde_json::json!(""));
    assert!(!evaluate_condition("{{empty}}", &ctx));
}

#[test]
fn w4a_resolve_operand_literal_kinds() {
    let mut ctx = HashMap::new();
    ctx.insert("v".to_string(), serde_json::json!(5));
    // empty -> Null
    assert_eq!(resolve_operand("", &ctx), serde_json::Value::Null);
    assert_eq!(resolve_operand("   ", &ctx), serde_json::Value::Null);
    // quoted literals are unquoted
    assert_eq!(resolve_operand("'sq'", &ctx), serde_json::json!("sq"));
    assert_eq!(resolve_operand("\"dq\"", &ctx), serde_json::json!("dq"));
    // context lookup wins over literal shapes
    assert_eq!(resolve_operand("v", &ctx), serde_json::json!(5));
    // numeric literal
    assert_eq!(resolve_operand("3.5", &ctx), serde_json::json!(3.5));
    // boolean / null literals
    assert_eq!(resolve_operand("true", &ctx), serde_json::json!(true));
    assert_eq!(resolve_operand("false", &ctx), serde_json::json!(false));
    assert_eq!(resolve_operand("null", &ctx), serde_json::Value::Null);
    // bare word -> string
    assert_eq!(resolve_operand("bare", &ctx), serde_json::json!("bare"));
}

#[test]
fn w4a_is_truthy_str_arms() {
    assert!(!is_truthy_str(""));
    assert!(!is_truthy_str("   "));
    assert!(!is_truthy_str("false"));
    assert!(!is_truthy_str("FALSE"));
    assert!(!is_truthy_str("0"));
    assert!(!is_truthy_str("0.0"));
    // BUG-20261126-086：falsy 表与 Step 2 布尔字面量表对齐补 "no"。
    assert!(!is_truthy_str("no"));
    assert!(!is_truthy_str("NO"));
    assert!(is_truthy_str("yes"));
    assert!(is_truthy_str("x"));
    assert!(is_truthy_str("00"));
    assert!(is_truthy_str(" true "));
}

// ---------------------------------------------------------------------------
// 诚实失败契约与凭据引用（计划 ///B）回归测试
// ---------------------------------------------------------------------------

/// 可配状态码的一次性 HTTP 服务器（用）：返回 `status` 与 `body`。
fn wf_status_http_server(
    status: u16,
    reason: &'static str,
    body: &'static str,
    conns: usize,
) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..conns {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    port
}

/// 记录请求头的一次性 HTTP 服务器（B 凭据引用上线验证用）：
/// 返回端口与共享缓冲（收到的原始请求头）。
fn wf_capture_http_server(conns: usize) -> (u16, std::sync::Arc<std::sync::Mutex<String>>) {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&captured);
    std::thread::spawn(move || {
        for _ in 0..conns {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            *sink.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = std::io::Write::write_all(
                &mut stream,
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            );
            let _ = stream.flush();
        }
    });
    (port, captured)
}

// ----：llm 空文本三态 ----

#[tokio::test]
async fn a1_llm_empty_text_with_length_fails_naming_budget() {
    let provider = Arc::new(
        StubProvider::success("stub", "glm-reasoning", "")
            .with_finish_reason("length")
            .with_reasoning("让我想想这个问题的答案……"),
    );
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let mut config = llm_config_prompt_only("Hi");
    config.insert("max_tokens".to_string(), serde_json::json!(200u64));
    let node = make_node("n1", "llm", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_deref().unwrap();
    assert!(err.contains("max_tokens=200"), "{err}");
    assert!(err.contains("2000"), "{err}");
    // 诊断信息保留在 output
    assert_eq!(result.output["model"], "glm-reasoning");
    assert_eq!(result.output["finish_reason"], "length");
    assert!(
        result.output["reasoning_preview"]
            .as_str()
            .unwrap()
            .contains("让我想想")
    );
}

#[tokio::test]
async fn a1_llm_empty_text_with_stop_fails_plainly() {
    let provider = Arc::new(StubProvider::success("stub", "m", ""));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node("n1", "llm", llm_config_prompt_only("Hi"));

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    assert!(result.error.as_deref().unwrap().contains("空文本"));
}

#[tokio::test]
async fn a1_llm_truncated_but_nonempty_text_stays_completed() {
    let provider =
        Arc::new(StubProvider::success("stub", "m", "partial answer").with_finish_reason("length"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node("n1", "llm", llm_config_prompt_only("Hi"));

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["text"], "partial answer");
}

// ----：agent 空响应 ----

#[tokio::test]
async fn a3_agent_empty_response_fails() {
    let runner = Arc::new(StubAgentRunner::success("", &[]));
    let exec = AgentNodeExecutor::new(Arc::clone(&runner) as Arc<dyn AgentRunner>);
    let node = make_node("n1", "agent", agent_config("do it"));

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_deref().unwrap();
    assert!(err.contains("空响应") && err.contains("agent_id"), "{err}");
}

// ----：http ≥400 默认 Failed ----

#[tokio::test]
async fn a2_http_404_fails_by_default_and_keeps_output() {
    let port = wf_status_http_server(404, "Not Found", "missing", 1);
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!(format!("http://127.0.0.1:{}/gone", port)),
    );
    let node = make_node("n1", "http", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_deref().unwrap();
    assert!(
        err.contains("404") && err.contains("fail_on_http_error"),
        "{err}"
    );
    // 完整响应保留在 output 供诊断
    assert_eq!(result.output["status_code"].as_u64().unwrap(), 404);
    assert_eq!(result.output["body"].as_str().unwrap(), "missing");
}

#[tokio::test]
async fn a2_http_401_completed_with_explicit_opt_out() {
    let port = wf_status_http_server(401, "Unauthorized", "no token", 1);
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!(format!("http://127.0.0.1:{}/auth", port)),
    );
    config.insert("fail_on_http_error".to_string(), serde_json::json!(false));
    let node = make_node("n1", "http", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["status_code"].as_u64().unwrap(), 401);
}

// ---- B：凭据引用 ----

#[tokio::test]
async fn b_llm_prompt_env_ref_resolves_at_runtime() {
    const VAR: &str = "WF_B_LLM_TOKEN";
    // SAFETY: 测试专用变量名，全仓无其他读写点；设置后立即使用并清理。
    unsafe { std::env::set_var(VAR, "resolved-secret-42") };
    let provider = Arc::new(StubProvider::success("stub", "m", "ok"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);
    let node = make_node("n1", "llm", llm_config_prompt_only("env:WF_B_LLM_TOKEN"));

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let sent = provider
        .last_messages
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(sent.content, "resolved-secret-42");
    // SAFETY: 同上。
    unsafe { std::env::remove_var(VAR) };
}

#[tokio::test]
async fn b_http_header_env_ref_reaches_the_wire_resolved() {
    const VAR: &str = "WF_B_HTTP_TOKEN";
    // SAFETY: 测试专用变量名，全仓无其他读写点。
    unsafe { std::env::set_var(VAR, "wire-secret-7") };
    let (port, captured) = wf_capture_http_server(1);
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!(format!("http://127.0.0.1:{}/protected", port)),
    );
    config.insert(
        "headers".to_string(),
        serde_json::json!({"Authorization": "env:WF_B_HTTP_TOKEN"}),
    );
    let node = make_node("n1", "http", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);

    let wire = captured.lock().unwrap().to_lowercase();
    assert!(wire.contains("authorization: wire-secret-7"), "{wire}");
    // SAFETY: 同上。
    unsafe { std::env::remove_var(VAR) };
}

#[tokio::test]
async fn b_http_header_env_ref_unset_fails_loud_with_field_context() {
    const VAR: &str = "WF_B_UNSET_TOKEN";
    // SAFETY: 测试专用变量名，全仓无其他读写点。
    unsafe { std::env::remove_var(VAR) };
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert("url".to_string(), serde_json::json!("http://127.0.0.1:1/x"));
    config.insert(
        "headers".to_string(),
        serde_json::json!({"Authorization": "env:WF_B_UNSET_TOKEN"}),
    );
    let node = make_node("n1", "http", config);

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.as_deref().unwrap();
    assert!(err.contains("http.headers.Authorization"), "{err}");
    assert!(err.contains("未设置"), "{err}");
}

#[tokio::test]
async fn b_vault_ref_without_resolver_fails_loud() {
    nemesis_config::clear_global_vault_resolver();
    let exec = RealLLMNodeExecutor::new(
        Arc::new(StubProvider::success("s", "m", "ok")) as Arc<dyn LLMProvider>
    );
    let node = make_node("n1", "llm", llm_config_prompt_only("vault:no-such-alias"));

    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    assert!(result.error.as_deref().unwrap().contains("vault"));
}

#[tokio::test]
async fn b_data_flow_values_are_not_reinterpreted_as_credentials() {
    // 节点输出值以 env: 开头流经 {{var}} —— 不得被二次解释成凭据引用。
    const TRAP: &str = "WF_B_TRAP_VAR";
    // SAFETY: 测试专用变量名，全仓无其他读写点。
    unsafe { std::env::set_var(TRAP, "sentinel-must-not-appear") };
    let provider = Arc::new(StubProvider::success("stub", "m", "env:WF_B_TRAP_VAR"));
    let exec = RealLLMNodeExecutor::new(Arc::clone(&provider) as Arc<dyn LLMProvider>);

    // 上游 llm 节点产出 "env:WF_B_TRAP_VAR"（有文本，Completed），
    // 下游节点 prompt 为 "{{text}}" —— 替换后不得再走凭据解析。
    let upstream = make_node("up", "llm", llm_config_prompt_only("produce"));
    let up_result = exec
        .execute(&upstream, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(up_result.state, ExecutionState::Completed);

    let mut context = HashMap::new();
    context.insert("text".to_string(), serde_json::json!("env:WF_B_TRAP_VAR"));
    let downstream = make_node("down", "llm", llm_config_prompt_only("{{text}}"));
    exec.execute(&downstream, &context, &empty_wf_ctx())
        .await
        .unwrap();

    let sent = provider
        .last_messages
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(sent.content, "env:WF_B_TRAP_VAR");
    // SAFETY: 同上。
    unsafe { std::env::remove_var(TRAP) };
}

#[tokio::test]
async fn bug88_http_node_response_body_capped_at_1mb() {
    // http 节点注释声称响应体限 1MB，旧实现
    // `resp.bytes()` 实际全量缓冲（URL 支持 {{var}} 从不可信输入解析，
    // 指向大端点 = 内存耗尽面，且整包进 output 落 checkpoint/日志）。
    // 服务器发 2MB；断言：读取停在 1MB + truncated 诚实标记。
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let total = 2 * 1024 * 1024usize;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            total
        );
        let _ = stream.write_all(head.as_bytes());
        // 分块写 2MB（客户端 1MB 即断开，写端 EPIPE 被忽略是预期）
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..(total / chunk.len()) {
            if stream.write_all(&chunk).is_err() {
                break;
            }
        }
        let _ = stream.flush();
    });

    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!(format!("http://127.0.0.1:{}/big", port)),
    );
    let node = make_node("n1", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(
        result.output["truncated"].as_bool(),
        Some(true),
        "超限必须带 truncated 诚实标记"
    );
    let body = result.output["body"].as_str().unwrap();
    assert_eq!(
        body.chars().count(),
        1024 * 1024,
        "响应体读取必须停在 1MB 上限，实际 {} 字节",
        body.chars().count()
    );
}

// ---------------------------------------------------------------------------
// 回归锁：composite 子节点返回 Waiting/Cancelled 必须诚实
// 失败，不得当成功吞掉（缺陷 9 不变量：审批落地前下游不得抢跑）
// ---------------------------------------------------------------------------

/// 返回指定状态的 stub 执行器（模拟停在审批的子节点 / 被取消的子工作流）。
struct StatefulExec {
    state: ExecutionState,
}

#[async_trait]
impl NodeExecutor for StatefulExec {
    async fn execute(
        &self,
        node: &NodeDef,
        _context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({ "status": "waiting_for_review" }),
            error: None,
            state: self.state,
            started_at: Local::now(),
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

fn registry_with_stateful(state: ExecutionState) -> Arc<NodeExecutorRegistry> {
    let registry = Arc::new(NodeExecutorRegistry::new());
    registry.register("pausing", Arc::new(StatefulExec { state }));
    NodeExecutorRegistry::install_composite_executors(&registry);
    registry
}

#[tokio::test]
async fn test_parallel_child_waiting_is_honest_failure() {
    let registry = registry_with_stateful(ExecutionState::Waiting);
    let exec = registry.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "review", "node_type": "pausing", "config": {} },
        ]),
    );
    let node = make_node("par", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Failed,
        "Waiting 子节点必须让 parallel 诚实 Failed，不得当成功"
    );
    let err = result.error.unwrap_or_default();
    assert!(
        err.to_lowercase().contains("waiting"),
        "错误须点名子状态：{err}"
    );
    assert!(err.contains("review") || err.contains("branch_0"), "{err}");
}

#[tokio::test]
async fn test_parallel_child_cancelled_is_honest_failure() {
    let registry = registry_with_stateful(ExecutionState::Cancelled);
    let exec = registry.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "branches".to_string(),
        serde_json::json!([ { "id": "c1", "node_type": "pausing", "config": {} } ]),
    );
    let node = make_node("par", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed);
    assert!(
        result
            .error
            .unwrap_or_default()
            .to_lowercase()
            .contains("cancelled")
    );
}

#[tokio::test]
async fn test_loop_child_waiting_is_honest_failure() {
    let registry = registry_with_stateful(ExecutionState::Waiting);
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("max_iterations".to_string(), serde_json::json!(3));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([ { "id": "review", "node_type": "pausing", "config": {} } ]),
    );
    let node = make_node("lp", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Failed,
        "Waiting 子节点必须让 loop 诚实 Failed 并停止迭代"
    );
    let err = result.error.unwrap_or_default();
    assert!(err.to_lowercase().contains("waiting"), "{err}");
    // 迭代必须立即停止（iteration 0 就失败，不烧满 max_iterations）。
    assert_eq!(
        result.output["iterations"],
        serde_json::json!(0),
        "Waiting 命中后不得继续迭代"
    );
}

#[tokio::test]
async fn test_parallel_completed_child_still_succeeds() {
    // 对照组：Completed 子节点照常成功（回归保护，防一刀切）。
    let registry = registry_with_stateful(ExecutionState::Completed);
    let exec = registry.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([ { "id": "ok", "node_type": "pausing", "config": {} } ]),
    );
    let node = make_node("par", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
}

// ---------------------------------------------------------------------------
// B62（2026-12-27）：复合体内联子节点 retry_count/timeout 生效回归锁
// （BUG-20261129-008 死配置面收口——与 scheduler 顶层同源
// execute_node_with_retry_timeout 共用函数；retry_count 缺省 0 = 旧行为
// 逐字节等价）
// ---------------------------------------------------------------------------

/// 前 `fail_times` 次 Err、之后 Ok 的 flaky 执行器（记录调用次数）。
struct FlakyThenOkExec {
    calls: std::sync::atomic::AtomicUsize,
    fail_times: usize,
}

#[async_trait]
impl NodeExecutor for FlakyThenOkExec {
    async fn execute(
        &self,
        node: &NodeDef,
        _context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n < self.fail_times {
            Err(format!("attempt {} failed", n))
        } else {
            Ok(NodeResult {
                node_id: node.id.clone(),
                output: serde_json::json!({ "ok": true }),
                error: None,
                state: ExecutionState::Completed,
                started_at: Local::now(),
                ended_at: Local::now(),
                metadata: HashMap::new(),
            })
        }
    }
}

fn registry_with_flaky(fail_times: usize) -> Arc<NodeExecutorRegistry> {
    let registry = Arc::new(NodeExecutorRegistry::new());
    registry.register(
        "flaky",
        Arc::new(FlakyThenOkExec {
            calls: std::sync::atomic::AtomicUsize::new(0),
            fail_times,
        }),
    );
    NodeExecutorRegistry::install_composite_executors(&registry);
    registry
}

#[tokio::test(start_paused = true)]
async fn b62_loop_child_retry_count_is_honored() {
    // 子节点 retry_count=3：前 2 次 Err → 退避重试第 3 次成功，loop 正常
    // Completed。旧实现首败即终（零重试）——此测试在 B62 前必红。
    let registry = registry_with_flaky(2);
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("counter"));
    config.insert("max_iterations".to_string(), serde_json::json!(1));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "c1", "node_type": "flaky", "config": {}, "retry_count": 3 },
        ]),
    );
    let node = make_node("lp", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Completed,
        "retry_count=3 必须 2 败后重试成功: {:?}",
        result.error
    );
    assert_eq!(result.output["iterations"], serde_json::json!(1));
}

#[tokio::test]
async fn b62_loop_child_retry_default_zero_is_single_attempt() {
    // retry_count 缺省 0：单次执行首败即终——与旧行为逐字节等价
    // （存量工作流零迁移的语义锚）。
    let registry = registry_with_flaky(2);
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("counter"));
    config.insert("max_iterations".to_string(), serde_json::json!(1));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([ { "id": "c1", "node_type": "flaky", "config": {} } ]),
    );
    let node = make_node("lp", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Failed, "零重试首败即终");
    let err = result.error.unwrap_or_default();
    assert!(
        err.contains("attempt 0 failed"),
        "错误保留子节点原文: {err}"
    );
}

#[tokio::test(start_paused = true)]
async fn b62_parallel_branch_retry_count_is_honored() {
    let registry = registry_with_flaky(1);
    let exec = registry.get("parallel").unwrap();

    let mut config = HashMap::new();
    config.insert(
        "branches".to_string(),
        serde_json::json!([
            { "id": "b1", "node_type": "flaky", "config": {}, "retry_count": 2 },
        ]),
    );
    let node = make_node("par", "parallel", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Completed,
        "分支 retry_count=2 必须 1 败后重试成功: {:?}",
        result.error
    );
    assert_eq!(result.output["branch_0"]["ok"], serde_json::json!(true));
}

#[tokio::test(start_paused = true)]
async fn b62_loop_child_timeout_is_honored() {
    // 子节点 timeout 生效：慢执行器（60s）+ timeout 1s → 子节点超时
    // Err 收账，loop 诚实 Failed（错误带 timed out 原文）。start_paused
    // 虚拟时钟自动推进，零真实等待。（时长形态走 parse_duration 支持的
    // "1s"——毫秒形态 "100ms" 是记录在案的解析盲区，别在测试里踩。）
    struct SleepyExec;
    #[async_trait]
    impl NodeExecutor for SleepyExec {
        async fn execute(
            &self,
            node: &NodeDef,
            _context: &HashMap<String, serde_json::Value>,
            _wf_ctx: &WorkflowContext,
        ) -> Result<NodeResult, String> {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            Ok(NodeResult {
                node_id: node.id.clone(),
                output: serde_json::json!({ "ok": true }),
                error: None,
                state: ExecutionState::Completed,
                started_at: Local::now(),
                ended_at: Local::now(),
                metadata: HashMap::new(),
            })
        }
    }
    let registry = Arc::new(NodeExecutorRegistry::new());
    registry.register("sleepy", Arc::new(SleepyExec));
    NodeExecutorRegistry::install_composite_executors(&registry);
    let exec = registry.get("loop").unwrap();

    let mut config = HashMap::new();
    config.insert("mode".to_string(), serde_json::json!("counter"));
    config.insert("max_iterations".to_string(), serde_json::json!(1));
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "c1", "node_type": "sleepy", "config": {}, "timeout": "1s" },
        ]),
    );
    let node = make_node("lp", "loop", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(
        result.state,
        ExecutionState::Failed,
        "子节点超时必须让 loop 诚实 Failed: {:?}",
        result.error
    );
    let err = result.error.unwrap_or_default();
    assert!(err.contains("timed out"), "错误带子节点超时原文: {err}");
}

// ---------------------------------------------------------------------------
// workflow http 节点 SSRF 闸 + 手动重定向循环
// ---------------------------------------------------------------------------

/// 闸槽是全局静态（gateway 注入形态）——写槽用例互斥，且与既有的
/// 127.0.0.1 mock 用例（w4a_* 等，槽保持 None 不受扰）隔离。
static HTTP_SSRF_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// RAII：测试结束（含 panic）把闸槽清回 None，不污染同进程后续用例。
/// （仅 security 构造——唯一构造点是两个 `#[cfg(feature = "security")]`
/// SSRF 用例；本体不门控时 security 关裁剪组合下 dead_code 红。）
#[cfg(feature = "security")]
struct SsrfSlotReset;
#[cfg(feature = "security")]
impl Drop for SsrfSlotReset {
    fn drop(&mut self) {
        super::set_http_ssrf_guard(None);
    }
}

/// 本地序列 mock：按 `responses` 逐连接回预置原始响应（每响应自带
/// Connection: close 强制关连接——重定向跳间不复用），记录每个连接的
/// 请求首行（"METHOD /path"）供 method 语义断言。返回 (port, 请求记录)。
fn bug324_sequenced_mock(responses: Vec<String>) -> (u16, Arc<parking_lot::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for resp in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // Drain the request head (and any body) so the client can finish.
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = head.lines().next().unwrap_or("").to_string();
            log.lock().push(first);
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (port, requests)
}

fn bug324_ok_body(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

/// 首跳 SSRF 拦截：注入真闸（默认配置 = block_localhost）后，
/// `url: http://127.0.0.1:<port>/` 必须在连接前被拦（Failed + SSRF 注记），
/// 不得把请求发到本地 mock。红证（修复前）：请求直连成功 → Completed。
#[cfg(feature = "security")]
#[tokio::test]
async fn bug324_http_node_localhost_blocked_by_ssrf_guard() {
    use nemesis_security::ssrf::{Guard, SsrfConfig};
    let _serial = HTTP_SSRF_TEST_LOCK.lock().await;
    let _reset = SsrfSlotReset;
    super::set_http_ssrf_guard(Some(Guard::new(SsrfConfig::default()).unwrap()));

    let (port, log) = bug324_sequenced_mock(vec![bug324_ok_body("leaked")]);
    let exec = HTTPNodeExecutor;
    let config = HashMap::from([
        (
            "url".to_string(),
            serde_json::json!(format!("http://127.0.0.1:{}/meta", port)),
        ),
        ("method".to_string(), serde_json::json!("GET")),
    ]);
    let node = make_node("ssrf1", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap_or_default();
    assert!(err.contains("SSRF"), "unexpected error: {err}");
    // 请求不得真发出去（mock 空转 = 连接前已拦）。
    assert!(
        log.lock().is_empty(),
        "request reached local mock: {:?}",
        log.lock()
    );
}

/// 重定向跳 SSRF 拦截：首跳经 allowed_hosts 白名单直通本地 mock，mock 回
/// 302 → `http://169.254.169.254/`（元数据端点）。修复后每一跳都过闸 →
/// 跳 2 被拦（Failed + SSRF）；红证（修复前）：reqwest 自动跟随，撞
/// link-local 连接错误（error 不含 SSRF）→ 断言红。
#[cfg(feature = "security")]
#[tokio::test]
async fn bug324_http_node_redirect_to_metadata_blocked() {
    use nemesis_security::ssrf::{Guard, SsrfConfig};
    let _serial = HTTP_SSRF_TEST_LOCK.lock().await;
    let _reset = SsrfSlotReset;
    let cfg = SsrfConfig {
        allowed_hosts: vec!["127.0.0.1".to_string()],
        ..SsrfConfig::default()
    };
    super::set_http_ssrf_guard(Some(Guard::new(cfg).unwrap()));

    let (port, _log) = bug324_sequenced_mock(vec![
        "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
        bug324_ok_body("should-never-be-served"),
    ]);
    let exec = HTTPNodeExecutor;
    let config = HashMap::from([
        (
            "url".to_string(),
            serde_json::json!(format!("http://127.0.0.1:{}/start", port)),
        ),
        ("method".to_string(), serde_json::json!("GET")),
    ]);
    let node = make_node("ssrf2", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();

    assert_eq!(result.state, ExecutionState::Failed);
    let err = result.error.unwrap_or_default();
    assert!(err.contains("SSRF"), "unexpected error: {err}");
}

/// 行为保持锁（修复前后都应绿）：307 保持 method + body（reqwest 默认
/// 语义——手动循环必须等价替代，不得把 POST 307 降成 GET）。同拿
/// TEST_LOCK：并行注闸用例会把 127.0.0.1 拦掉（槽是全局静态）。
#[tokio::test]
async fn bug324_http_node_307_preserves_post_method() {
    let _serial = HTTP_SSRF_TEST_LOCK.lock().await;
    let (p2, log2) = bug324_sequenced_mock(vec![bug324_ok_body("post-target")]);
    let (p1, log1) = bug324_sequenced_mock(vec![format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{}/b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        p2
    )]);
    let exec = HTTPNodeExecutor;
    let config = HashMap::from([
        (
            "url".to_string(),
            serde_json::json!(format!("http://127.0.0.1:{}/a", p1)),
        ),
        ("method".to_string(), serde_json::json!("POST")),
        ("body".to_string(), serde_json::json!("payload")),
    ]);
    let node = make_node("r307", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(*log1.lock(), vec![format!("POST /a HTTP/1.1")]);
    assert_eq!(*log2.lock(), vec![format!("POST /b HTTP/1.1")]);
}

/// 行为保持锁（修复前后都应绿）：302 把 POST 转 GET（浏览器/reqwest 惯例）。
#[tokio::test]
async fn bug324_http_node_302_converts_post_to_get() {
    let _serial = HTTP_SSRF_TEST_LOCK.lock().await;
    let (p2, log2) = bug324_sequenced_mock(vec![bug324_ok_body("get-target")]);
    let (p1, log1) = bug324_sequenced_mock(vec![format!(
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        p2
    )]);
    let exec = HTTPNodeExecutor;
    let config = HashMap::from([
        (
            "url".to_string(),
            serde_json::json!(format!("http://127.0.0.1:{}/a", p1)),
        ),
        ("method".to_string(), serde_json::json!("POST")),
        ("body".to_string(), serde_json::json!("payload")),
    ]);
    let node = make_node("r302", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(*log1.lock(), vec![format!("POST /a HTTP/1.1")]);
    assert_eq!(*log2.lock(), vec![format!("GET /b HTTP/1.1")]);
}

// ---------------------------------------------------------------------------
// 重定向跨源判定（剥敏感头开关）漏 scheme 维度
// ---------------------------------------------------------------------------

/// bug352 变体 mock：记录每个连接的完整请求头（剥头断言要看 Authorization
/// 行，首行 mock 只记 "METHOD /path"）。其余同 bug324_sequenced_mock。
fn bug352_sequenced_mock_heads(
    responses: Vec<String>,
) -> (u16, Arc<parking_lot::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for resp in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            log.lock().push(head);
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (port, requests)
}

/// 判定纯函数单测（RED 主证）：scheme 变化即跨源（reqwest
/// remove_sensitive_headers 同判）。红证（修复前）：裸 `port()` 对无显式
/// 端口 URL 恒 `None`，`None==None` + host 相同 → `https://host →
/// http://host` 默认端口降级不触发剥头，Authorization/cookie 明文跟随。
#[test]
fn bug352_redirect_cross_origin_scheme_change_is_cross_origin() {
    use super::redirect_cross_origin;
    // 默认端口降级（本 BUG 主形态）。
    let base = reqwest::Url::parse("https://api.example.com/v1").unwrap();
    let next = reqwest::Url::parse("http://api.example.com/v1/final").unwrap();
    assert!(
        redirect_cross_origin(&base, &next),
        "https→http 同 host 默认端口降级必须视为跨源（剥凭据头）"
    );
    // 升级方向同判（reqwest 语义：跨 scheme 即剥，不区分升降）。
    let base = reqwest::Url::parse("http://api.example.com/v1").unwrap();
    let next = reqwest::Url::parse("https://api.example.com/v1/final").unwrap();
    assert!(
        redirect_cross_origin(&base, &next),
        "http→https 同 host 升级同样跨源"
    );
    // 显式端口形态：端口相同、scheme 不同 → 仍跨源（裸 port() 比较完全漏掉）。
    let base = reqwest::Url::parse("https://api.example.com:8443/v1").unwrap();
    let next = reqwest::Url::parse("http://api.example.com:8443/v1/final").unwrap();
    assert!(
        redirect_cross_origin(&base, &next),
        "https:8443→http:8443 显式端口跨 scheme 必须跨源"
    );
}

/// 行为锁（修复前后都绿，实测确认）：`Url` 解析时把显式默认端口归一化掉
///（`http://host:80` 的 `port()` 已是 None），显式与省略形态本就同源。
/// 同时钉住 `port_or_known_default()` 契约面：解析产物下它与 `port()`
/// 等值（默认端口必为 None），选它纯为对齐 reqwest 判定形态。
#[test]
fn bug352_redirect_cross_origin_default_port_forms_same_origin() {
    use super::redirect_cross_origin;
    let base = reqwest::Url::parse("http://api.example.com:80/v1").unwrap();
    let next = reqwest::Url::parse("http://api.example.com/v1/final").unwrap();
    assert!(
        !redirect_cross_origin(&base, &next),
        "http:80 → http（省略默认端口）同源，不得触发剥头（reqwest 契约）"
    );
}

/// 行为锁（修复前后都应绿）：同源（host+port+scheme 全同）不剥；host 变 /
/// port 变各自独立触发剥头。
#[test]
fn bug352_redirect_cross_origin_behavior_locks() {
    use super::redirect_cross_origin;
    let base = reqwest::Url::parse("http://api.example.com/a").unwrap();
    // 同源不剥。
    let next = reqwest::Url::parse("http://api.example.com/b").unwrap();
    assert!(!redirect_cross_origin(&base, &next));
    // host 变。
    let next = reqwest::Url::parse("http://other.example.com/b").unwrap();
    assert!(redirect_cross_origin(&base, &next));
    // port 变。
    let next = reqwest::Url::parse("http://api.example.com:8080/b").unwrap();
    assert!(redirect_cross_origin(&base, &next));
}

/// 集成行为锁（修复前后都应绿）：跨源（不同端口）302 → 第二跳请求头剥掉
/// Authorization——证明纯函数判定已接线进手动重定向循环（端到端机械有效）。
#[tokio::test]
async fn bug352_http_node_redirect_strips_auth_cross_origin() {
    let _serial = HTTP_SSRF_TEST_LOCK.lock().await;
    let (p2, heads2) = bug352_sequenced_mock_heads(vec![bug324_ok_body("final")]);
    let (p1, heads1) = bug352_sequenced_mock_heads(vec![format!(
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        p2
    )]);
    let exec = HTTPNodeExecutor;
    let config = HashMap::from([
        (
            "url".to_string(),
            serde_json::json!(format!("http://127.0.0.1:{}/a", p1)),
        ),
        ("method".to_string(), serde_json::json!("GET")),
        (
            "headers".to_string(),
            serde_json::json!({"Authorization": "Bearer secret-cred"}),
        ),
    ]);
    let node = make_node("r352a", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    let h1 = heads1.lock()[0].to_lowercase();
    assert!(
        h1.contains("authorization: bearer secret-cred"),
        "hop1 必须携带 Authorization: {h1}"
    );
    let h2 = heads2.lock()[0].to_lowercase();
    assert!(
        !h2.contains("authorization"),
        "hop2（跨源）必须剥掉 Authorization: {h2}"
    );
}

/// 集成行为锁（修复前后都应绿）：同源（同 host+port）302 → Authorization
/// 保留（reqwest 契约：同源不剥——重定向到同站路径是常态操作，误剥会破坏
/// 带 cookie 的站点跟随）。
#[tokio::test]
async fn bug352_http_node_redirect_keeps_auth_same_origin() {
    let _serial = HTTP_SSRF_TEST_LOCK.lock().await;
    let (p, heads) = bug352_sequenced_mock_heads(vec![
        // 相对 Location：base.join("/b") 解析回同源（同 host+port）。
        "HTTP/1.1 302 Found\r\nLocation: /b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_string(),
        bug324_ok_body("final"),
    ]);
    let exec = HTTPNodeExecutor;
    let config = HashMap::from([
        (
            "url".to_string(),
            serde_json::json!(format!("http://127.0.0.1:{}/a", p)),
        ),
        ("method".to_string(), serde_json::json!("GET")),
        (
            "headers".to_string(),
            serde_json::json!({"Authorization": "Bearer secret-cred"}),
        ),
    ]);
    let node = make_node("r352b", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(heads.lock().len(), 2, "两跳都应到达 mock");
    let h2 = heads.lock()[1].to_lowercase();
    assert!(
        h2.contains("authorization: bearer secret-cred"),
        "hop2（同源）必须保留 Authorization: {h2}"
    );
}

/// 红证（BUG-20261116-013）：跨源 302 携带**自定义**凭据头（x-api-key——
/// 014 防线认定的凭据载体类，不在 authorization/cookie/proxy-authorization
/// 三头名单内）→ 旧代码三头固定名单拦不住，header 原样流向重定向目标主机。
/// 修复 = 跨源跳剥**全部**请求头（作者配置头整体视为潜在凭据材料；
/// 同源跳语义不变）。断言：hop1 带 X-Api-Key，hop2（跨端口）不带任何
/// 作者配置头。
#[tokio::test]
async fn bug20261116013_http_node_custom_credential_header_stripped_cross_origin() {
    let _serial = HTTP_SSRF_TEST_LOCK.lock().await;
    let (p2, heads2) = bug352_sequenced_mock_heads(vec![bug324_ok_body("final")]);
    let (p1, heads1) = bug352_sequenced_mock_heads(vec![format!(
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        p2
    )]);
    let exec = HTTPNodeExecutor;
    let config = HashMap::from([
        (
            "url".to_string(),
            serde_json::json!(format!("http://127.0.0.1:{}/a", p1)),
        ),
        ("method".to_string(), serde_json::json!("GET")),
        (
            "headers".to_string(),
            serde_json::json!({"X-Api-Key": "custom-secret-key"}),
        ),
    ]);
    let node = make_node("r13a", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .unwrap();
    assert_eq!(result.state, ExecutionState::Completed);
    let h1 = heads1.lock()[0].to_lowercase();
    assert!(
        h1.contains("x-api-key: custom-secret-key"),
        "hop1 必须携带作者配置的 X-Api-Key: {h1}"
    );
    let h2 = heads2.lock()[0].to_lowercase();
    assert!(
        !h2.contains("x-api-key"),
        "hop2（跨源）必须剥掉自定义凭据头 X-Api-Key: {h2}"
    );
}

// ── BUG-20261117-062：`!` 前缀迭代化（旧自递归 `!×N` 每层一帧无深度帽，
// 模板解析后的数据值可携带上万 `!` → 栈溢出 abort 全进程；现剥前缀计数 +
// 按奇偶取反，核心只求值一次，语义与旧递归逐字节一致）──

#[test]
fn test_negation_prefix_parity() {
    let ctx: HashMap<String, serde_json::Value> = HashMap::new();
    assert!(evaluate_condition("true", &ctx));
    assert!(!evaluate_condition("!true", &ctx));
    assert!(evaluate_condition("!!true", &ctx));
    assert!(!evaluate_condition("!!!true", &ctx));
    // 旧递归形态空串锚点：剥空 → false（再按奇偶取反）。
    assert!(evaluate_condition("!", &ctx));
    assert!(!evaluate_condition("!!", &ctx));
}

#[test]
fn test_negation_prefix_interleaved_whitespace() {
    let ctx: HashMap<String, serde_json::Value> = HashMap::new();
    assert!(!evaluate_condition("!  true", &ctx));
    assert!(evaluate_condition("!  !  true", &ctx));
}

#[test]
fn test_negation_prefix_mass_chain_no_crash() {
    // 数据面实锤形态：节点输出值携带 5 万零一个 `!` 经 {{x}} 模板解析进
    // 条件——修复前 5 万帧自递归 = 栈溢出 abort 全进程；修复后迭代零递归。
    let mut ctx: HashMap<String, serde_json::Value> = HashMap::new();
    ctx.insert(
        "x".to_string(),
        serde_json::json!(format!("{}true", "!".repeat(50_001))),
    );
    // 50_001 层取反（奇）→ !true = false。
    assert!(!evaluate_condition("{{x}}", &ctx));
}

#[tokio::test]
async fn test_http_node_body_read_timeout_stalled_server() {
    // BUG-20261119-184 回归锁：响应头已回、body 永不发送——body 读取必须
    // 受 timeout_secs 约束（修复前 chunk loop 无时间界，慢滴服务器一秒滴
    // 一字即无限拖住节点；send 的 tokio timeout 只盖到响应头阶段）。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local server");
    let addr = listener.local_addr().expect("local_addr");
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            use std::io::{Read as _, Write as _};
            let mut req = [0u8; 4096];
            let _ = sock.read(&mut req); // 先读请求（免 RST，plugin 同款模式）
            std::thread::sleep(std::time::Duration::from_millis(50)); // 请求尾送达后再响应（防 hyper UnexpectedMessage 竞态）
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n");
            // 不发 body、不关连接：chunk() 只能等超时。
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!(format!("http://{addr}/")),
    );
    config.insert("timeout_secs".to_string(), serde_json::json!(1));
    let node = make_node("n1", "http", config);
    let start = std::time::Instant::now();
    let result = exec.execute(&node, &HashMap::new(), &empty_wf_ctx()).await;
    let elapsed = start.elapsed();
    match result {
        Err(e) => assert!(
            e.contains("body read timed out"),
            "expected body-read timeout error, got: {e}"
        ),
        Ok(r) => panic!(
            "stalled body must time out, got state={:?} output={:?}",
            r.state, r.output
        ),
    }
    assert!(
        elapsed < std::time::Duration::from_secs(15),
        "timeout must fire near the 1s budget, took {elapsed:?}"
    );
}

#[tokio::test]
async fn test_http_node_body_read_healthy_path() {
    // 阳性对照：完整响应体正常送达——超时包裹不改变健康路径行为。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local server");
    let addr = listener.local_addr().expect("local_addr");
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            use std::io::{Read as _, Write as _};
            let mut req = [0u8; 4096];
            let _ = sock.read(&mut req); // 先读请求：收队列有未读数据即关闭会 RST 并丢弃响应（plugin 同款模式）
            std::thread::sleep(std::time::Duration::from_millis(50)); // 请求尾送达后再响应（防 hyper UnexpectedMessage 竞态）
            let body = b"hello workflow";
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.write_all(body);
        }
    });
    let exec = HTTPNodeExecutor;
    let mut config = HashMap::new();
    config.insert(
        "url".to_string(),
        serde_json::json!(format!("http://{addr}/")),
    );
    config.insert("timeout_secs".to_string(), serde_json::json!(5));
    let node = make_node("n1", "http", config);
    let result = exec
        .execute(&node, &HashMap::new(), &empty_wf_ctx())
        .await
        .expect("healthy path must not error at engine level");
    assert_eq!(result.state, ExecutionState::Completed);
    assert_eq!(result.output["body"].as_str(), Some("hello workflow"));
    assert_eq!(result.output["truncated"].as_bool(), Some(false));
}

/// BUG-20261213-047：SUPPORTED_TRANSFORM_EXPRESSIONS 常量与执行器 match
/// 臂一致性钉——常量里每个表达式都必须真正可执行（不得含 unknown 拒收）。
/// 装载期校验消费该常量：const 与执行器漂移 = 校验放行运行期炸。
#[tokio::test]
async fn test_supported_transform_expressions_const_matches_executor() {
    let exec = TransformNodeExecutor;
    for expr in crate::nodes::SUPPORTED_TRANSFORM_EXPRESSIONS {
        let mut config = HashMap::new();
        config.insert("expression".to_string(), serde_json::json!(expr));
        if *expr == "regex_match" {
            config.insert("arg".to_string(), serde_json::json!("a"));
        }
        let node = make_node("n1", "transform", config);
        let result = exec
            .execute(&node, &HashMap::new(), &empty_wf_ctx())
            .await
            .unwrap();
        let not_unknown = result
            .error
            .as_ref()
            .map(|e| !e.contains("unknown expression"))
            .unwrap_or(true);
        assert!(
            not_unknown,
            "SUPPORTED 常量成员 {expr:?} 被执行器拒为 unknown——const 与 match 臂漂移"
        );
    }
}
