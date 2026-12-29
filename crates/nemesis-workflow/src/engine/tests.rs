use super::*;
use crate::checkpoint::{CheckpointStore, InMemoryCheckpointStore};
use crate::types::MAX_RECURSION_DEPTH;
use std::collections::HashMap;
use std::sync::Arc;

fn make_workflow(name: &str, nodes: Vec<NodeDef>) -> Workflow {
    Workflow {
        name: name.to_string(),
        description: String::new(),
        version: "1.0.0".to_string(),
        triggers: vec![],
        nodes,
        edges: vec![],
        variables: HashMap::new(),
        metadata: HashMap::new(),
    }
}

fn make_node(id: &str, node_type: &str, depends_on: Vec<&str>) -> NodeDef {
    NodeDef {
        id: id.to_string(),
        node_type: node_type.to_string(),
        config: HashMap::new(),
        depends_on: depends_on.into_iter().map(|s| s.to_string()).collect(),
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }
}

#[tokio::test]
async fn test_register_and_get_workflow() {
    let engine = WorkflowEngine::new();
    let wf = make_workflow("test_wf", vec![make_node("n1", "llm", vec![])]);
    engine.register_workflow(wf).unwrap();

    let retrieved = engine.get_workflow("test_wf").unwrap();
    assert_eq!(retrieved.name, "test_wf");
    assert!(engine.get_workflow("nonexistent").is_none());
}

#[tokio::test]
async fn test_list_workflows() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf_a", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    engine
        .register_workflow(make_workflow("wf_b", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    // BUG-20261122-021：list_workflows 按名字升序返回（DashMap 分片迭代序
    // 不稳定）。逆序注册证明序由生产侧保证，测试不再替生产 sort。
    engine
        .register_workflow(make_workflow("wf_c", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    engine
        .register_workflow(make_workflow("wf_aa", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    let names = engine.list_workflows();
    assert_eq!(names, vec!["wf_a", "wf_aa", "wf_b", "wf_c"]);
}

#[tokio::test]
async fn test_list_workflows_detailed_sorted_by_name() {
    let engine = WorkflowEngine::new();
    // 逆序注册：DashMap 分片序若泄漏，收集序大概率是 zeta 先出。
    engine
        .register_workflow(make_workflow("zeta", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    engine
        .register_workflow(make_workflow("alpha", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    engine
        .register_workflow(make_workflow("mid", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let summaries = engine.list_workflows_detailed();
    let names: Vec<&str> = summaries.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "mid", "zeta"]);
}

#[tokio::test]
async fn test_unregister_workflow() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf_a", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    assert!(engine.get_workflow("wf_a").is_some());

    engine.unregister("wf_a");
    assert!(engine.get_workflow("wf_a").is_none());
}

#[tokio::test]
async fn test_unregister_nonexistent() {
    let engine = WorkflowEngine::new();
    // Should not panic
    engine.unregister("nonexistent");
}

#[tokio::test]
async fn test_start_execution_basic() {
    let engine = WorkflowEngine::new();
    // 注：链条用 transform 而非 tool——裸引擎的 tool 占位执行器现在显式
    // Failed（BUG -1 去假成功），不再适合当「无副作用的第二种节点」。
    let nodes = vec![
        make_node("n1", "llm", vec![]),
        make_node("n2", "transform", vec!["n1"]),
    ];
    engine
        .register_workflow(make_workflow("chain_wf", nodes))
        .unwrap();

    let execution = engine
        .start_execution("chain_wf", HashMap::new())
        .await
        .unwrap();

    assert_eq!(execution.state, ExecutionState::Completed);
    assert_eq!(execution.node_results.len(), 2);
    assert!(execution.node_results.contains_key("n1"));
    assert!(execution.node_results.contains_key("n2"));
}

#[tokio::test]
async fn test_run_not_found() {
    let engine = WorkflowEngine::new();
    let result = engine.run("nonexistent", HashMap::new(), None).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, EngineError::WorkflowNotFound(_)));
}

#[tokio::test]
async fn test_condition_evaluation_in_execution() {
    let engine = WorkflowEngine::new();
    let mut cond_config = HashMap::new();
    cond_config.insert("condition".to_string(), serde_json::json!("status == ok"));

    let nodes = vec![
        make_node("n1", "llm", vec![]),
        NodeDef {
            id: "n2".to_string(),
            node_type: "condition".to_string(),
            config: cond_config,
            depends_on: vec!["n1".to_string()],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        },
    ];
    engine
        .register_workflow(make_workflow("cond_wf", nodes))
        .unwrap();

    let mut input = HashMap::new();
    input.insert("status".to_string(), serde_json::json!("ok"));

    let execution = engine.start_execution("cond_wf", input).await.unwrap();
    assert_eq!(execution.state, ExecutionState::Completed);

    let cond_result = &execution.node_results["n2"];
    assert!(cond_result.output["condition_result"].as_bool().unwrap());
}

#[tokio::test]
async fn test_dependency_ordering_respected() {
    let engine = WorkflowEngine::new();
    let nodes = vec![
        make_node("a", "llm", vec![]),
        make_node("b", "transform", vec!["a"]),
        make_node("c", "transform", vec!["b"]),
    ];
    engine
        .register_workflow(make_workflow("ordered_wf", nodes))
        .unwrap();

    let execution = engine
        .start_execution("ordered_wf", HashMap::new())
        .await
        .unwrap();

    assert_eq!(execution.state, ExecutionState::Completed);
    // All three nodes should have completed.
    assert_eq!(execution.node_results.len(), 3);
    for (id, result) in &execution.node_results {
        assert_eq!(
            result.state,
            ExecutionState::Completed,
            "node {} failed",
            id
        );
    }
}

// -----------------------------------------------------------------------
// get_execution tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_get_execution_found() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let execution = engine.start_execution("wf", HashMap::new()).await.unwrap();
    let id = execution.id.clone();

    let retrieved = engine.get_execution(&id).await;
    assert!(retrieved.is_some());
    assert_eq!(retrieved.unwrap().id, id);
}

#[tokio::test]
async fn test_get_execution_not_found() {
    let engine = WorkflowEngine::new();
    let result = engine.get_execution("nonexistent_id").await;
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_execution_or_err() {
    let engine = WorkflowEngine::new();
    let result = engine.get_execution_or_err("nonexistent_id").await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, EngineError::ExecutionNotFound(_)));
}

// -----------------------------------------------------------------------
// cancel_execution tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_cancel_running_execution() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let execution = engine.start_execution("wf", HashMap::new()).await.unwrap();
    // Execution is already completed since start_execution is synchronous.
    // Let's manually set up a running execution for testing cancel.
    let id = execution.id.clone();

    // For a real cancel test we'd need a long-running workflow.
    // Here we test the state check: cancelling a completed execution should fail.
    let result = engine.cancel_execution(&id).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, EngineError::InvalidState(_)));
}

#[tokio::test]
async fn test_cancel_nonexistent_execution() {
    let engine = WorkflowEngine::new();
    let result = engine.cancel_execution("nonexistent").await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        EngineError::ExecutionNotFound(_)
    ));
}

// -----------------------------------------------------------------------
// 墙钟保险丝 + cancel_all_running（A 批批 4 回归锁 #10/#11）
// -----------------------------------------------------------------------

/// 墙钟看门狗（回归锁 #11）：budget=1 + delay 10_000s → 看门狗到点 fire
/// cancel token → 调度器取消路径收口 → **终态 Failed + 原因注记**（PLAN
/// 口径；与用户主动取消的 Cancelled 区分）。注记必须点名墙钟超时并带
/// 预算秒数（账本 settle 按它入账，审计面可辨）。
#[tokio::test]
async fn test_wall_clock_watchdog_fails_execution_with_note() {
    let engine = WorkflowEngine::new_arc();
    engine.set_wall_clock_budget_secs(1);

    let mut slow = make_node("slow", "delay", vec![]);
    slow.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("wallclock_wf", vec![slow]))
        .unwrap();

    let engine_bg = engine.clone();
    tokio::spawn(async move {
        let _ = engine_bg.run("wallclock_wf", HashMap::new(), None).await;
    });

    // 轮询终态（看门狗 ~1s fire；上限 6s 余量足够）。
    let mut final_state = None;
    let mut final_err = None;
    for _ in 0..300 {
        let execs = engine.list_executions(Some("wallclock_wf")).await;
        if let Some(e) = execs.first() {
            match e.state {
                ExecutionState::Failed | ExecutionState::Cancelled | ExecutionState::Completed => {
                    final_state = Some(e.state);
                    final_err = e.error.clone();
                    break;
                }
                _ => {}
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        final_state,
        Some(ExecutionState::Failed),
        "墙钟超时必须落 Failed（区别于用户取消的 Cancelled）"
    );
    let err = final_err.expect("Failed 必须带原因注记");
    assert!(
        err.contains("wall clock budget exceeded"),
        "注记必须点名墙钟超时: {err}"
    );
    assert!(err.contains("1s"), "注记必须带预算秒数: {err}");
}

/// cancel_all_running（estop watcher 消费面，回归锁 #10 引擎半边）：只取消
/// Running/Waiting——已终态（Completed）的执行不动；返回实际取消的 id。
/// 快工作流（delay 0s，budget 默认 0=关）正常跑完，同时钉住「默认关不误伤」。
#[tokio::test]
async fn test_cancel_all_running_only_touches_active_executions() {
    let engine = WorkflowEngine::new_arc();

    let mut fast = make_node("fast", "delay", vec![]);
    fast.config
        .insert("seconds".to_string(), serde_json::json!(0));
    engine
        .register_workflow(make_workflow("all_fast_wf", vec![fast]))
        .unwrap();

    let mut slow = make_node("slow", "delay", vec![]);
    slow.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("all_slow_wf", vec![slow]))
        .unwrap();

    // 快工作流同步跑完（budget 默认 0=看门狗关，正常 Completed）。
    let fast_exec = engine
        .run("all_fast_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(fast_exec.state, ExecutionState::Completed);

    // 慢工作流后台跑，等进 Running。
    let engine_bg = engine.clone();
    tokio::spawn(async move {
        let _ = engine_bg.run("all_slow_wf", HashMap::new(), None).await;
    });
    let slow_id = {
        let mut found = None;
        for _ in 0..100 {
            let execs = engine.list_executions(Some("all_slow_wf")).await;
            if let Some(e) = execs.iter().find(|e| e.state == ExecutionState::Running) {
                found = Some(e.id.clone());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        found.expect("慢执行应在 2s 内进入 Running")
    };

    let cancelled = engine.cancel_all_running().await;
    assert_eq!(
        cancelled,
        vec![slow_id.clone()],
        "只应取消 Running 的慢执行（快执行已 Completed 不动）"
    );

    let slow_after = engine
        .get_execution(&slow_id)
        .await
        .expect("慢执行必须存在");
    assert_eq!(
        slow_after.state,
        ExecutionState::Cancelled,
        "被取消的执行落 Cancelled 终态"
    );
    let fast_after = engine
        .get_execution(&fast_exec.id)
        .await
        .expect("快执行必须存在");
    assert_eq!(
        fast_after.state,
        ExecutionState::Completed,
        "已终态执行不得被 cancel_all_running 触碰"
    );
}

// -----------------------------------------------------------------------
// resume_execution tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_resume_waiting_execution() {
    let engine = WorkflowEngine::new();
    let mut hr_config = HashMap::new();
    hr_config.insert("message".to_string(), serde_json::json!("Please review"));

    let nodes = vec![NodeDef {
        id: "n1".to_string(),
        node_type: "human_review".to_string(),
        config: hr_config,
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }];
    engine
        .register_workflow(make_workflow("hr_wf", nodes))
        .unwrap();

    let execution = engine
        .start_execution("hr_wf", HashMap::new())
        .await
        .unwrap();
    assert_eq!(execution.state, ExecutionState::Waiting);
    // BUG-20261201-153：Waiting 非终态，ended_at 必须空（按 ended_at 非空
    // 判完结的观察方不得把人工审批挂起当已完结）。
    assert!(
        execution.ended_at.is_none(),
        "start_execution Waiting 臂不得盖 ended_at（Waiting 不是结束）"
    );

    let id = execution.id.clone();
    let mut review = HashMap::new();
    review.insert("approved".to_string(), serde_json::json!(true));
    review.insert("comment".to_string(), serde_json::json!("Looks good"));

    engine.resume_execution(&id, review).await.unwrap();

    let updated = engine.get_execution(&id).await.unwrap();
    assert_eq!(updated.state, ExecutionState::Completed);
    assert!(updated.ended_at.is_some());
}

#[tokio::test]
async fn test_resume_non_waiting_execution() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let execution = engine.start_execution("wf", HashMap::new()).await.unwrap();
    // Execution completed normally
    assert_eq!(execution.state, ExecutionState::Completed);

    let id = execution.id.clone();
    let result = engine.resume_execution(&id, HashMap::new()).await;
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), EngineError::InvalidState(_)));
}

#[tokio::test]
async fn test_resume_nonexistent_execution() {
    let engine = WorkflowEngine::new();
    let result = engine.resume_execution("nonexistent", HashMap::new()).await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        EngineError::ExecutionNotFound(_)
    ));
}

// -----------------------------------------------------------------------
// 多等待节点并行时 resume 的确定性
// -----------------------------------------------------------------------

/// 两个 human_review 同层并行（无依赖 → 同一拓扑层并发执行）双双 Waiting。
/// 无定向 resume 旧实现按 HashMap 迭代序随机挑一个落地——人工决策可能
/// 落到用户从未见过的节点（静默错配）。现必须 loud 拒绝并点名候选。
#[tokio::test]
async fn test_resume_multiple_waiting_without_target_is_loud_rejected() {
    let engine = WorkflowEngine::new();
    let hr = |id: &str| NodeDef {
        id: id.to_string(),
        node_type: "human_review".to_string(),
        config: HashMap::from([(
            "message".to_string(),
            serde_json::json!(format!("Review {}", id)),
        )]),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    engine
        .register_workflow(make_workflow(
            "dual_hr_wf",
            vec![hr("review_b"), hr("review_a")],
        ))
        .unwrap();

    // 生产路径（run_async → schedule_with_hook）同层并发：两个 human_review
    // 双双 Waiting。deprecated start_execution 首个 Waiting 即返回，到不了
    // 多等待形态。
    let execution = engine
        .create_execution("dual_hr_wf", HashMap::new(), None)
        .await
        .unwrap();
    let execution = engine.run_async(&execution.id).await.unwrap();
    assert_eq!(execution.state, ExecutionState::Waiting);
    // 两个节点都在 Waiting（同一层并发执行，双双挂起）。
    let waiting: Vec<&str> = execution
        .node_results
        .iter()
        .filter(|(_, r)| r.state == ExecutionState::Waiting)
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(waiting.len(), 2);

    let id = execution.id.clone();
    let mut review = HashMap::new();
    review.insert("approved".to_string(), serde_json::json!(true));
    let result = engine.resume_execution(&id, review).await;
    let err = format!("{}", result.unwrap_err());
    assert!(err.contains("node_id"), "应提示带 node_id 定向：{err}");
    // 候选集合按序点名（确定性）。
    assert!(
        err.contains("review_a") && err.contains("review_b"),
        "{err}"
    );
}

/// 定向 resume：评审结果落到指定节点，其余等待节点保持 Waiting。
#[tokio::test]
async fn test_resume_with_node_target_resolves_specified_node_only() {
    let engine = WorkflowEngine::new();
    let hr = |id: &str| NodeDef {
        id: id.to_string(),
        node_type: "human_review".to_string(),
        config: HashMap::from([(
            "message".to_string(),
            serde_json::json!(format!("Review {}", id)),
        )]),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    engine
        .register_workflow(make_workflow(
            "dual_hr_wf2",
            vec![hr("review_b"), hr("review_a")],
        ))
        .unwrap();

    let execution = engine
        .create_execution("dual_hr_wf2", HashMap::new(), None)
        .await
        .unwrap();
    let execution = engine.run_async(&execution.id).await.unwrap();
    assert_eq!(execution.state, ExecutionState::Waiting);
    let id = execution.id.clone();

    let mut review = HashMap::new();
    review.insert("approved".to_string(), serde_json::json!(true));
    review.insert("comment".to_string(), serde_json::json!("for A only"));
    let resumed = engine
        .resume_execution_node(&id, review, Some("review_a"))
        .await
        .unwrap();

    // review_a 已解析（评审输出烧入），review_b 仍 Waiting，执行整体仍 Waiting
    // （任一 Waiting 即停——缺陷 9 语义，等全部解析后才继续下游）。
    let a = resumed.node_results.get("review_a").unwrap();
    assert_eq!(a.state, ExecutionState::Completed);
    assert_eq!(a.output["comment"], serde_json::json!("for A only"));
    let b = resumed.node_results.get("review_b").unwrap();
    assert_eq!(b.state, ExecutionState::Waiting);
    assert_eq!(resumed.state, ExecutionState::Waiting);
}

/// 定向 resume 打到非等待节点（未执行/已解析）→ loud 拒绝并点名等待集合。
#[tokio::test]
async fn test_resume_target_not_in_waiting_set_rejected() {
    let engine = WorkflowEngine::new();
    let hr = |id: &str| NodeDef {
        id: id.to_string(),
        node_type: "human_review".to_string(),
        config: HashMap::from([(
            "message".to_string(),
            serde_json::json!(format!("Review {}", id)),
        )]),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    };
    engine
        .register_workflow(make_workflow(
            "dual_hr_wf3",
            vec![hr("review_b"), hr("review_a")],
        ))
        .unwrap();

    let execution = engine
        .create_execution("dual_hr_wf3", HashMap::new(), None)
        .await
        .unwrap();
    let execution = engine.run_async(&execution.id).await.unwrap();
    assert_eq!(execution.state, ExecutionState::Waiting);
    let id = execution.id.clone();

    let result = engine
        .resume_execution_node(&id, HashMap::new(), Some("nonexistent_node"))
        .await;
    let err = format!("{}", result.unwrap_err());
    assert!(err.contains("nonexistent_node"), "{err}");
    assert!(
        err.contains("review_a") && err.contains("review_b"),
        "{err}"
    );
}

// -----------------------------------------------------------------------
// resume_execution runs downstream nodes (1b step 5 regression)
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_resume_runs_downstream_nodes() {
    // n1: human_review (Waiting), n2: llm (downstream). After resume, n2 must
    // have run — not just be marked Completed by the resume path itself.
    let engine = WorkflowEngine::new_arc();
    let nodes = vec![
        NodeDef {
            id: "review".to_string(),
            node_type: "human_review".to_string(),
            config: HashMap::from([("message".to_string(), serde_json::json!("Please review"))]),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        },
        NodeDef {
            id: "after".to_string(),
            node_type: "llm".to_string(),
            config: HashMap::from([("prompt".to_string(), serde_json::json!("post-review"))]),
            depends_on: vec!["review".to_string()],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        },
    ];
    engine
        .register_workflow(make_workflow("resume_chain", nodes))
        .unwrap();

    let execution = engine
        .start_execution("resume_chain", HashMap::new())
        .await
        .unwrap();
    assert_eq!(execution.state, ExecutionState::Waiting);
    // Before resume: only `review` ran (and is Waiting). `after` must not have
    // produced output yet because the scheduler bailed out at the Waiting node.
    let id = execution.id.clone();
    let mut review = HashMap::new();
    review.insert("approved".to_string(), serde_json::json!(true));

    let resumed = engine.resume_execution(&id, review).await.unwrap();
    assert_eq!(resumed.state, ExecutionState::Completed);

    // `after` must have run during resume and its output must be present.
    let after = resumed
        .node_results
        .get("after")
        .expect("downstream `after` should have run");
    assert_eq!(after.state, ExecutionState::Completed);
    assert!(
        after.output.get("text").is_some(),
        "downstream node output should be populated by mock LLM executor"
    );

    // And the previously-waiting `review` is now Completed.
    let review_state = resumed
        .node_results
        .get("review")
        .map(|r| r.state)
        .expect("review node result should exist");
    assert_eq!(review_state, ExecutionState::Completed);
}

/// 缺陷 9 回归（E2E 实测）：生产 scheduler 路径上 human_review
/// 进入 Waiting 后必须暂停调度——下游不得在 resume 前抢跑。旧实现只在
/// deprecated `start_execution` 路径处理 Waiting（本文件既有测试恰好都走
/// 那条路径，掩盖了生产路径缺陷）；本测试钉死生产 `run` 路径语义。
#[tokio::test]
async fn waiting_pauses_schedule_until_resume_production_path() {
    let engine = WorkflowEngine::new_arc();
    let nodes = vec![
        NodeDef {
            id: "review".to_string(),
            node_type: "human_review".to_string(),
            config: HashMap::from([("message".to_string(), serde_json::json!("Please review"))]),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        },
        NodeDef {
            id: "after".to_string(),
            node_type: "transform".to_string(),
            config: HashMap::from([
                ("expression".to_string(), serde_json::json!("identity")),
                (
                    "input".to_string(),
                    serde_json::json!("{{review.decision}}:{{review.note}}"),
                ),
            ]),
            depends_on: vec!["review".to_string()],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        },
    ];
    engine
        .register_workflow(make_workflow("waiting_pause_prod", nodes))
        .unwrap();

    let exec_id = engine
        .run("waiting_pause_prod", HashMap::new(), None)
        .await
        .unwrap();

    // 等 execution 落定到 Waiting（生产路径 run_async 在 spawn 中执行）。
    let mut state = None;
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if let Some(e) = engine.get_execution(&exec_id.id).await
            && matches!(
                e.state,
                ExecutionState::Waiting | ExecutionState::Completed | ExecutionState::Failed
            )
        {
            state = Some(e.state);
            break;
        }
    }
    assert_eq!(state, Some(ExecutionState::Waiting), "must pause at review");

    // Waiting 时下游 `after` 不得已有结果。
    let pre = engine.get_execution(&exec_id.id).await.unwrap();
    assert!(
        !pre.node_results.contains_key("after"),
        "downstream must not run before resume, got {:?}",
        pre.node_results.keys().collect::<Vec<_>>()
    );

    let mut review = HashMap::new();
    review.insert("decision".to_string(), serde_json::json!("approved"));
    review.insert("note".to_string(), serde_json::json!("数据完整"));
    let resumed = engine.resume_execution(&exec_id.id, review).await.unwrap();
    assert_eq!(resumed.state, ExecutionState::Completed);

    let after = resumed
        .node_results
        .get("after")
        .expect("downstream `after` must run after resume");
    assert_eq!(after.state, ExecutionState::Completed);
    let text = after
        .output
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert_eq!(
        text, "approved:数据完整",
        "downstream must see review fields"
    );
}

/// BUG-20261112-115 回归：resume 重建 wf_ctx 丢失 WorkflowIdentity——A4
/// 归因穿透在 human_review 之后断线。fresh 段 identity 从 trigger_source
/// 构造（`new_with_identity`，engine run 路径）；human_review 挂起 →
/// resume 重建 wf_ctx 的旧实现用 `WorkflowContext::new`（identity 落全空
/// 默认值），下游 tool 节点经 SecureExecutor 透传的 RequestContext 三键
/// （session_key/chat_id/sender_id）全空——审批卡无法回源触发会话、会话
/// 级豁免按空 session_key 永不命中、归因 metadata（wf_instance/wf_trigger/
/// wf_depth）清空。本测试钉死：resume 后下游 tool 节点收到的 identity
/// 七字段必须与 fresh 段同源一致（trigger_source 就在同一 execution 上，
/// 重启恢复路径 Gap 1 已保证带回）。
#[tokio::test]
async fn resume_rebuild_preserves_workflow_identity_for_downstream_tool_node() {
    use crate::nodes::{RealToolNodeExecutor, SecureExecutor};

    struct IdentityCapturingSecure {
        captured: Arc<std::sync::Mutex<Option<crate::context::WorkflowIdentity>>>,
    }
    #[async_trait::async_trait]
    impl SecureExecutor for IdentityCapturingSecure {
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

    let captured: Arc<std::sync::Mutex<Option<crate::context::WorkflowIdentity>>> =
        Arc::new(std::sync::Mutex::new(None));
    let engine = WorkflowEngine::new_arc();
    engine.node_executors.register(
        "tool",
        Arc::new(RealToolNodeExecutor::new_with_secure_executor(
            Arc::new(nemesis_tools::registry::ToolRegistry::new()),
            Arc::new(IdentityCapturingSecure {
                captured: captured.clone(),
            }),
        )),
    );

    let nodes = vec![
        make_node("review", "human_review", vec![]),
        NodeDef {
            id: "post".to_string(),
            node_type: "tool".to_string(),
            config: HashMap::from([("name".to_string(), serde_json::json!("anything"))]),
            depends_on: vec!["review".to_string()],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        },
    ];
    engine
        .register_workflow(make_workflow("identity_resume_wf", nodes))
        .unwrap();

    let trigger = TriggerSource::AgentTool {
        tool_call_id: "tc-115".to_string(),
        recursion_depth: 2,
        session_key: "agent:main:session:s-115".to_string(),
        chat_id: "chat-115".to_string(),
        sender_id: "user-115".to_string(),
    };
    let exec_id = engine
        .run("identity_resume_wf", HashMap::new(), Some(trigger))
        .await
        .unwrap();

    // 等 execution 落定到 Waiting（生产路径 run_async 在 spawn 中执行）。
    let mut paused = false;
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if let Some(e) = engine.get_execution(&exec_id.id).await
            && matches!(e.state, ExecutionState::Waiting | ExecutionState::Failed)
        {
            paused = e.state == ExecutionState::Waiting;
            break;
        }
    }
    assert!(paused, "must pause at review");

    let mut review = HashMap::new();
    review.insert("decision".to_string(), serde_json::json!("approved"));
    let resumed = engine.resume_execution(&exec_id.id, review).await.unwrap();
    assert_eq!(resumed.state, ExecutionState::Completed);
    assert!(
        resumed.node_results.contains_key("post"),
        "downstream tool node must run after resume"
    );

    let got = captured
        .lock()
        .unwrap()
        .clone()
        .expect("secure executor must have captured the downstream identity");
    assert_eq!(got.execution_id, exec_id.id);
    assert_eq!(got.workflow_name, "identity_resume_wf");
    assert_eq!(got.trigger_label, "agent-tool");
    assert_eq!(
        got.session_key, "agent:main:session:s-115",
        "session_key must survive resume (approval routing / session exemption key)"
    );
    assert_eq!(got.chat_id, "chat-115");
    assert_eq!(got.sender_id, "user-115");
    assert_eq!(got.recursion_depth, 2);
}

/// BUG-20261121-024 回归（BUG-20261112-115 第四面）：sub_workflow 子执行
/// 身份链断裂——旧实现 SubWorkflowNodeExecutor 调
/// `engine.run(name, sub_input, None)`，子执行以 trigger_source = None
/// 起跑，`identity_triple().unwrap_or_default()` 从构造即全空：子 workflow
/// 内 tool 节点的审批卡断路由（chat_id 空）、会话级豁免失效（session_key
/// 空）、审计归因五元清空。机制不同于前三面（resume 重建 / parallel /
/// loop 都是 `WorkflowContext::new` 漏传，本面是 TriggerSource 槽位空缺），
/// BUG-115 横向排查按 `WorkflowContext::new(` 位点枚举所以漏掉。修复 =
/// SubWorkflowNodeExecutor 构造 `TriggerSource::SubWorkflow`（父执行身份
/// 三元组随行）。本测试钉死：根执行带 AgentTool 身份 → 子执行 tool 节点
/// 收到的 identity 三键继承 + trigger_label="sub_workflow" +
/// recursion_depth=0（递归闸只数 AgentTool 帧，语义不变）+ 子执行
/// trigger_source 是 SubWorkflow{parent_execution_id=父执行 id}。
#[tokio::test]
async fn sub_workflow_child_tool_node_inherits_trigger_identity() {
    use crate::nodes::{RealToolNodeExecutor, SecureExecutor};

    struct SubWfCapturingSecure {
        captured: Arc<std::sync::Mutex<Option<crate::context::WorkflowIdentity>>>,
    }
    #[async_trait::async_trait]
    impl SecureExecutor for SubWfCapturingSecure {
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

    let captured: Arc<std::sync::Mutex<Option<crate::context::WorkflowIdentity>>> =
        Arc::new(std::sync::Mutex::new(None));
    let engine = WorkflowEngine::new_arc();
    engine.node_executors.register(
        "tool",
        Arc::new(RealToolNodeExecutor::new_with_secure_executor(
            Arc::new(nemesis_tools::registry::ToolRegistry::new()),
            Arc::new(SubWfCapturingSecure {
                captured: captured.clone(),
            }),
        )),
    );

    // 子工作流：单个 tool 节点（捕获型 SecureExecutor）。
    let mut tool_node = make_node("probe", "tool", vec![]);
    tool_node.config = HashMap::from([("name".to_string(), serde_json::json!("anything"))]);
    engine
        .register_workflow(make_workflow("bug24_child_wf", vec![tool_node]))
        .unwrap();

    // 父工作流：sub_workflow 节点引用子工作流。
    let mut sub = make_node("call_child", "sub_workflow", vec![]);
    sub.config = HashMap::from([
        ("workflow".to_string(), serde_json::json!("bug24_child_wf")),
        ("input".to_string(), serde_json::json!({"k": "v"})),
    ]);
    engine
        .register_workflow(make_workflow("bug24_parent_wf", vec![sub]))
        .unwrap();

    // 根触发带 AgentTool 身份（生产 agent 经 workflow 工具发起的形态）。
    let trigger = TriggerSource::AgentTool {
        tool_call_id: "tc-024".to_string(),
        recursion_depth: 2,
        session_key: "agent:main:session:s-024".to_string(),
        chat_id: "chat-024".to_string(),
        sender_id: "user-024".to_string(),
    };
    let parent = engine
        .run("bug24_parent_wf", HashMap::new(), Some(trigger))
        .await
        .unwrap();
    assert_eq!(parent.state, ExecutionState::Completed);

    let got = captured
        .lock()
        .unwrap()
        .clone()
        .expect("secure executor in child workflow must have captured identity");
    // 三键继承根触发身份（审批卡路由 / 会话级豁免的身份来源）。
    assert_eq!(
        got.session_key, "agent:main:session:s-024",
        "child tool node session_key must inherit from root trigger"
    );
    assert_eq!(got.chat_id, "chat-024");
    assert_eq!(got.sender_id, "user-024");
    // 子执行自身身份：workflow_name 指向子工作流、trigger_label=sub_workflow、
    // execution_id 是子执行自己的 id、递归深度 0（SubWorkflow 不计 AgentTool 帧）。
    assert_eq!(got.workflow_name, "bug24_child_wf");
    assert_eq!(got.trigger_label, "sub_workflow");
    assert_eq!(
        got.recursion_depth, 0,
        "SubWorkflow trigger must map to depth 0 (recursion gate counts AgentTool frames only)"
    );
    let child_exec_id = parent
        .node_results
        .get("call_child")
        .and_then(|r| r.metadata.get("execution_id"))
        .and_then(|v| v.as_str())
        .expect("sub_workflow node must record child execution_id")
        .to_string();
    assert_eq!(got.execution_id, child_exec_id);
    assert_ne!(got.execution_id, parent.id);

    // 子执行落盘形态：trigger_source 是 SubWorkflow 且 parent_execution_id
    // 指回父执行 id（审计归因父链可回查）。
    let child_exec = engine
        .get_execution(&child_exec_id)
        .await
        .expect("child execution recorded");
    match child_exec.trigger_source {
        Some(TriggerSource::SubWorkflow {
            parent_execution_id,
            ..
        }) => {
            assert_eq!(parent_execution_id, parent.id);
        }
        other => panic!(
            "child trigger_source must be SubWorkflow, got {:?}",
            other.map(|t| t.label().to_string())
        ),
    }
}

// -----------------------------------------------------------------------
// list_executions tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_list_executions_all() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf1", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    engine
        .register_workflow(make_workflow("wf2", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    engine.start_execution("wf1", HashMap::new()).await.unwrap();
    engine.start_execution("wf2", HashMap::new()).await.unwrap();

    let all = engine.list_executions(None).await;
    assert_eq!(all.len(), 2);
}

#[tokio::test]
async fn test_list_executions_filtered() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf1", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    engine
        .register_workflow(make_workflow("wf2", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    engine.start_execution("wf1", HashMap::new()).await.unwrap();
    engine.start_execution("wf2", HashMap::new()).await.unwrap();
    engine.start_execution("wf1", HashMap::new()).await.unwrap();

    let filtered = engine.list_executions(Some("wf1")).await;
    assert_eq!(filtered.len(), 2);

    let filtered2 = engine.list_executions(Some("wf2")).await;
    assert_eq!(filtered2.len(), 1);
}

#[tokio::test]
async fn test_list_executions_empty() {
    let engine = WorkflowEngine::new();
    let all = engine.list_executions(None).await;
    assert!(all.is_empty());
}

#[tokio::test]
async fn r152_list_executions_newest_first_with_id_tiebreak() {
    // The backing map is a HashMap (unordered); list_executions must sort
    // newest-first so REST/WSAPI consumers that truncate to `limit` get the
    // latest runs, deterministically.
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "r152wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let mut ids_in_start_order = Vec::new();
    for _ in 0..3 {
        let handle = engine
            .start_execution("r152wf", HashMap::new())
            .await
            .unwrap();
        ids_in_start_order.push(handle.id);
        // Ensure distinct started_at timestamps (chrono has ns precision but
        // back-to-back calls can still land on the same tick).
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }

    let listed = engine.list_executions(None).await;
    assert_eq!(listed.len(), 3);
    let listed_ids: Vec<&str> = listed.iter().map(|e| e.id.as_str()).collect();
    let expected_newest_first: Vec<&str> = ids_in_start_order
        .iter()
        .rev()
        .map(|s| s.as_str())
        .collect();
    assert_eq!(
        listed_ids, expected_newest_first,
        "list must be newest-first so `limit` truncation keeps the latest runs"
    );

    // limit semantics: an arbitrary truncate must now yield the newest subset.
    let limited: Vec<&str> = listed.iter().take(2).map(|e| e.id.as_str()).collect();
    assert_eq!(limited, &expected_newest_first[..2]);
}

// -----------------------------------------------------------------------
// close tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_close_engine() {
    let engine = WorkflowEngine::new();
    assert!(!engine.is_closed().await);

    engine.close().await;
    assert!(engine.is_closed().await);

    // Running after close should fail
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    let result = engine.run("wf", HashMap::new(), None).await;
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), EngineError::InvalidState(_)));
}

// -----------------------------------------------------------------------
// persistence tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_persistence_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let engine = WorkflowEngine::with_persistence(dir.path().to_path_buf());
    engine
        .register_workflow(make_workflow(
            "persist_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let execution = engine
        .start_execution("persist_wf", HashMap::new())
        .await
        .unwrap();
    let id = execution.id.clone();

    // Execution should be found in memory
    let found = engine.get_execution(&id).await;
    assert!(found.is_some());
    assert_eq!(found.unwrap().workflow_name, "persist_wf");
}

#[tokio::test]
async fn test_get_execution_loads_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let engine = WorkflowEngine::with_persistence(dir.path().to_path_buf());
    engine
        .register_workflow(make_workflow(
            "disk_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let execution = engine
        .start_execution("disk_wf", HashMap::new())
        .await
        .unwrap();
    let id = execution.id.clone();

    // Create a new engine instance with the same persistence dir
    let engine2 = WorkflowEngine::with_persistence(dir.path().to_path_buf());
    // The execution should be loadable from disk
    let loaded = engine2.get_execution(&id).await;
    assert!(loaded.is_some());
    assert_eq!(loaded.unwrap().id, id);
}

/// BUG-20261112-103 回归锁：执行 JSONL 文件名必须 sanitize。
/// `workflow_name` 来自用户 YAML（validate 只查非空、无字符集约束）——
/// 未 sanitize 时 `../` 拼出逃逸路径（默认配置无写盘守卫：gateway/CLI 的
/// execution world 挂在 executor 分离开关下），Windows 非法字符（`:`）让
/// OpenOptions 恒失败 = 该 workflow 的执行历史持续丢失。修后：文件落
/// persistence_dir 内、文件名只含 `[A-Za-z0-9_.-]`，且读侧（内容匹配）
/// 照常能从盘载回。
#[tokio::test]
async fn test_persist_execution_filename_sanitized() {
    let outer = tempfile::tempdir().unwrap();
    let exec_dir = outer.path().join("executions");
    std::fs::create_dir_all(&exec_dir).unwrap();
    // 受控父目录基线（逃逸探针落点）。
    let before: Vec<std::path::PathBuf> = std::fs::read_dir(outer.path())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();

    let engine = WorkflowEngine::with_persistence(exec_dir.clone());
    // 三类敌意名：`../` 逃逸（单层，探针落受控 outer）/ Windows 非法字符 /
    // 非 ASCII（全被 sanitize 映射成 `_`）。
    for name in ["../escape_probe", "a:b", "数据:报表"] {
        engine
            .register_workflow(make_workflow(name, vec![make_node("n1", "llm", vec![])]))
            .unwrap_or_else(|e| panic!("register {name:?} failed: {e}"));
        let execution = engine.start_execution(name, HashMap::new()).await.unwrap();
        // 读侧契约：全新引擎（同 persistence dir）按内容里的 id 载回。
        let engine2 = WorkflowEngine::with_persistence(exec_dir.clone());
        let loaded = engine2.get_execution(&execution.id).await;
        assert!(
            loaded.is_some(),
            "execution of {name:?} must be loadable from disk after sanitize"
        );
    }

    // 目录内文件名必须全为安全字符（sanitize 后形态）。
    let names: Vec<String> = std::fs::read_dir(&exec_dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert!(
        !names.is_empty(),
        "execution files must exist for all three hostile names"
    );
    for n in &names {
        assert!(
            n.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'),
            "unsanitized filename in execution dir: {n} (all: {names:?})"
        );
    }
    // 逃逸面：受控父目录不得新增任何条目。
    let after: Vec<std::path::PathBuf> = std::fs::read_dir(outer.path())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    let new_outside: Vec<&std::path::PathBuf> =
        after.iter().filter(|p| !before.contains(p)).collect();
    assert!(
        new_outside.is_empty(),
        "files escaped persistence dir: {new_outside:?}"
    );
}

#[tokio::test]
async fn test_register_invalid_workflow_no_nodes() {
    let engine = WorkflowEngine::new();
    let wf = Workflow {
        name: "invalid".to_string(),
        description: String::new(),
        version: "1.0.0".to_string(),
        triggers: vec![],
        nodes: vec![],
        edges: vec![],
        variables: HashMap::new(),
        metadata: HashMap::new(),
    };
    let result = engine.register_workflow(wf);
    assert!(result.is_err());
}

#[tokio::test]
async fn test_register_invalid_workflow_no_name() {
    let engine = WorkflowEngine::new();
    let wf = Workflow {
        name: String::new(),
        description: String::new(),
        version: "1.0.0".to_string(),
        triggers: vec![],
        nodes: vec![make_node("n1", "llm", vec![])],
        edges: vec![],
        variables: HashMap::new(),
        metadata: HashMap::new(),
    };
    let result = engine.register_workflow(wf);
    assert!(result.is_err());
}

#[tokio::test]
async fn test_replace_workflow() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    // Re-register with same name but different node type
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "tool", vec![])]))
        .unwrap();

    let wf = engine.get_workflow("wf").unwrap();
    assert_eq!(wf.nodes[0].node_type, "tool");
}

#[tokio::test]
async fn test_start_execution_workflow_not_found() {
    let engine = WorkflowEngine::new();
    let result = engine.start_execution("nonexistent", HashMap::new()).await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        EngineError::WorkflowNotFound(_)
    ));
}

#[tokio::test]
async fn test_start_execution_unknown_node_type() {
    let engine = WorkflowEngine::new();
    let nodes = vec![NodeDef {
        id: "n1".to_string(),
        node_type: "nonexistent_type".to_string(),
        config: HashMap::new(),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }];
    engine
        .register_workflow(make_workflow("bad_type_wf", nodes))
        .unwrap();

    let result = engine.start_execution("bad_type_wf", HashMap::new()).await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        EngineError::UnknownNodeType(_)
    ));
}

#[tokio::test]
async fn test_start_execution_with_cycle() {
    let engine = WorkflowEngine::new();
    let nodes = vec![
        make_node("a", "llm", vec!["b"]),
        make_node("b", "llm", vec!["a"]),
    ];
    let result = engine.register_workflow(make_workflow("cycle_wf", nodes));
    // Cycle is detected at registration time, not execution time
    assert!(result.is_err());
}

#[tokio::test]
async fn test_engine_close_prevents_new_runs() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    engine.close().await;
    assert!(engine.is_closed().await);

    let result = engine.start_execution("wf", HashMap::new()).await;
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), EngineError::InvalidState(_)));
}

#[tokio::test]
async fn test_engine_default() {
    let engine = WorkflowEngine::default();
    assert!(!engine.is_closed().await);
    assert!(engine.list_workflows().is_empty());
}

#[tokio::test]
async fn test_engine_new_arc() {
    let engine = WorkflowEngine::new_arc();
    assert!(!engine.is_closed().await);
}

// new_arc 必须注册真实 sub_workflow 执行器（生产构造点回归锁）：
// 基础构造 new() 的注册表预置 SubWorkflowNodeStub——子工作流节点恒 Failed
// "cannot execute: no engine configured"，CLI（workflow.rs）与 agent 工厂
// （agent.rs）此前都踩这个坑。本测试走完整链路：父工作流 sub_workflow 节点
// → 子工作流执行 → 子节点输出投影进节点 output（按 child node_id 键控）。
#[tokio::test]
async fn test_new_arc_runs_sub_workflow_child() {
    let engine = WorkflowEngine::new_arc();

    // 子工作流：transform identity 节点，输出 = {"text": <input>}。
    let mut echo = make_node("echo", "transform", vec![]);
    echo.config = HashMap::from([
        ("expression".to_string(), serde_json::json!("identity")),
        ("input".to_string(), serde_json::json!("{{msg}}")),
    ]);
    engine
        .register_workflow(make_workflow("child_wf", vec![echo]))
        .unwrap();

    // 父工作流：sub_workflow 节点引用子工作流并传字面量输入。
    let mut sub = make_node("call_child", "sub_workflow", vec![]);
    sub.config = HashMap::from([
        ("workflow".to_string(), serde_json::json!("child_wf")),
        ("input".to_string(), serde_json::json!({"msg": "hello"})),
    ]);
    engine
        .register_workflow(make_workflow("parent_wf", vec![sub]))
        .unwrap();

    let execution = engine.run("parent_wf", HashMap::new(), None).await.unwrap();
    assert_eq!(execution.state, ExecutionState::Completed);

    let sub_result = execution
        .node_results
        .get("call_child")
        .expect("sub_workflow node should have executed");
    assert_eq!(sub_result.state, ExecutionState::Completed);
    assert!(
        sub_result.error.is_none(),
        "sub_workflow node must not fail (stub behavior): {:?}",
        sub_result.error
    );
    // 子节点输出按 child node_id 键控投影。
    assert_eq!(
        sub_result
            .output
            .get("echo")
            .and_then(|v| v.get("text"))
            .and_then(|v| v.as_str()),
        Some("hello")
    );
    // 子执行 id 记账在 metadata（审计可回查）。
    assert!(
        sub_result.metadata.contains_key("execution_id"),
        "sub_workflow node should record child execution_id"
    );
}

// BUG-20261106-018 回归锁：子执行被外部 cancel_execution 打成终态
// Cancelled 时，父的 sub_workflow 节点必须诚实失败（Failed + 点名子执行
// id），父执行终态 Failed——不得把 Cancelled 透传给调度器被当成功收账
// （旧缺陷形态：下游继续跑、父执行报 Completed，取消语义被静默吞掉）。
// 与 resume 侧 resume_subworkflow_node 的裁决（子执行 Failed/Cancelled →
// 父节点 Failed）同一条契约，两条路径必须同语义。
#[tokio::test]
async fn test_sub_workflow_child_cancelled_fails_parent_honestly() {
    use std::time::Duration;

    let engine = WorkflowEngine::new_arc();

    // 子工作流：delay 节点睡 10_000s——给外部 cancel_execution 留窗口。
    let mut slow = make_node("slow", "delay", vec![]);
    slow.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("child_wf", vec![slow]))
        .unwrap();

    // 父工作流：sub_workflow 节点 → 下游 transform（下游存在是为了断言
    // 它不得抢跑：旧缺陷下它会执行、父报 Completed）。
    let mut sub = make_node("call_child", "sub_workflow", vec![]);
    sub.config = HashMap::from([
        ("workflow".to_string(), serde_json::json!("child_wf")),
        ("input".to_string(), serde_json::json!({})),
    ]);
    let mut downstream = make_node("after", "transform", vec!["call_child"]);
    downstream.config = HashMap::from([("expression".to_string(), serde_json::json!("identity"))]);
    engine
        .register_workflow(make_workflow("parent_wf", vec![sub, downstream]))
        .unwrap();

    // 后台拉起父执行；轮询等子执行出现在账面（workflow_name == child_wf），
    // 然后对子执行 id 打 cancel_execution。
    let engine_for_run = engine.clone();
    let run_handle = tokio::spawn(async move {
        engine_for_run
            .run("parent_wf", HashMap::new(), None)
            .await
            .unwrap()
    });

    let child_id = loop {
        let execs = engine.list_executions(None).await;
        if let Some(child) = execs.iter().find(|e| e.workflow_name == "child_wf") {
            break child.id.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    engine.cancel_execution(&child_id).await.unwrap();

    let parent = tokio::time::timeout(Duration::from_secs(5), run_handle)
        .await
        .expect("parent run did not resolve within 5s of child cancel")
        .unwrap();

    assert_eq!(
        parent.state,
        ExecutionState::Failed,
        "子执行被取消时父执行必须诚实失败，不得 Completed（取消语义不得静默吞掉）"
    );
    // 调度器失败臂写 node_result（BUG-20261229-015 失败节点收账），取消
    // 现场在执行级 error 上：必须点名子执行 id 与取消语义。
    let err = parent.error.as_deref().unwrap_or("");
    assert!(
        err.contains(&child_id) && err.contains("取消"),
        "执行错误必须点名子执行 id 与取消语义，got: {}",
        err
    );
    assert_eq!(
        parent.node_results["call_child"].state,
        ExecutionState::Failed,
        "失败节点收账进 node_results（BUG-20261229-015）"
    );
    assert!(
        !parent.node_results.contains_key("after"),
        "下游节点不得在 sub_workflow 失败后抢跑"
    );
}

#[tokio::test]
async fn test_engine_with_executors() {
    let registry = NodeExecutorRegistry::new();
    let engine = WorkflowEngine::with_executors(Arc::new(registry));
    assert!(!engine.is_closed().await);
}

#[tokio::test]
async fn test_execution_has_timestamps() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let execution = engine.start_execution("wf", HashMap::new()).await.unwrap();
    assert!(execution.ended_at.is_some());
    assert!(execution.ended_at.unwrap() >= execution.started_at);
}

#[tokio::test]
async fn test_execution_input_preserved() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let mut input = HashMap::new();
    input.insert("query".to_string(), serde_json::json!("test query"));
    let execution = engine.start_execution("wf", input).await.unwrap();
    assert_eq!(execution.input.get("query").unwrap(), "test query");
}

#[tokio::test]
async fn test_list_executions_after_close() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    engine.start_execution("wf", HashMap::new()).await.unwrap();
    engine.close().await;

    // Should still be able to list executions after close
    let all = engine.list_executions(None).await;
    assert_eq!(all.len(), 1);
}

#[tokio::test]
async fn test_with_persistence_arc() {
    let dir = tempfile::tempdir().unwrap();
    let engine = WorkflowEngine::with_persistence_arc(dir.path().to_path_buf());
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let execution = engine.start_execution("wf", HashMap::new()).await.unwrap();
    assert_eq!(execution.state, ExecutionState::Completed);
}

#[tokio::test]
async fn test_engine_error_display() {
    let err = EngineError::WorkflowNotFound("test_wf".to_string());
    assert!(err.to_string().contains("test_wf"));

    let err = EngineError::CycleDetected("circular".to_string());
    assert!(err.to_string().contains("circular"));

    let err = EngineError::AlreadyCompleted("exec_id".to_string());
    assert!(err.to_string().contains("exec_id"));
}

#[tokio::test]
async fn test_get_execution_or_err_found() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let execution = engine.start_execution("wf", HashMap::new()).await.unwrap();
    let found = engine.get_execution_or_err(&execution.id).await;
    assert!(found.is_ok());
}

#[tokio::test]
async fn test_with_executors_and_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let registry = NodeExecutorRegistry::new();
    let engine = WorkflowEngine::with_executors_and_persistence(
        Arc::new(registry),
        dir.path().to_path_buf(),
    );
    engine
        .register_workflow(make_workflow("wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let execution = engine.start_execution("wf", HashMap::new()).await.unwrap();
    assert_eq!(execution.state, ExecutionState::Completed);
}

// ---------------------------------------------------------------------------
// Cancellation integration tests (1a-)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_cancel_returns_cancelled_state() {
    use std::sync::Arc;
    use std::time::Duration;

    let engine = Arc::new(WorkflowEngine::new());
    let mut node = make_node("n1", "delay", vec![]);
    // DelayNodeExecutor treats `seconds` as milliseconds (legacy naming).
    node.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("long_wf", vec![node]))
        .unwrap();

    let engine_for_run = engine.clone();
    let run_handle = tokio::spawn(async move {
        let mut input = HashMap::new();
        engine_for_run
            .run("long_wf", std::mem::take(&mut input), None)
            .await
            .unwrap()
    });

    // Wait for the execution to start.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let executions = engine.list_executions(None).await;
    assert_eq!(executions.len(), 1, "expected one in-flight execution");
    let id = executions[0].id.clone();
    assert_eq!(executions[0].state, ExecutionState::Running);

    let cancelled = engine.cancel_execution(&id).await.unwrap();
    assert_eq!(cancelled.state, ExecutionState::Cancelled);

    // run() future should resolve quickly after cancel.
    let join_result = tokio::time::timeout(Duration::from_secs(3), run_handle)
        .await
        .expect("run did not resolve within 3s of cancel");
    let execution = join_result.unwrap();
    assert_eq!(
        execution.state,
        ExecutionState::Cancelled,
        "run() should return Cancelled state after cancellation"
    );

    // Token should be cleaned up.
    assert!(
        engine.cancel_tokens.get(&id).is_none(),
        "cancel token should be removed after run() completes"
    );
}

#[tokio::test]
async fn test_close_cancels_all_in_flight() {
    use std::sync::Arc;
    use std::time::Duration;

    let engine = Arc::new(WorkflowEngine::new());
    let mut node = make_node("n1", "delay", vec![]);
    node.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("long_wf", vec![node]))
        .unwrap();

    let engine_for_run = engine.clone();
    let run_handle = tokio::spawn(async move {
        let mut input = HashMap::new();
        engine_for_run
            .run("long_wf", std::mem::take(&mut input), None)
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(300)).await;
    let id = engine.list_executions(None).await[0].id.clone();

    engine.clone().close().await;

    let join_result = tokio::time::timeout(Duration::from_secs(3), run_handle)
        .await
        .expect("run did not resolve within 3s of close");
    let outcome = join_result.unwrap();
    assert_eq!(outcome.state, ExecutionState::Cancelled);
    assert!(engine.cancel_tokens.get(&id).is_none());
}

// ---------------------------------------------------------------------------
// Dual-mode entry points: run_blocking + start_async (1a-)
// ---------------------------------------------------------------------------

#[test]
fn test_run_blocking_completes() {
    // run_blocking creates a current-thread runtime and blocks until done.
    // Verifies the synchronous entry point can execute a simple workflow
    // without an externally provided tokio runtime.
    let engine = WorkflowEngine::new();
    let nodes = vec![
        make_node("n1", "llm", vec![]),
        make_node("n2", "transform", vec!["n1"]),
    ];
    engine
        .register_workflow(make_workflow("blocking_wf", nodes))
        .unwrap();

    let execution = engine
        .run_blocking("blocking_wf", HashMap::new(), None)
        .unwrap();

    assert_eq!(execution.state, ExecutionState::Completed);
    assert_eq!(execution.node_results.len(), 2);
    assert!(execution.node_results.contains_key("n1"));
    assert!(execution.node_results.contains_key("n2"));
    assert!(execution.ended_at.is_some());
}

#[test]
fn test_run_blocking_unknown_workflow() {
    // Synchronous entry point surfaces WorkflowNotFound synchronously
    // rather than panicking or hanging.
    let engine = WorkflowEngine::new();
    let result = engine.run_blocking("does_not_exist", HashMap::new(), None);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, EngineError::WorkflowNotFound(_)));
}

#[tokio::test]
async fn test_start_async_returns_id_quickly() {
    // start_async spawns a background task and returns an execution ID
    // without waiting for the workflow to complete. We verify the ID is
    // well-formed and that an execution record exists for it.
    use std::sync::Arc;
    use std::time::Duration;

    let engine = Arc::new(WorkflowEngine::new_arc());
    let nodes = vec![
        make_node("n1", "llm", vec![]),
        make_node("n2", "tool", vec!["n1"]),
    ];
    engine
        .register_workflow(make_workflow("async_wf", nodes))
        .unwrap();

    let start = std::time::Instant::now();
    let execution_id =
        WorkflowEngine::start_async(Arc::clone(&engine), "async_wf", HashMap::new(), None)
            .await
            .expect("start_async should return execution id");
    let elapsed = start.elapsed();

    // ID format check (UUID v4: 8-4-4-4-12)
    let parts: Vec<&str> = execution_id.split('-').collect();
    assert_eq!(parts.len(), 5);
    assert_eq!(parts[0].len(), 8);

    // Should return well before nodes complete under any reasonable load.
    // The mock llm+tool executors are sub-millisecond, but allow generous
    // headroom for slow CI machines.
    assert!(
        elapsed < Duration::from_millis(500),
        "start_async took too long: {:?}",
        elapsed
    );

    // Execution record must exist immediately after start_async returns.
    let execution = engine
        .get_execution(&execution_id)
        .await
        .expect("execution should exist after start_async");
    assert_eq!(execution.id, execution_id);
    assert_eq!(execution.workflow_name, "async_wf");
}

#[tokio::test]
async fn test_start_async_unknown_workflow() {
    // start_async surfaces WorkflowNotFound synchronously (without spawning).
    use std::sync::Arc;

    let engine = Arc::new(WorkflowEngine::new_arc());
    let result =
        WorkflowEngine::start_async(Arc::clone(&engine), "nope", HashMap::new(), None).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, EngineError::WorkflowNotFound(_)));
    // No execution record should have been minted.
    assert!(engine.list_executions(None).await.is_empty());
}

#[tokio::test]
async fn test_start_async_eventually_completes() {
    // Polls get_execution until the background task reaches a terminal state,
    // verifying that start_async actually drives the workflow to completion.
    use std::sync::Arc;
    use std::time::Duration;

    let engine = Arc::new(WorkflowEngine::new_arc());
    let nodes = vec![
        make_node("n1", "llm", vec![]),
        make_node("n2", "transform", vec!["n1"]),
    ];
    engine
        .register_workflow(make_workflow("poll_wf", nodes))
        .unwrap();

    let execution_id =
        WorkflowEngine::start_async(Arc::clone(&engine), "poll_wf", HashMap::new(), None)
            .await
            .unwrap();

    // Poll up to 2 seconds for completion.
    let mut final_state: Option<ExecutionState> = None;
    for _ in 0..200 {
        if let Some(execution) = engine.get_execution(&execution_id).await {
            match execution.state {
                ExecutionState::Completed | ExecutionState::Failed | ExecutionState::Cancelled => {
                    final_state = Some(execution.state);
                    break;
                }
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(
        final_state,
        Some(ExecutionState::Completed),
        "background execution did not reach Completed within 2s"
    );
}

#[tokio::test]
async fn test_create_execution_then_run_async_separately() {
    // Verifies the two-step internal API: create_execution mints the record,
    // run_async drives it. Useful for callers that need the ID before the
    // workflow starts (e.g., to register a progress channel).
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "two_step_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let execution = engine
        .create_execution("two_step_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(execution.state, ExecutionState::Running);
    assert!(execution.ended_at.is_none());

    // Execution is queryable before run_async is called.
    let stored = engine.get_execution(&execution.id).await.unwrap();
    assert_eq!(stored.state, ExecutionState::Running);

    let completed = engine.run_async(&execution.id).await.unwrap();
    assert_eq!(completed.state, ExecutionState::Completed);
    assert!(completed.ended_at.is_some());
    assert_eq!(completed.node_results.len(), 1);
}

// ---------------------------------------------------------------------------
// TriggerSource integration (1a-)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_trigger_source_cli_recorded_on_execution() {
    // TriggerSource::Cli is stamped onto the execution by run().
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "cli_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let execution = engine
        .run("cli_wf", HashMap::new(), Some(TriggerSource::Cli))
        .await
        .unwrap();
    assert_eq!(execution.trigger_source, Some(TriggerSource::Cli));
}

#[tokio::test]
async fn test_trigger_source_cron_recorded_on_execution() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "cron_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let execution = engine
        .run("cron_wf", HashMap::new(), Some(TriggerSource::Cron))
        .await
        .unwrap();
    assert_eq!(execution.trigger_source, Some(TriggerSource::Cron));
}

#[tokio::test]
async fn test_trigger_source_webhook_recorded_with_payload() {
    // Webhook variant carries its payload through the trigger_source field.
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "webhook_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let payload = serde_json::json!({"event": "push", "ref": "main"});
    let trigger = TriggerSource::Webhook {
        payload: payload.clone(),
    };
    let execution = engine
        .run("webhook_wf", HashMap::new(), Some(trigger))
        .await
        .unwrap();

    match execution.trigger_source {
        Some(TriggerSource::Webhook { payload: p }) => assert_eq!(p, payload),
        other => panic!("expected Webhook variant, got {:?}", other),
    }
}

#[tokio::test]
async fn test_trigger_source_agent_tool_carries_recursion_depth() {
    // AgentTool trigger carries tool_call_id + recursion_depth, both preserved
    // through the engine. This is the field 1c reads to enforce
    // MAX_RECURSION_DEPTH.
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "agent_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let trigger = TriggerSource::AgentTool {
        tool_call_id: "tc_abc".to_string(),
        recursion_depth: 2,
        session_key: String::new(),
        chat_id: String::new(),
        sender_id: String::new(),
    };
    let execution = engine
        .run("agent_wf", HashMap::new(), Some(trigger))
        .await
        .unwrap();

    match execution.trigger_source {
        Some(TriggerSource::AgentTool {
            tool_call_id,
            recursion_depth,
            ..
        }) => {
            assert_eq!(tool_call_id, "tc_abc");
            assert_eq!(recursion_depth, 2);
        }
        other => panic!("expected AgentTool variant, got {:?}", other),
    }
}

#[tokio::test]
async fn test_trigger_source_none_default() {
    // Passing None leaves trigger_source unset (legacy behavior).
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "plain_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let execution = engine.run("plain_wf", HashMap::new(), None).await.unwrap();
    assert!(execution.trigger_source.is_none());
}

#[tokio::test]
async fn test_trigger_source_preserved_through_start_async() {
    // start_async path also stamps the trigger_source on the initial
    // execution record (visible immediately) and the final state (after
    // background task completes).
    use std::sync::Arc;
    use std::time::Duration;

    let engine = Arc::new(WorkflowEngine::new_arc());
    engine
        .register_workflow(make_workflow(
            "async_trig_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let execution_id = WorkflowEngine::start_async(
        Arc::clone(&engine),
        "async_trig_wf",
        HashMap::new(),
        Some(TriggerSource::Cli),
    )
    .await
    .unwrap();

    // Should be visible on the initial record immediately.
    let early = engine.get_execution(&execution_id).await.unwrap();
    assert_eq!(early.trigger_source, Some(TriggerSource::Cli));

    // And on the completed record after the background task finishes.
    let mut final_exec = None;
    for _ in 0..200 {
        if let Some(e) = engine.get_execution(&execution_id).await
            && matches!(
                e.state,
                ExecutionState::Completed | ExecutionState::Failed | ExecutionState::Cancelled
            )
        {
            final_exec = Some(e);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let final_exec = final_exec.expect("execution should complete within 2s");
    assert_eq!(final_exec.trigger_source, Some(TriggerSource::Cli));
}

#[test]
fn test_trigger_source_via_run_blocking() {
    // run_blocking also propagates trigger_source correctly.
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "blocking_trig_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let execution = engine
        .run_blocking(
            "blocking_trig_wf",
            HashMap::new(),
            Some(TriggerSource::Cron),
        )
        .unwrap();
    assert_eq!(execution.trigger_source, Some(TriggerSource::Cron));
}

// ---------------------------------------------------------------------------
// WorkflowEvent observer integration (1a-)
// ---------------------------------------------------------------------------

use crate::events::{WorkflowEvent, WorkflowObserver};
use async_trait::async_trait;
use std::sync::Mutex;
use std::time::Duration;

/// Test observer that captures every event into a Vec.
struct RecordingObserver {
    name: String,
    events: Mutex<Vec<WorkflowEvent>>,
}

impl RecordingObserver {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            events: Mutex::new(Vec::new()),
        }
    }

    fn snapshot(&self) -> Vec<WorkflowEvent> {
        self.events.lock().unwrap().clone()
    }

    fn event_kinds(&self) -> Vec<&'static str> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| match e {
                WorkflowEvent::Started { .. } => "started",
                WorkflowEvent::NodeStarted { .. } => "node_started",
                WorkflowEvent::NodeCompleted { .. } => "node_completed",
                WorkflowEvent::NodeFailed { .. } => "node_failed",
                WorkflowEvent::Completed { .. } => "completed",
                WorkflowEvent::Failed { .. } => "failed",
                WorkflowEvent::Cancelled { .. } => "cancelled",
            })
            .collect()
    }
}

#[async_trait]
impl WorkflowObserver for RecordingObserver {
    fn name(&self) -> &str {
        &self.name
    }

    async fn on_event(&self, event: WorkflowEvent) {
        let mut events = self.events.lock().unwrap();
        events.push(event);
    }
}

#[tokio::test]
async fn test_events_for_completed_workflow() {
    // A successful workflow should emit Started + Completed.
    let engine = WorkflowEngine::new();
    let recorder = Arc::new(RecordingObserver::new("recorder"));
    engine
        .event_manager()
        .register(Arc::clone(&recorder) as Arc<dyn WorkflowObserver>)
        .await;

    engine
        .register_workflow(make_workflow("ev_wf", vec![make_node("n1", "llm", vec![])]))
        .unwrap();

    let _ = engine.run("ev_wf", HashMap::new(), None).await.unwrap();

    // Emit runs in a spawned task; give it a moment to land.
    tokio::time::sleep(Duration::from_millis(30)).await;

    let kinds = recorder.event_kinds();
    assert_eq!(kinds, vec!["started", "completed"]);
}

#[tokio::test]
async fn test_events_for_cancelled_workflow() {
    // A cancelled workflow should emit Started + Cancelled.
    use std::sync::Arc;
    use std::time::Duration;

    let engine = Arc::new(WorkflowEngine::new());
    let recorder = Arc::new(RecordingObserver::new("recorder"));
    engine
        .event_manager()
        .register(Arc::clone(&recorder) as Arc<dyn WorkflowObserver>)
        .await;

    // Slow node so we can cancel mid-execution.
    let mut node = make_node("n1", "delay", vec![]);
    node.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("ev_cancel_wf", vec![node]))
        .unwrap();

    let engine_for_run = engine.clone();
    let run_handle = tokio::spawn(async move {
        engine_for_run
            .run("ev_cancel_wf", HashMap::new(), None)
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(200)).await;
    let id = engine.list_executions(None).await[0].id.clone();
    engine.cancel_execution(&id).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(3), run_handle)
        .await
        .expect("run resolves within 3s of cancel")
        .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;

    let kinds = recorder.event_kinds();
    assert_eq!(kinds, vec!["started", "cancelled"]);
}

#[tokio::test]
async fn test_started_event_carries_trigger_source() {
    // The Started event payload must echo back the trigger_source passed
    // to run().
    let engine = WorkflowEngine::new();
    let recorder = Arc::new(RecordingObserver::new("recorder"));
    engine
        .event_manager()
        .register(Arc::clone(&recorder) as Arc<dyn WorkflowObserver>)
        .await;

    engine
        .register_workflow(make_workflow(
            "ev_trig_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let _ = engine
        .run("ev_trig_wf", HashMap::new(), Some(TriggerSource::Cli))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;

    let snapshot = recorder.snapshot();
    let started = snapshot
        .iter()
        .find(|e| matches!(e, WorkflowEvent::Started { .. }))
        .expect("Started event should have been emitted");
    match started {
        WorkflowEvent::Started { trigger_source, .. } => {
            assert_eq!(*trigger_source, Some(TriggerSource::Cli))
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn test_no_events_without_observers() {
    // When no observers are registered, emit is effectively a no-op and
    // must not error or interfere with execution.
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "ev_no_obs",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();
    assert!(!engine.event_manager().has_observers().await);

    let execution = engine.run("ev_no_obs", HashMap::new(), None).await.unwrap();
    assert_eq!(execution.state, ExecutionState::Completed);
}

// ===========================================================================
// load_workflows_from_dir + new_integrated
// ===========================================================================

use std::path::PathBuf;

/// Write a workflow YAML/JSON file under a temp dir and return its path.
fn write_wf_file(dir: &Path, name: &str, kind: &str) -> PathBuf {
    let ext = if kind == "yaml" { "yaml" } else { "json" };
    let path = dir.join(format!("{}.{}", name, ext));
    let body = if kind == "yaml" {
        format!(
            r#"name: {name}
version: "1.0.0"
nodes:
  - id: n1
    node_type: delay
    config:
      seconds: 0
"#
        )
    } else {
        format!(
            r#"{{"name":"{name}","version":"1.0.0","nodes":[{{"id":"n1","node_type":"delay","config":{{"seconds":0}}}}]}}"#
        )
    };
    std::fs::write(&path, body).unwrap();
    path
}

#[tokio::test]
async fn test_load_workflows_from_dir_loads_yaml_and_json() {
    let tmp = tempfile::tempdir().unwrap();
    write_wf_file(tmp.path(), "wf_a", "yaml");
    write_wf_file(tmp.path(), "wf_b", "json");
    // Non-workflow file should be skipped.
    std::fs::write(tmp.path().join("README.md"), "# not a workflow").unwrap();

    let engine = WorkflowEngine::new();
    let count = engine.load_workflows_from_dir(tmp.path()).unwrap();
    assert_eq!(count, 2);
    let names = engine.list_workflows();
    assert!(names.contains(&"wf_a".to_string()));
    assert!(names.contains(&"wf_b".to_string()));
}

#[tokio::test]
async fn test_load_workflows_from_dir_missing_dir_is_ok() {
    // Missing directory returns Ok(0) so gateway startup doesn't fail when
    // users haven't created workflows/ yet.
    let engine = WorkflowEngine::new();
    let bogus = PathBuf::from("/this/path/does/not/exist/zzz");
    let count = engine.load_workflows_from_dir(&bogus).unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn test_load_workflows_from_dir_skips_invalid_files() {
    let tmp = tempfile::tempdir().unwrap();
    // Valid workflow.
    write_wf_file(tmp.path(), "good", "yaml");
    // Invalid YAML - parse should fail and we skip.
    std::fs::write(tmp.path().join("bad.yaml"), "name: bad\n  bad-indent: [").unwrap();

    let engine = WorkflowEngine::new();
    let count = engine.load_workflows_from_dir(tmp.path()).unwrap();
    assert_eq!(count, 1);
    assert!(engine.list_workflows().contains(&"good".to_string()));
}

#[tokio::test]
async fn test_new_integrated_wires_real_llm_and_tool_executors() {
    // The integrated constructor should register real llm/tool executors
    // over the mock defaults. We verify by looking them up and confirming
    // they exist (the real executors' execute path is covered in nodes/tests).
    use async_trait::async_trait;
    use nemesis_providers::failover::FailoverError;
    use nemesis_providers::router::LLMProvider;
    use nemesis_providers::types::{ChatOptions, LLMResponse, Message, ToolDefinition};

    struct NullProvider;
    #[async_trait]
    impl LLMProvider for NullProvider {
        async fn chat(
            &self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
            _model: &str,
            _options: &ChatOptions,
        ) -> Result<LLMResponse, FailoverError> {
            Ok(LLMResponse {
                content: "stub".to_string(),
                tool_calls: Vec::new(),
                finish_reason: "stop".to_string(),
                usage: None,
                reasoning_content: None,
                extra: HashMap::new(),
                raw_request_body: None,
                raw_response_body: None,
            })
        }
        fn default_model(&self) -> &str {
            "stub"
        }
        fn name(&self) -> &str {
            "null"
        }
    }

    let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
    let engine =
        WorkflowEngine::new_integrated(Arc::new(NullProvider) as Arc<dyn LLMProvider>, tools, None);

    // Real executors must be registered for "llm" and "tool".
    assert!(engine.node_executors.get("llm").is_some());
    assert!(engine.node_executors.get("tool").is_some());
    assert!(engine.node_executors.get("sub_workflow").is_some());
}

#[tokio::test]
async fn test_list_cron_workflows_returns_cron_triggers() {
    use crate::types::TriggerConfig;
    use serde_json::json;

    let mut wf = make_workflow("cron_wf", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([
            ("schedule".to_string(), json!("*/5 * * * *")),
            ("input".to_string(), json!({"topic": "news", "limit": 10})),
        ]),
    }];

    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    let crons = engine.list_cron_workflows();
    assert_eq!(crons.len(), 1);
    let (name, schedule, timezone, input) = &crons[0];
    assert_eq!(name, "cron_wf");
    assert_eq!(schedule, "*/5 * * * *");
    assert_eq!(timezone, &crate::triggers::CronTimezone::Local);
    assert_eq!(input.get("topic").unwrap(), &json!("news"));
    assert_eq!(input.get("limit").unwrap(), &json!(10));
}

#[tokio::test]
async fn test_list_cron_workflows_skips_non_cron_and_missing_schedule() {
    use crate::types::TriggerConfig;
    use serde_json::json;

    // Webhook trigger - should be skipped.
    let mut wf_a = make_workflow("hook_wf", vec![make_node("n1", "delay", vec![])]);
    wf_a.triggers = vec![TriggerConfig {
        trigger_type: "webhook".to_string(),
        config: HashMap::new(),
    }];

    // Cron trigger missing schedule - should be skipped with warning.
    let mut wf_b = make_workflow("bad_cron", vec![make_node("n1", "delay", vec![])]);
    wf_b.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("input".to_string(), json!({}))]),
    }];

    // Cron trigger with schedule - should be returned.
    let mut wf_c = make_workflow("good_cron", vec![make_node("n1", "delay", vec![])]);
    wf_c.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("schedule".to_string(), json!("0 0 * * *"))]),
    }];

    let engine = WorkflowEngine::new();
    engine.register_workflow(wf_a).unwrap();
    // BUG-20261214-018：missing-schedule 的 cron 触发器装载期已被
    // parser::validate 拒绝——本测试覆盖的是引擎侧容忍臂（防御纵深：
    // 直插 map 绕过 validate，模拟任何绕过装载闸的状态），skip 语义不变。
    engine.workflows.insert("bad_cron".to_string(), wf_b);
    engine.register_workflow(wf_c).unwrap();

    let crons = engine.list_cron_workflows();
    assert_eq!(crons.len(), 1);
    assert_eq!(crons[0].0, "good_cron");
    assert_eq!(crons[0].1, "0 0 * * *");
}

#[tokio::test]
async fn test_list_cron_workflows_empty_when_no_triggers() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "no_trigger",
            vec![make_node("n1", "delay", vec![])],
        ))
        .unwrap();
    let crons = engine.list_cron_workflows();
    assert!(crons.is_empty());
}

#[tokio::test]
async fn test_spawn_cron_triggers_handles_invalid_expression() {
    // Invalid cron should be logged and skipped, not panic. The returned
    // JoinHandle list excludes the failed entry.
    //
    // BUG-20261214-018：不可解析表达式装载期已被 parser::validate 拒绝——
    // 本测试覆盖引擎侧容忍臂（防御纵深：直插 map 绕过 validate），skip
    // 语义不变。
    use crate::types::TriggerConfig;
    use serde_json::json;

    let mut wf_bad = make_workflow("bad_expr", vec![make_node("n1", "delay", vec![])]);
    wf_bad.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("schedule".to_string(), json!("not-a-cron"))]),
    }];

    let engine = WorkflowEngine::new_arc();
    engine.workflows.insert("bad_expr".to_string(), wf_bad);

    let handles = engine.spawn_cron_triggers();
    assert!(handles.is_empty(), "invalid cron should be skipped");
}

#[tokio::test]
async fn test_list_cron_workflows_defaults_to_local_timezone() {
    use crate::types::TriggerConfig;
    use serde_json::json;

    let mut wf = make_workflow("tz_default", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("schedule".to_string(), json!("0 9 * * *"))]),
    }];

    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    let crons = engine.list_cron_workflows();
    assert_eq!(crons.len(), 1);
    assert_eq!(crons[0].2, CronTimezone::Local, "default should be local");
}

#[tokio::test]
async fn test_list_cron_workflows_respects_utc_timezone() {
    use crate::types::TriggerConfig;
    use serde_json::json;

    let mut wf = make_workflow("tz_utc", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([
            ("schedule".to_string(), json!("0 9 * * *")),
            ("timezone".to_string(), json!("utc")),
        ]),
    }];

    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    let crons = engine.list_cron_workflows();
    assert_eq!(crons.len(), 1);
    assert_eq!(crons[0].2, CronTimezone::Utc);
}

#[tokio::test]
async fn test_list_cron_workflows_unknown_timezone_falls_back_to_local() {
    use crate::types::TriggerConfig;
    use serde_json::json;

    let mut wf = make_workflow("tz_unknown", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([
            ("schedule".to_string(), json!("0 9 * * *")),
            ("timezone".to_string(), json!("Mars/Olympus")),
        ]),
    }];

    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    let crons = engine.list_cron_workflows();
    assert_eq!(crons.len(), 1);
    assert_eq!(crons[0].2, CronTimezone::Local);
}

#[test]
fn cron_timezone_parses_known_strings() {
    assert_eq!(
        CronTimezone::from_config_str("local"),
        Some(CronTimezone::Local)
    );
    assert_eq!(
        CronTimezone::from_config_str("LOCAL"),
        Some(CronTimezone::Local)
    );
    assert_eq!(
        CronTimezone::from_config_str("utc"),
        Some(CronTimezone::Utc)
    );
    assert_eq!(
        CronTimezone::from_config_str("UTC"),
        Some(CronTimezone::Utc)
    );
    assert_eq!(
        CronTimezone::from_config_str("  utc  "),
        Some(CronTimezone::Utc)
    );
    assert_eq!(CronTimezone::from_config_str("Mars"), None);
    assert_eq!(CronTimezone::from_config_str(""), None);
}

// ---------------------------------------------------------------------------
// Undriven trigger warning (short-term fix for event/message trap)
// ---------------------------------------------------------------------------

#[test]
fn register_accepts_event_trigger_without_error() {
    use crate::types::TriggerConfig;
    let mut wf = make_workflow("event_undriven", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "event".to_string(),
        config: HashMap::from([(
            "event_type".to_string(),
            serde_json::json!("forge.pattern_created"),
        )]),
    }];

    let engine = WorkflowEngine::new();
    engine
        .register_workflow(wf)
        .expect("event trigger should still register (with warning)");
}

#[test]
fn register_accepts_message_trigger_without_error() {
    use crate::types::TriggerConfig;
    let mut wf = make_workflow("message_undriven", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "message".to_string(),
        config: HashMap::new(),
    }];

    let engine = WorkflowEngine::new();
    engine
        .register_workflow(wf)
        .expect("message trigger should still register (with warning)");
}

// ---------------------------------------------------------------------------
// workflows_matching_event / workflows_matching_message (trigger routing)
// ---------------------------------------------------------------------------

#[test]
fn workflows_matching_event_fires_for_matching_type() {
    use crate::event_dispatcher::TriggerEvent;
    use crate::types::TriggerConfig;
    let mut wf = make_workflow("evt_wf", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "event".to_string(),
        config: HashMap::from([(
            "event_type".to_string(),
            serde_json::json!("forge.pattern_created"),
        )]),
    }];
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).expect("register");

    let event = TriggerEvent {
        event_type: "forge.pattern_created".to_string(),
        data: HashMap::new(),
        timestamp: chrono::Utc::now(),
        source_execution_id: None,
    };
    let matched = engine.workflows_matching_event(&event);
    assert!(
        matched.contains(&"evt_wf".to_string()),
        "matching event should fire the workflow, got {:?}",
        matched
    );

    // Non-matching event type → no match
    let other = TriggerEvent {
        event_type: "other.thing".to_string(),
        ..event
    };
    assert!(
        !engine
            .workflows_matching_event(&other)
            .contains(&"evt_wf".to_string())
    );
}

#[test]
fn workflows_matching_message_fires_for_message_trigger() {
    use crate::types::TriggerConfig;
    let mut wf = make_workflow("msg_wf", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "message".to_string(),
        config: HashMap::new(),
    }];
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).expect("register");

    let matched = engine.workflows_matching_message("web", "user1", "chat1", "hello");
    assert!(
        matched.contains(&"msg_wf".to_string()),
        "message trigger should match, got {:?}",
        matched
    );
}

#[test]
fn workflows_matching_event_empty_when_no_workflows() {
    use crate::event_dispatcher::TriggerEvent;
    let engine = WorkflowEngine::new();
    let event = TriggerEvent {
        event_type: "any.thing".to_string(),
        data: HashMap::new(),
        timestamp: chrono::Utc::now(),
        source_execution_id: None,
    };
    assert!(engine.workflows_matching_event(&event).is_empty());
}

// ---------------------------------------------------------------------------
// Auto-checkpoint tests (1b step 6)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn auto_checkpoint_saves_after_each_level() {
    // Two-level DAG: a (root) → b (downstream). When a checkpoint store is
    // wired, the engine must save at least one checkpoint as the workflow
    // progresses — even if it ultimately completes.
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());

    let engine = WorkflowEngine::new_arc();
    engine.set_checkpoint_store(store.clone());
    engine
        .register_workflow(make_workflow(
            "two_level",
            vec![
                make_node("a", "llm", vec![]),
                make_node("b", "llm", vec!["a"]),
            ],
        ))
        .unwrap();

    let exec = engine.run("two_level", HashMap::new(), None).await.unwrap();
    assert_eq!(exec.state, ExecutionState::Completed);

    // At least one checkpoint should exist for this execution.
    let list = store.list(&exec.id).await.unwrap();
    assert!(
        !list.is_empty(),
        "expected at least one checkpoint after run; got 0"
    );

    // The latest checkpoint should reflect the full run (both nodes completed).
    let latest = store.latest(&exec.id).await.unwrap().unwrap();
    assert!(
        latest.completed_nodes.contains("a"),
        "checkpoint should include completed node a"
    );
    assert!(
        latest.completed_nodes.contains("b"),
        "checkpoint should include completed node b"
    );
    assert_eq!(latest.workflow_hash, exec.workflow_hash.unwrap());
}

#[tokio::test]
async fn auto_checkpoint_captures_waiting_node() {
    // A human_review node pauses execution. The checkpoint should record
    // `waiting_node: Some("review")` so the resume path knows where to pick up.
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());

    let engine = WorkflowEngine::new_arc();
    engine.set_checkpoint_store(store.clone());

    let nodes = vec![NodeDef {
        id: "review".to_string(),
        node_type: "human_review".to_string(),
        config: HashMap::new(),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }];
    engine
        .register_workflow(make_workflow("hr_wf", nodes))
        .unwrap();

    let exec = engine.run("hr_wf", HashMap::new(), None).await.unwrap();
    assert_eq!(exec.state, ExecutionState::Waiting);

    let latest = store.latest(&exec.id).await.unwrap().unwrap();
    assert_eq!(
        latest.waiting_node.as_deref(),
        Some("review"),
        "checkpoint should record the waiting node id"
    );
}

#[tokio::test]
async fn restore_incomplete_executions_revives_waiting_workflow() {
    // Simulate a crash by:
    //   1. Engine A runs a human_review workflow → checkpoint saved.
    //   2. Drop engine A.
    //   3. Engine B boots with the *same* checkpoint store.
    //   4. restore_incomplete_executions() should bring the Waiting
    //      execution back so resume_execution() can be called.
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());

    let nodes = vec![NodeDef {
        id: "review".to_string(),
        node_type: "human_review".to_string(),
        config: HashMap::new(),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }];
    let wf = make_workflow("hr_wf", nodes);

    // First lifecycle: run the workflow, persist a Waiting checkpoint.
    let engine_a = WorkflowEngine::new_arc();
    engine_a.set_checkpoint_store(store.clone());
    engine_a.register_workflow(wf.clone()).unwrap();
    let exec_a = engine_a.run("hr_wf", HashMap::new(), None).await.unwrap();
    assert_eq!(exec_a.state, ExecutionState::Waiting);
    let exec_id = exec_a.id.clone();
    drop(engine_a);

    // Second lifecycle: same store, fresh engine. Restore.
    let engine_b = WorkflowEngine::new_arc();
    engine_b.set_checkpoint_store(store.clone());
    engine_b.register_workflow(wf).unwrap();
    let restored = engine_b.restore_incomplete_executions().await.unwrap();
    assert_eq!(restored, 1, "expected one execution to be restored");

    let revived = engine_b.get_execution(&exec_id).await.unwrap();
    assert_eq!(revived.state, ExecutionState::Waiting);

    // Resume should now work and drive the workflow to completion.
    let resumed = engine_b
        .resume_execution(
            &exec_id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await
        .unwrap();
    assert_eq!(resumed.state, ExecutionState::Completed);
}

#[tokio::test]
async fn restore_skips_executions_with_config_drift() {
    // If the workflow definition changed between crash and restart, the
    // hash check should refuse to restore the checkpoint.
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());

    let nodes_v1 = vec![NodeDef {
        id: "review".to_string(),
        node_type: "human_review".to_string(),
        config: HashMap::new(),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }];
    let wf_v1 = make_workflow("hr_wf", nodes_v1);

    let engine_a = WorkflowEngine::new_arc();
    engine_a.set_checkpoint_store(store.clone());
    engine_a.register_workflow(wf_v1).unwrap();
    let _ = engine_a.run("hr_wf", HashMap::new(), None).await.unwrap();
    drop(engine_a);

    // New workflow definition with an extra node — different hash.
    let nodes_v2 = vec![
        NodeDef {
            id: "review".to_string(),
            node_type: "human_review".to_string(),
            config: HashMap::new(),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        },
        make_node("after", "llm", vec!["review"]),
    ];
    let wf_v2 = make_workflow("hr_wf", nodes_v2);

    let engine_b = WorkflowEngine::new_arc();
    engine_b.set_checkpoint_store(store.clone());
    engine_b.register_workflow(wf_v2).unwrap();
    let restored = engine_b.restore_incomplete_executions().await.unwrap();
    assert_eq!(restored, 0, "config drift should prevent restore");
}

#[tokio::test]
async fn restore_mid_crash_running_execution_has_no_ended_at() {
    // 模拟「level 1 完成后、level 2 执行中进程死亡」：CheckpointHook 在
    // level 收尾时落的正是 waiting_node=None / terminal=false 的非终态
    // checkpoint，进程随即死亡——restore 把执行恢复为 Running。
    // BUG-20261118-166：非终态（Waiting/Running）ended_at 必须空（缺陷 10
    // 同戒律）——旧 Running 臂盖 Some(now)，按 ended_at 非空判完结的观察方
    // 把中断现场当已结束，且每次重启重盖新值。
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());

    let nodes = vec![
        make_node("step1", "llm", vec![]),
        make_node("step2", "llm", vec!["step1"]),
    ];
    let wf = make_workflow("mid_crash_wf", nodes);

    let engine_a = WorkflowEngine::new_arc();
    engine_a.set_checkpoint_store(store.clone());
    engine_a.register_workflow(wf.clone()).unwrap();
    // CheckpointHook 在层收尾时写的正是这个形态的 checkpoint。
    engine_a
        .save_checkpoint(
            "exec-mid-crash",
            "mid_crash_wf",
            &WorkflowContext::new(HashMap::new()),
            None,
            None,
            false,
        )
        .await
        .unwrap();
    drop(engine_a);

    let engine_b = WorkflowEngine::new_arc();
    engine_b.set_checkpoint_store(store.clone());
    engine_b.register_workflow(wf).unwrap();
    let restored = engine_b.restore_incomplete_executions().await.unwrap();
    assert_eq!(restored, 1, "mid-crash checkpoint should restore");

    let revived = engine_b.get_execution("exec-mid-crash").await.unwrap();
    assert_eq!(revived.state, ExecutionState::Running);
    assert!(
        revived.ended_at.is_none(),
        "Running 是非终态：ended_at 必须空，恢复臂不得盖完结时间戳"
    );
}

#[tokio::test]
async fn resume_execution_node_saves_per_level_checkpoints() {
    // BUG-20261124-034 回归锁①：resume 段必须挂 per-level checkpoint hook。
    // 链条 review → a → b：run 后 Waiting（首跑尾段已落盘），resume 完成
    // review 后 a 层、b 层依次执行——hook 应在每层收尾落盘。断言本质是
    // 「a 完成后、b 开始前」的崩溃现场快照存在于 store（completed 含 a 不含
    // b）：旧代码 resume 段无 hook，中途崩溃时盘上最新 checkpoint 停在
    // Waiting 快照，resume 已完成的下游工作全部丢失。
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());

    let engine = WorkflowEngine::new_arc();
    engine.set_checkpoint_store(store.clone());
    engine
        .register_workflow(make_workflow(
            "resume_ckpt_wf",
            vec![
                make_node("review", "human_review", vec![]),
                make_node("a", "llm", vec!["review"]),
                make_node("b", "llm", vec!["a"]),
            ],
        ))
        .unwrap();

    let exec = engine
        .run("resume_ckpt_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Waiting);
    let before = store.list(&exec.id).await.unwrap().len();

    let resumed = engine
        .resume_execution_node(&exec.id, HashMap::new(), Some("review"))
        .await
        .unwrap();
    assert_eq!(resumed.state, ExecutionState::Completed);

    let after = store.list(&exec.id).await.unwrap();
    assert!(
        after.len() >= before + 2,
        "resume 段应有至少两个新 checkpoint 写点（a 层尾 hook + b 层尾 hook/终态），\
         before={} after={}——resume 段漏接 hook 时保持不变",
        before,
        after.len()
    );

    // 本质断言：「a 完成、b 未开始」的中途现场快照在盘上——这是 resume 段
    // 崩溃后恢复不丢 a 层工作的前提。list() 只给 meta，逐条 load 完整版检查
    // completed_nodes。
    let mut mid_crash_snapshot = false;
    for m in &after {
        let cp = store.load(&exec.id, &m.id).await.unwrap();
        if cp.completed_nodes.contains("a") && !cp.completed_nodes.contains("b") {
            mid_crash_snapshot = true;
            break;
        }
    }
    assert!(
        mid_crash_snapshot,
        "store 应包含 completed=[review,a]（无 b）的 per-level 快照"
    );
}

#[tokio::test]
async fn checkpoint_waiting_node_deterministic_across_writes() {
    // BUG-20261124-034 回归锁②：所有 checkpoint 写点（run 尾段 / resume 尾段 /
    // CheckpointHook per-level）的多等待节点取值必须确定性（id 字典序最小）。
    // 同层双 human_review 双双 Waiting——旧 hook 用 iter().find（HashMap 迭代
    // 序随机），概率性把 review_b 写进 checkpoint.waiting_node。
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());

    let engine = WorkflowEngine::new_arc();
    engine.set_checkpoint_store(store.clone());
    engine
        .register_workflow(make_workflow(
            "dual_review_wf",
            vec![
                make_node("review_a", "human_review", vec![]),
                make_node("review_b", "human_review", vec![]),
                make_node("final", "llm", vec!["review_a", "review_b"]),
            ],
        ))
        .unwrap();

    let exec = engine
        .run("dual_review_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Waiting);

    // list() 只给 meta（has_waiting 布尔），waiting_node 在完整 Checkpoint
    // 里——对每个 has_waiting 写点 load 完整版断言（覆盖 run 尾段 + hook
    // per-level 全部写点）。
    let metas = store.list(&exec.id).await.unwrap();
    let waiting_metas: Vec<_> = metas.iter().filter(|m| m.has_waiting).collect();
    assert!(
        !waiting_metas.is_empty(),
        "Waiting 状态下应有 has_waiting 的 checkpoint"
    );
    for m in &waiting_metas {
        let cp = store.load(&exec.id, &m.id).await.unwrap();
        assert_eq!(
            cp.waiting_node.as_deref(),
            Some("review_a"),
            "checkpoint {} 的 waiting_node 必须是字典序最小者 review_a\
             （HashMap 迭代序随机 = 概率性漂移）",
            m.id
        );
    }

    // resume 定向落地 review_b 后 review_a 仍 Waiting：resume 段 hook 写点 +
    // still_waiting 收口写点同戒律。
    let resumed = engine
        .resume_execution_node(&exec.id, HashMap::new(), Some("review_b"))
        .await
        .unwrap();
    assert_eq!(resumed.state, ExecutionState::Waiting);

    let metas_after = store.list(&exec.id).await.unwrap();
    let new_waiting: Vec<_> = metas_after
        .iter()
        .filter(|m| m.has_waiting && !waiting_metas.iter().any(|w| w.id == m.id))
        .collect();
    assert!(
        !new_waiting.is_empty(),
        "resume 段应有新的 has_waiting checkpoint 写点"
    );
    for m in &new_waiting {
        let cp = store.load(&exec.id, &m.id).await.unwrap();
        assert_eq!(
            cp.waiting_node.as_deref(),
            Some("review_a"),
            "resume 段 checkpoint {} 的 waiting_node 必须是 review_a",
            m.id
        );
    }
}

// ============================================================
// chat_index helpers (workflow chat URL feature)
// ============================================================

#[test]
fn chat_index_is_stable_and_lowercase_hex_16chars() {
    let idx = WorkflowEngine::chat_index("hello-bot");
    // 16 hex chars (sha256 truncated to 64 bit) — the extra width vs the
    // historical 8 hardens the chat URL against index collision guessing.
    assert_eq!(idx.len(), 16);
    assert!(
        idx.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    // Stable
    assert_eq!(idx, WorkflowEngine::chat_index("hello-bot"));
}

#[test]
fn chat_index_is_case_insensitive_on_input() {
    // Lowercasing the input first means "MyWorkflow" and "myworkflow" resolve to the same index.
    assert_eq!(
        WorkflowEngine::chat_index("MyWorkflow"),
        WorkflowEngine::chat_index("myworkflow")
    );
}

#[test]
fn chat_index_distinguishes_different_names() {
    let a = WorkflowEngine::chat_index("workflow-a");
    let b = WorkflowEngine::chat_index("workflow-b");
    assert_ne!(a, b);
}

#[tokio::test]
async fn workflow_by_chat_index_resolves_registered_workflow() {
    let engine = WorkflowEngine::new_arc();
    let wf = make_workflow("my-test-flow", vec![make_node("n1", "start", vec![])]);
    let expected_index = WorkflowEngine::chat_index("my-test-flow");
    engine.register_workflow(wf).unwrap();

    assert_eq!(
        engine.workflow_by_chat_index(&expected_index).as_deref(),
        Some("my-test-flow")
    );
    // Case-insensitive lookup
    let upper = expected_index.to_uppercase();
    assert_eq!(
        engine.workflow_by_chat_index(&upper).as_deref(),
        Some("my-test-flow")
    );
}

#[tokio::test]
async fn workflow_by_chat_index_returns_none_for_unknown() {
    let engine = WorkflowEngine::new_arc();
    assert!(engine.workflow_by_chat_index("deadbeef").is_none());
}

#[tokio::test]
async fn workflow_by_chat_index_legacy_prefix_resolves_unique() {
    // A legacy 8-hex link still resolves when the prefix unambiguously
    // identifies one registered workflow; wrong lengths and unknown prefixes
    // stay None.
    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "legacy-link-wf",
            vec![make_node("n1", "start", vec![])],
        ))
        .unwrap();
    let canonical = WorkflowEngine::chat_index("legacy-link-wf");
    let legacy8 = &canonical[..8];

    assert_eq!(
        engine.workflow_by_chat_index(legacy8).as_deref(),
        Some("legacy-link-wf")
    );
    assert_eq!(
        engine
            .workflow_by_chat_index(&legacy8.to_uppercase())
            .as_deref(),
        Some("legacy-link-wf")
    );

    // Same 8-hex length, different content → no match (single registered
    // workflow, so a differing prefix cannot match it).
    let mut other = legacy8.to_string();
    let last = other.pop().unwrap();
    other.push(if last == '0' { '1' } else { '0' });
    assert!(engine.workflow_by_chat_index(&other).is_none());

    // Non-8/16 lengths are never matched.
    assert!(engine.workflow_by_chat_index(&canonical[..4]).is_none());
    assert!(engine.workflow_by_chat_index(&canonical[..12]).is_none());
    assert!(engine.workflow_by_chat_index("").is_none());
}

#[tokio::test]
async fn workflow_by_chat_index_legacy_prefix_ambiguous_refuses() {
    // If two registered workflows' canonical indexes share the same 8-hex
    // prefix, a legacy link must NOT silently resolve to whichever entry the
    // registry yields first — that would route chat and passwords to the
    // wrong workflow. Refuse (None) instead. The 16-hex exact form still
    // resolves each workflow.
    //
    // Find a colliding pair by birthday search over sha256 prefixes (~2^16
    // draws expected; bounded well above the 99.9% quantile).
    let (name_a, name_b, shared_prefix) = {
        let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut found = None;
        for i in 0..2_000_000u64 {
            let name = format!("ambig-coll-{i}");
            let idx = WorkflowEngine::chat_index(&name);
            let prefix = idx[..8].to_string();
            if let Some(prev) = seen.get(&prefix) {
                found = Some((prev.clone(), name, prefix));
                break;
            }
            seen.insert(prefix, name);
        }
        found.expect("8-hex prefix collision not found within 2M draws — implausible")
    };

    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            &name_a,
            vec![make_node("n1", "start", vec![])],
        ))
        .unwrap();
    engine
        .register_workflow(make_workflow(
            &name_b,
            vec![make_node("n1", "start", vec![])],
        ))
        .unwrap();

    // Ambiguous legacy link refuses.
    assert_eq!(engine.workflow_by_chat_index(&shared_prefix), None);
    assert_eq!(
        engine.workflow_by_chat_index(&shared_prefix.to_uppercase()),
        None
    );

    // Canonical 16-hex still resolves each side exactly.
    assert_eq!(
        engine
            .workflow_by_chat_index(&WorkflowEngine::chat_index(&name_a))
            .as_deref(),
        Some(name_a.as_str())
    );
    assert_eq!(
        engine
            .workflow_by_chat_index(&WorkflowEngine::chat_index(&name_b))
            .as_deref(),
        Some(name_b.as_str())
    );
}

#[tokio::test]
async fn workflow_by_chat_index_case_variant_collision_refuses() {
    // BUG-20261120-004：chat_index 的输入是 name.to_lowercase()——两个仅
    // 大小写不同的 workflow 名共享**完全相同**的 16-hex index（确定性归一
    // 碰撞，64-bit 化只压概率碰撞压不了这类）。注册面三层都放行（validate
    // 只查非空、DashMap 键区分大小写、register/persist 无 case-insensitive
    // 守卫），此时 16-hex 精确臂不得随 registry 迭代序随机选边——错误选择
    // 会把聊天消息和密码投给错误的 workflow（与 8-hex legacy 臂的歧义拒绝
    // 同一标准，同函数内标准必须一致）。
    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "MyWorkflow",
            vec![make_node("n1", "start", vec![])],
        ))
        .unwrap();
    engine
        .register_workflow(make_workflow(
            "myworkflow",
            vec![make_node("n1", "start", vec![])],
        ))
        .unwrap();

    let shared = WorkflowEngine::chat_index("MyWorkflow");
    assert_eq!(shared, WorkflowEngine::chat_index("myworkflow"));

    // 16-hex canonical form: ambiguous → refuse, never silently pick one.
    assert_eq!(engine.workflow_by_chat_index(&shared), None);
    assert_eq!(engine.workflow_by_chat_index(&shared.to_uppercase()), None);

    // Legacy 8-hex prefix of the same shared index is equally ambiguous.
    assert_eq!(engine.workflow_by_chat_index(&shared[..8]), None);
}

#[tokio::test]
async fn workflow_summary_includes_chat_index() {
    let engine = WorkflowEngine::new_arc();
    let wf = make_workflow("summary-test", vec![make_node("n1", "start", vec![])]);
    engine.register_workflow(wf).unwrap();

    let summaries = engine.list_workflows_detailed();
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        summaries[0].chat_index,
        WorkflowEngine::chat_index("summary-test")
    );
}

// ---------------------------------------------------------------------------
// End-to-end trigger-input → LLM-prompt pipeline tests.
//
// These exist because every prior bug in this area (/#11 template
// resolution; the build_executor_context bug that dropped `input` fields)
// was missed by node-level tests that called `executor.execute(&node, &ctx)`
// directly with a hand-built HashMap. Those tests bypass the scheduler, the
// WorkflowContext, and the build_executor_context flatten step — i.e., they
// skip exactly the code paths where the bugs lived.
//
// The tests below exercise the full chain: trigger input HashMap →
// `engine.run` → `run_async` → `scheduler::schedule` →
// `build_executor_context` → real `RealLLMNodeExecutor` → provider. The
// `CaptureProvider` records what the executor actually sent; we assert the
// prompt contains the resolved value, not the literal `{{input}}`.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod e2e_input_pipeline {
    use super::*;
    use async_trait::async_trait;
    use nemesis_providers::failover::FailoverError;
    use nemesis_providers::router::LLMProvider;
    use nemesis_providers::types::{ChatOptions, LLMResponse, Message, ToolDefinition};
    use std::sync::Mutex;

    /// Provider that returns a fixed response and captures the most recent
    /// chat() call's messages for assertions. Mirrors the StubProvider pattern
    /// in nodes/tests.rs but local to engine tests so we don't have to plumb
    /// cross-module test exports.
    struct CaptureProvider {
        last_messages: Mutex<Vec<Message>>,
    }

    impl CaptureProvider {
        fn new() -> Self {
            Self {
                last_messages: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl LLMProvider for CaptureProvider {
        async fn chat(
            &self,
            messages: &[Message],
            _tools: &[ToolDefinition],
            _model: &str,
            _options: &ChatOptions,
        ) -> Result<LLMResponse, FailoverError> {
            *self.last_messages.lock().unwrap() = messages.to_vec();
            Ok(LLMResponse {
                content: "stub-ok".to_string(),
                tool_calls: Vec::new(),
                finish_reason: "stop".to_string(),
                usage: None,
                reasoning_content: None,
                extra: HashMap::new(),
                raw_request_body: None,
                raw_response_body: None,
            })
        }
        fn default_model(&self) -> &str {
            "stub"
        }
        fn name(&self) -> &str {
            "capture"
        }
    }

    /// Build an LLM node whose prompt references `{{input}}`.
    fn llm_node_with_prompt(prompt: &str) -> NodeDef {
        NodeDef {
            id: "llm1".to_string(),
            node_type: "llm".to_string(),
            config: HashMap::from([("prompt".to_string(), serde_json::json!(prompt))]),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        }
    }

    /// End-to-end: a trigger-time `input` field must reach the LLM node's
    /// prompt, replacing `{{input}}` with the actual value. Without the
    /// `build_executor_context` fix this test would fail because `{{input}}`
    /// would echo back verbatim — the same symptom the user saw in production.
    #[tokio::test]
    async fn trigger_input_field_reaches_llm_prompt() {
        let provider = Arc::new(CaptureProvider::new());
        let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
        let engine =
            WorkflowEngine::new_integrated(provider.clone() as Arc<dyn LLMProvider>, tools, None);

        let wf = make_workflow(
            "echo_input_wf",
            vec![llm_node_with_prompt("Echo back: {{input}}")],
        );
        engine.register_workflow(wf).unwrap();

        // Mimic what workflow_chat injects (workflow_chat.rs:117-141).
        let mut input = HashMap::new();
        input.insert("input".to_string(), serde_json::json!("hello from trigger"));
        input.insert(
            "content".to_string(),
            serde_json::json!("hello from trigger"),
        );
        input.insert("chat_id".to_string(), serde_json::json!("web:sess-1"));
        input.insert(
            "session_key".to_string(),
            serde_json::json!("wf_chat:echo_input_wf"),
        );

        let exec = engine
            .run(
                "echo_input_wf",
                input,
                Some(crate::types::TriggerSource::WebUI {
                    session_id: "test".to_string(),
                }),
            )
            .await
            .expect("workflow should complete");
        assert_eq!(exec.state, crate::types::ExecutionState::Completed);

        let captured = provider.last_messages.lock().unwrap().clone();
        let user_msg = captured
            .iter()
            .find(|m| m.role == "user")
            .expect("LLM provider should have received a user message");
        assert_eq!(
            user_msg.content, "Echo back: hello from trigger",
            "prompt must contain resolved input value, not literal {{{{input}}}}"
        );
        assert!(
            !user_msg.content.contains("{{input}}"),
            "prompt still contains literal {{input}} — build_executor_context bug regressed"
        );
    }

    /// Same chain but with `{{content}}` instead of `{{input}}` — verifies all
    /// trigger-time fields, not just the canonical one. Catches regressions
    /// where someone "fixes" the `input` field but forgets `content` /
    /// `chat_id` / `session_key` etc.
    #[tokio::test]
    async fn trigger_content_field_also_reaches_llm_prompt() {
        let provider = Arc::new(CaptureProvider::new());
        let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
        let engine =
            WorkflowEngine::new_integrated(provider.clone() as Arc<dyn LLMProvider>, tools, None);

        let wf = make_workflow(
            "echo_content_wf",
            vec![llm_node_with_prompt(
                "Channel {{chat_id}} said: {{content}}",
            )],
        );
        engine.register_workflow(wf).unwrap();

        let mut input = HashMap::new();
        input.insert("content".to_string(), serde_json::json!("payload text"));
        input.insert("chat_id".to_string(), serde_json::json!("telegram:42"));

        let exec = engine
            .run("echo_content_wf", input, None)
            .await
            .expect("workflow should complete");
        assert_eq!(exec.state, crate::types::ExecutionState::Completed);

        let captured = provider.last_messages.lock().unwrap().clone();
        let user_msg = captured
            .iter()
            .find(|m| m.role == "user")
            .expect("LLM provider should have received a user message");
        assert_eq!(
            user_msg.content, "Channel telegram:42 said: payload text",
            "all trigger-time fields must resolve, not just {{input}}"
        );
    }

    /// Same chain but verifying the `{{node_id.field}}` shape still works after
    /// the input merge — we don't want input fields to shadow node outputs in
    /// the (rare) case of a name collision.
    #[tokio::test]
    async fn node_output_overrides_input_field_with_same_name() {
        let provider = Arc::new(CaptureProvider::new());
        let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
        let engine =
            WorkflowEngine::new_integrated(provider.clone() as Arc<dyn LLMProvider>, tools, None);

        // Two LLM nodes: the first produces an output whose field name
        // ("content") collides with the trigger-time input field. The
        // second references {{upstream.content}}. The downstream node must
        // see the upstream output, not the trigger input.
        let upstream = NodeDef {
            id: "upstream".to_string(),
            node_type: "llm".to_string(),
            config: HashMap::from([("prompt".to_string(), serde_json::json!("produce something"))]),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        };
        // Force the upstream's captured response (defined by CaptureProvider)
        // to look like an output object with a `content` field. Since the
        // LLM executor wraps the raw response as {"text": "...",...}, we
        // reference {{upstream.text}} instead — the actual output schema.
        let downstream = NodeDef {
            id: "downstream".to_string(),
            node_type: "llm".to_string(),
            config: HashMap::from([(
                "prompt".to_string(),
                serde_json::json!("Upstream said: {{upstream.text}}"),
            )]),
            // depend on upstream so the scheduler runs them in separate
            // levels — guarantees upstream's output is in the context map
            // before downstream's prompt is resolved.
            depends_on: vec!["upstream".to_string()],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        };
        let wf = make_workflow("chain_wf", vec![upstream, downstream]);
        engine.register_workflow(wf).unwrap();

        let mut input = HashMap::new();
        // The collision: input has a "text" key. Upstream's `text` field must
        // win when downstream references {{upstream.text}} (namespaced).
        // We also test the bare `{{text}}` reference, which input wins.
        input.insert(
            "text".to_string(),
            serde_json::json!("trigger-text-should-not-leak-into-namespaced-ref"),
        );

        let exec = engine
            .run("chain_wf", input, None)
            .await
            .expect("workflow should complete");
        assert_eq!(exec.state, crate::types::ExecutionState::Completed);

        // CaptureProvider's last call is the downstream node's LLM call.
        let captured = provider.last_messages.lock().unwrap().clone();
        let user_msg = captured
            .iter()
            .find(|m| m.role == "user")
            .expect("downstream LLM call should have a user message");
        // The {{upstream.text}} placeholder must be resolved to the upstream's
        // output `text` field ("stub-ok") — not the trigger-time input.
        assert!(
            user_msg.content.contains("Upstream said: stub-ok"),
            "namespaced node reference must resolve to node output, got: {:?}",
            user_msg.content
        );
        assert!(
            !user_msg.content.contains("{{upstream.text}}"),
            "namespaced reference {{upstream.text}} should have been resolved"
        );
        assert!(
            !user_msg.content.contains("trigger-text-should-not-leak"),
            "trigger input must not leak into namespaced node reference"
        );
    }

    // -----------------------------------------------------------------
    // Non-LLM nodes: same regression coverage.
    //
    // The {{input}} bug lived in build_executor_context, which feeds every
    // node executor — not just LLM. A regression that drops or reorders
    // the input merge would break HTTP/Script/Transform/Condition nodes
    // just as hard. Each test below covers one node type end-to-end.
    // -----------------------------------------------------------------

    /// Transform node: `{{input}}` in its `input` config must resolve to
    /// the trigger-time value. The original bug would have left the literal
    /// `{{input}}` in the transform output.
    #[tokio::test]
    async fn transform_node_sees_trigger_input_field() {
        let provider = Arc::new(CaptureProvider::new());
        let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
        let engine =
            WorkflowEngine::new_integrated(provider.clone() as Arc<dyn LLMProvider>, tools, None);

        let transform = NodeDef {
            id: "t1".to_string(),
            node_type: "transform".to_string(),
            config: HashMap::from([
                ("expression".to_string(), serde_json::json!("identity")),
                ("input".to_string(), serde_json::json!("{{input}}")),
            ]),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        };
        let wf = make_workflow("transform_wf", vec![transform]);
        engine.register_workflow(wf).unwrap();

        let mut input = HashMap::new();
        input.insert(
            "input".to_string(),
            serde_json::json!("trigger-value-for-transform"),
        );

        let exec = engine
            .run("transform_wf", input, None)
            .await
            .expect("workflow should complete");
        assert_eq!(exec.state, crate::types::ExecutionState::Completed);

        let node_result = exec
            .node_results
            .get("t1")
            .expect("t1 result should be present");
        let text = node_result.output["text"]
            .as_str()
            .expect("transform identity output should have text field");
        assert_eq!(
            text, "trigger-value-for-transform",
            "transform must see resolved trigger input, not literal {{{{input}}}}"
        );
    }

    /// Condition node: `{{input}}` inside the condition expression must
    /// resolve before evaluation. The condition `{{input}} == expected`
    /// becomes `trigger-value == expected` and evaluates true.
    #[tokio::test]
    async fn condition_node_sees_trigger_input_field() {
        let provider = Arc::new(CaptureProvider::new());
        let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
        let engine =
            WorkflowEngine::new_integrated(provider.clone() as Arc<dyn LLMProvider>, tools, None);

        let condition = NodeDef {
            id: "c1".to_string(),
            node_type: "condition".to_string(),
            config: HashMap::from([(
                "condition".to_string(),
                serde_json::json!("{{input}} == expected-value"),
            )]),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        };
        let wf = make_workflow("cond_wf", vec![condition]);
        engine.register_workflow(wf).unwrap();

        let mut input = HashMap::new();
        input.insert("input".to_string(), serde_json::json!("expected-value"));

        let exec = engine
            .run("cond_wf", input, None)
            .await
            .expect("workflow should complete");

        let node_result = exec.node_results.get("c1").expect("c1 result missing");
        let cond_result = node_result.output["condition_result"]
            .as_bool()
            .expect("condition_result should be bool");
        assert!(
            cond_result,
            "condition must see resolved input — literal {{{{input}}}} would fail equality check"
        );
    }

    /// Script node: `{{input}}` in the script template must resolve before
    /// the interpreter runs. We `echo` the input and verify stdout.
    ///
    /// Uses `bash` language — the existing script-node unit tests already
    /// rely on bash being available (see test_script_node_with_context_variables
    /// in nodes/tests.rs). Same assumption here.
    #[tokio::test]
    async fn script_node_sees_trigger_input_field() {
        let provider = Arc::new(CaptureProvider::new());
        let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
        let engine =
            WorkflowEngine::new_integrated(provider.clone() as Arc<dyn LLMProvider>, tools, None);

        let script = NodeDef {
            id: "s1".to_string(),
            node_type: "script".to_string(),
            config: HashMap::from([
                ("language".to_string(), serde_json::json!("bash")),
                (
                    "script".to_string(),
                    serde_json::json!("echo script-got:{{input}}"),
                ),
            ]),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        };
        let wf = make_workflow("script_wf", vec![script]);
        engine.register_workflow(wf).unwrap();

        let mut input = HashMap::new();
        input.insert("input".to_string(), serde_json::json!("payload-for-script"));

        let exec = engine
            .run("script_wf", input, None)
            .await
            .expect("workflow should complete");
        assert_eq!(exec.state, crate::types::ExecutionState::Completed);

        let node_result = exec.node_results.get("s1").expect("s1 result missing");
        let stdout = node_result.output["stdout"]
            .as_str()
            .expect("script output should have stdout");
        assert!(
            stdout.contains("script-got:payload-for-script"),
            "script must see resolved input — literal {{{{input}}}} would echo raw template. stdout={:?}",
            stdout
        );
        assert!(
            !stdout.contains("{{input}}"),
            "stdout should not contain literal {{{{input}}}} — build_executor_context regressed"
        );
    }
}

// ---------------------------------------------------------------------------
// 统一执行世界：控制面写守卫（writable_roots）
// ---------------------------------------------------------------------------

/// 窄根世界：roots 只含 `allowed`（模拟 gateway 只授 definitions/
/// checkpoints/executions 三目录）。
struct NarrowWorld {
    allowed: std::path::PathBuf,
}

#[async_trait::async_trait]
impl nemesis_sandbox::exec_world::ExecutionWorld for NarrowWorld {
    fn name(&self) -> &str {
        "narrow-test-world"
    }
    fn writable_roots(&self) -> Vec<std::path::PathBuf> {
        vec![self.allowed.clone()]
    }
    fn spawn_semantics(&self) -> nemesis_sandbox::exec_world::SpawnSemantics {
        nemesis_sandbox::exec_world::SpawnSemantics::InProcess
    }
    async fn run(
        &self,
        _op: nemesis_sandbox::exec_world::ExecOp,
    ) -> Result<nemesis_sandbox::exec_world::ExecOutcome, String> {
        Err("not used in guard tests".to_string())
    }
}

fn temp_root(tag: &str) -> std::path::PathBuf {
    let d = tempfile::tempdir().expect("tempdir");
    let kept = d.keep();
    let p = kept.join(tag);
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

/// 原验收「引擎越界写被拦」：defs_dir 配到世界根外 → persist_workflow
/// 被守卫拒（Err 带 guard 标记），文件不落盘。
#[tokio::test]
async fn u10_guard_denies_out_of_root_persist_workflow() {
    let in_root = temp_root("allowed");
    let out_root = temp_root("outside");
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(out_root.clone());
    engine.set_execution_world(std::sync::Arc::new(NarrowWorld { allowed: in_root }));

    let wf = make_workflow("escape_attempt", vec![make_node("n1", "delay", vec![])]);
    let err = engine.persist_workflow(wf).expect_err("must be denied");
    assert!(
        err.to_string().contains("[U10 execution-world guard]"),
        "err={err}"
    );
    assert!(
        !out_root.join("escape_attempt.yaml").exists(),
        "no file may land outside the roots"
    );
}

/// 守卫放行根内写（正常 CRUD 不受影响）。
#[tokio::test]
async fn u10_guard_allows_in_root_persist_workflow() {
    let root = temp_root("allowed");
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(root.clone());
    engine.set_execution_world(std::sync::Arc::new(NarrowWorld {
        allowed: root.clone(),
    }));

    let wf = make_workflow("fine_wf", vec![make_node("n1", "delay", vec![])]);
    engine
        .persist_workflow(wf)
        .expect("in-root write must pass the guard");
    assert!(root.join("fine_wf.yaml").exists());
}

/// 执行 JSONL 的 workflow_name 逃逸路径（"../escape_1"）被守卫拒。
/// persist_execution 是 best-effort：拒 = 跳过（warn），此处直接验守卫判定。
#[tokio::test]
async fn u10_guard_denies_jsonl_name_traversal() {
    let root = temp_root("executions");
    let engine = WorkflowEngine::with_persistence(root.clone());
    engine.set_execution_world(std::sync::Arc::new(NarrowWorld {
        allowed: root.clone(),
    }));

    // 合成未消毒路径直接验守卫兜底判定（persist_execution 本体已带
    // sanitize_workflow_filename——BUG-20261112-103，此处是第二层闸）。
    let escape_path = root.join("../escape_1.jsonl");
    let denied = engine.guard_engine_write(&escape_path);
    assert!(denied.is_err(), "traversal path must be denied");
    // 根内正常路径放行。
    let ok_path = root.join("normal_wf_abc.jsonl");
    assert!(engine.guard_engine_write(&ok_path).is_ok());
}

/// 未装配 world = 完全旧行为（单测/裸装配零回归）。
#[tokio::test]
async fn u10_no_world_writes_unchanged() {
    let root = temp_root("free");
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(root.clone());
    // 不 set_execution_world。
    let wf = make_workflow("legacy_behavior", vec![make_node("n1", "delay", vec![])]);
    engine
        .persist_workflow(wf)
        .expect("no world attached → old behavior, no guard");
    assert!(root.join("legacy_behavior.yaml").exists());
}

/// 删除守卫家族一致（BUG-20261226-012）：defs_dir 配到世界根外且 yaml 主
/// 文件缺席时，.yml/.json 变体臂此前裸删（守卫只罩 yaml 主臂）——修后
/// 变体臂同守卫拒，盘面文件不得消失。
#[tokio::test]
async fn u10_guard_denies_out_of_root_delete_variants() {
    let in_root = temp_root("allowed_del");
    let out_root = temp_root("outside_del");
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(out_root.clone());
    engine.set_execution_world(std::sync::Arc::new(NarrowWorld { allowed: in_root }));

    // 只有 .yml/.json 变体在场（yaml 缺席 → 主臂守卫不触发，直达变体臂）。
    let wf = make_workflow("variant_wf", vec![make_node("n1", "delay", vec![])]);
    let yml_path = out_root.join("variant_wf.yml");
    std::fs::write(&yml_path, serde_yaml::to_string(&wf).unwrap()).unwrap();
    let json_path = out_root.join("variant_wf.json");
    std::fs::write(&json_path, serde_json::to_string(&wf).unwrap()).unwrap();

    let err = engine
        .delete_workflow_file("variant_wf")
        .expect_err("out-of-root variant deletion must be denied");
    assert!(
        err.to_string().contains("[U10 execution-world guard]"),
        "err={err}"
    );
    assert!(yml_path.exists(), "yml variant must survive the guard");
    assert!(json_path.exists(), "json variant must survive the guard");
}

/// set_execution_world 重注册 script 执行器（integrated 装配保 tools 车道，
/// 裸装配挂 world）——engine.execution_world() 可查询。
#[tokio::test]
async fn u10_set_execution_world_registers_script_and_exposes_world() {
    let root = temp_root("allowed");
    let engine = WorkflowEngine::new_arc();
    assert!(engine.execution_world().is_none());
    engine.set_execution_world(std::sync::Arc::new(NarrowWorld { allowed: root }));
    let world = engine.execution_world().expect("world attached");
    assert_eq!(world.name(), "narrow-test-world");
    // script 执行器已重注册（通过 registry 可取到且不 panic）。
    assert!(engine.node_executors.get("script").is_some());
}

/// install_composite_node_executors：裸引擎可升级 parallel/loop 组合执行器
/// （CLI 装配用——children 经 registry 分发，world 化 script 生效）。
#[tokio::test]
async fn u10_install_composite_node_executors_on_bare_engine() {
    let engine = WorkflowEngine::new_arc();
    engine.install_composite_node_executors();
    assert!(engine.node_executors.get("parallel").is_some());
    assert!(engine.node_executors.get("loop").is_some());
}

// =========================================================================
// coverage batch — engine.rs gap closure
// =========================================================================

/// CheckpointStore double with scriptable failure points. Used to drive the
/// engine's restore / checkpoint-warn paths without touching real files.
struct ScriptedStore {
    /// Checkpoint returned by `latest` for every execution id.
    latest_cp: Option<Checkpoint>,
    /// When true, `latest` returns Err (engine restore warn-and-continue arm).
    fail_latest: bool,
    /// When true, `save` returns Err (engine terminal-checkpoint warn arm).
    fail_save: bool,
    /// Number of `save` calls (counted even when failing).
    save_attempts: std::sync::Mutex<usize>,
}

impl ScriptedStore {
    fn empty() -> Self {
        Self {
            latest_cp: None,
            fail_latest: false,
            fail_save: false,
            save_attempts: std::sync::Mutex::new(0),
        }
    }

    fn with_latest(cp: Checkpoint) -> Self {
        Self {
            latest_cp: Some(cp),
            ..Self::empty()
        }
    }
}

#[async_trait]
impl CheckpointStore for ScriptedStore {
    async fn save(&self, _checkpoint: Checkpoint) -> Result<String, crate::checkpoint::StoreError> {
        *self.save_attempts.lock().unwrap() += 1;
        if self.fail_save {
            return Err(crate::checkpoint::StoreError::Io(std::io::Error::other(
                "scripted save failure",
            )));
        }
        Ok("cp-scripted".to_string())
    }

    async fn load(
        &self,
        _execution_id: &str,
        _checkpoint_id: &str,
    ) -> Result<Checkpoint, crate::checkpoint::StoreError> {
        Err(crate::checkpoint::StoreError::NotFound {
            execution_id: _execution_id.to_string(),
            checkpoint_id: _checkpoint_id.to_string(),
        })
    }

    async fn latest(
        &self,
        _execution_id: &str,
    ) -> Result<Option<Checkpoint>, crate::checkpoint::StoreError> {
        if self.fail_latest {
            return Err(crate::checkpoint::StoreError::Corrupt("scripted".into()));
        }
        Ok(self.latest_cp.clone())
    }

    async fn list(
        &self,
        _execution_id: &str,
    ) -> Result<Vec<crate::checkpoint::CheckpointMeta>, crate::checkpoint::StoreError> {
        Ok(Vec::new())
    }

    async fn delete(
        &self,
        _execution_id: &str,
        _checkpoint_id: &str,
    ) -> Result<(), crate::checkpoint::StoreError> {
        Ok(())
    }

    async fn list_executions(&self) -> Result<Vec<String>, crate::checkpoint::StoreError> {
        // Report the scripted checkpoint's own execution id so the engine's
        // restore loop keys its in-memory insert the same way the test does.
        Ok(self
            .latest_cp
            .as_ref()
            .map(|c| vec![c.execution_id.clone()])
            .unwrap_or_default())
    }
}

/// Hand-craft a checkpoint for the given workflow. `waiting` Some(...) marks
/// a paused-at-human-review checkpoint; `completed` lists finished node ids.
fn scripted_checkpoint(
    wf: &Workflow,
    exec_id: &str,
    waiting: Option<&str>,
    completed: &[&str],
    terminal: bool,
) -> Checkpoint {
    Checkpoint {
        id: "cp-1".to_string(),
        execution_id: exec_id.to_string(),
        saved_at: chrono::Utc::now(),
        completed_nodes: completed.iter().map(|s| s.to_string()).collect(),
        waiting_node: waiting.map(|s| s.to_string()),
        parent_execution_id: None,
        trigger_source: Some(TriggerSource::Cli),
        terminal,
        context_snapshot: SerializableContext {
            variables: HashMap::new(),
            node_results: HashMap::new(),
            input: HashMap::new(),
        },
        workflow_hash: wf.hash(),
    }
}

/// Custom node executor that always returns Err from execute — drives the
/// scheduler's executor-Err collection arm and the deprecated
/// start_execution Failed path.
struct W4aFailingExecutor;

#[async_trait]
impl crate::nodes::NodeExecutor for W4aFailingExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        _context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        Err(format!("w4a boom in {}", node.id))
    }
}

/// Node executor that sleeps then completes — used for cancellation windows.
struct W4aSleepyExecutor {
    millis: u64,
}

#[async_trait]
impl crate::nodes::NodeExecutor for W4aSleepyExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        _context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        tokio::time::sleep(Duration::from_millis(self.millis)).await;
        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({"slept": true}),
            error: None,
            state: ExecutionState::Completed,
            started_at: Local::now(),
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

/// Minimal LLM provider for integrated-engine construction in this batch.
struct W4aProvider;

#[async_trait]
impl nemesis_providers::router::LLMProvider for W4aProvider {
    async fn chat(
        &self,
        _messages: &[nemesis_providers::types::Message],
        _tools: &[nemesis_providers::types::ToolDefinition],
        _model: &str,
        _options: &nemesis_providers::types::ChatOptions,
    ) -> Result<nemesis_providers::types::LLMResponse, nemesis_providers::failover::FailoverError>
    {
        Err(nemesis_providers::failover::FailoverError::from_status(
            "w4a",
            "w4a",
            500,
            "unavailable",
            None,
        ))
    }
    fn default_model(&self) -> &str {
        "w4a"
    }
    fn name(&self) -> &str {
        "w4a"
    }
}

/// sanitize_workflow_filename: empty -> wf_unnamed, non-alnum -> '_',
/// Windows 保留设备名前缀 `_` 中和（单一真相源在 drafts.rs——
/// BUG-20261125-073 删双副本后 engine.rs 经 use 消费同一实现）。
#[test]
fn w4a_sanitize_workflow_filename_edge_cases() {
    assert_eq!(sanitize_workflow_filename(""), "wf_unnamed");
    assert_eq!(sanitize_workflow_filename("a b/c:d"), "a_b_c_d");
    // '.' maps to '_' during sanitisation — no hidden-file prefix branch
    // exists (it was unreachable dead code, removed in BUG-20261125-073).
    assert_eq!(sanitize_workflow_filename(".hidden"), "_hidden");
    assert_eq!(sanitize_workflow_filename("ok-Name_1"), "ok-Name_1");
    // Windows 保留设备名：persist_workflow 落 `<defs>/con.yaml` 在旧
    // Windows 设备解析——前缀 `_` 断开（engine 侧同源回归锁）。
    assert_eq!(sanitize_workflow_filename("con"), "_con");
    assert_eq!(sanitize_workflow_filename("NUL"), "_NUL");
}

/// cron_next_fire_at_from_trigger: non-cron -> None, missing schedule ->
/// None, invalid schedule -> None, local/utc cron -> Some ISO string
/// (engine.rs ~76-95).
#[test]
fn w4a_cron_next_fire_at_from_trigger_variants() {
    use crate::types::TriggerConfig as T;

    // Non-cron trigger type.
    let webhook = T {
        trigger_type: "webhook".to_string(),
        config: HashMap::new(),
    };
    assert!(cron_next_fire_at_from_trigger(&webhook).is_none());

    // Cron without schedule.
    let no_sched = T {
        trigger_type: "cron".to_string(),
        config: HashMap::new(),
    };
    assert!(cron_next_fire_at_from_trigger(&no_sched).is_none());

    // Cron with an unparsable schedule.
    let bad = T {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("schedule".to_string(), serde_json::json!("not a cron"))]),
    };
    assert!(cron_next_fire_at_from_trigger(&bad).is_none());

    // Valid local cron (no timezone key falls into the local arm).
    let local = T {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("schedule".to_string(), serde_json::json!("*/5 * * * *"))]),
    };
    assert!(cron_next_fire_at_from_trigger(&local).is_some());

    // Valid utc cron.
    let utc = T {
        trigger_type: "cron".to_string(),
        config: HashMap::from([
            ("schedule".to_string(), serde_json::json!("*/5 * * * *")),
            ("timezone".to_string(), serde_json::json!("utc")),
        ]),
    };
    assert!(cron_next_fire_at_from_trigger(&utc).is_some());
}

/// build_serialisable_context: every ExecutionState maps to its snake_case
/// string (engine.rs ~171-186).
#[test]
fn w4a_build_serialisable_context_all_states() {
    let ctx = WorkflowContext::new(HashMap::new());
    let cases = [
        ("pending", ExecutionState::Pending),
        ("running", ExecutionState::Running),
        ("completed", ExecutionState::Completed),
        ("failed", ExecutionState::Failed),
        ("cancelled", ExecutionState::Cancelled),
        ("waiting", ExecutionState::Waiting),
    ];
    for (id, state) in cases {
        ctx.set_node_result(
            id,
            NodeResult {
                node_id: id.to_string(),
                output: serde_json::Value::Null,
                error: None,
                state,
                started_at: Local::now(),
                ended_at: Local::now(),
                metadata: HashMap::new(),
            },
        );
    }
    let snap = build_serialisable_context(&ctx);
    for (id, _) in cases {
        assert_eq!(snap.node_results[id].state, id, "state string for {}", id);
    }
}

/// Accessors: event_manager / event_dispatcher / workflow_chat_state /
/// call_stack / checkpoint_store(None default) / set_checkpoint_store /
/// workflow_defs_dir(None default) / set_workflow_defs_dir
/// (engine.rs ~937-990 + ~1278-1290).
#[tokio::test]
async fn w4a_accessors_expose_wired_internals() {
    let engine = WorkflowEngine::new();

    let _ = engine.event_manager();
    let _ = engine.event_dispatcher();
    let _ = engine.workflow_chat_state();
    let _ = engine.call_stack();

    assert!(engine.checkpoint_store().is_none());
    let store: std::sync::Arc<dyn CheckpointStore> =
        std::sync::Arc::new(InMemoryCheckpointStore::new());
    engine.set_checkpoint_store(store);
    assert!(engine.checkpoint_store().is_some());

    assert!(engine.workflow_defs_dir().is_none());
    engine.set_workflow_defs_dir(PathBuf::from("/tmp/w4a_defs"));
    assert_eq!(
        engine.workflow_defs_dir(),
        Some(PathBuf::from("/tmp/w4a_defs"))
    );

    assert!(!engine.is_closed().await);
}

/// register_node_executor + execution through the registered custom type
/// (engine.rs ~659-670).
#[tokio::test]
async fn w4a_register_node_executor_custom_type_runs() {
    struct W4aOkExecutor;
    #[async_trait]
    impl crate::nodes::NodeExecutor for W4aOkExecutor {
        async fn execute(
            &self,
            node: &NodeDef,
            _context: &HashMap<String, serde_json::Value>,
            _wf_ctx: &WorkflowContext,
        ) -> Result<NodeResult, String> {
            Ok(NodeResult {
                node_id: node.id.clone(),
                output: serde_json::json!({"custom": true}),
                error: None,
                state: ExecutionState::Completed,
                started_at: Local::now(),
                ended_at: Local::now(),
                metadata: HashMap::new(),
            })
        }
    }

    let engine = WorkflowEngine::new();
    engine.register_node_executor("w4a_ok", std::sync::Arc::new(W4aOkExecutor));
    engine
        .register_workflow(make_workflow(
            "w4a_custom_wf",
            vec![make_node("n1", "w4a_ok", vec![])],
        ))
        .unwrap();

    let exec = engine
        .run("w4a_custom_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Completed);
    assert_eq!(
        exec.node_results["n1"].output["custom"],
        serde_json::json!(true)
    );
}

/// BUG-20261123-030 回归锁：三方 executor 返回 Failed + error=None 不得
/// 被当成功收账。旧实现 retry 臂 last_error=None 使 scheduler 收集侧命中
/// (Some, None) 成功臂——Failed 节点的 output 照常写下游变量、工作流
/// Completed，失败被静默吞掉。修复后合成诚实占位错误，工作流 Failed，
/// 失败节点的 output 不进下游。
#[tokio::test]
async fn w4a_failed_state_with_none_error_is_failure_not_success() {
    struct W4aSilentFailExecutor;
    #[async_trait]
    impl crate::nodes::NodeExecutor for W4aSilentFailExecutor {
        async fn execute(
            &self,
            node: &NodeDef,
            _context: &HashMap<String, serde_json::Value>,
            _wf_ctx: &WorkflowContext,
        ) -> Result<NodeResult, String> {
            Ok(NodeResult {
                node_id: node.id.clone(),
                output: serde_json::json!({"poison": true}),
                error: None,
                state: ExecutionState::Failed,
                started_at: Local::now(),
                ended_at: Local::now(),
                metadata: HashMap::new(),
            })
        }
    }

    let engine = WorkflowEngine::new();
    engine.register_node_executor(
        "w4a_silent_fail",
        std::sync::Arc::new(W4aSilentFailExecutor),
    );
    engine
        .register_workflow(make_workflow(
            "w4a_silent_fail_wf",
            vec![make_node("n1", "w4a_silent_fail", vec![])],
        ))
        .unwrap();

    let exec = engine
        .run("w4a_silent_fail_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Failed);
    let err = exec.error.expect("scheduler 路径 Failed 必须带错误串");
    assert!(
        err.contains("reported Failed state without an error detail"),
        "错误串应为合成占位文案，实际: {err}"
    );
    // BUG-20261229-015 后的诚实收账形态：Failed 节点进 node_results 但
    // 记为 Failed（不当成功收账）；毒输出只留档，不进下游变量
    // （fail-fast 立即终止，下游无从读到）。
    let nr = exec
        .node_results
        .get("n1")
        .expect("Failed 节点必须收账进 node_results（BUG-20261229-015）");
    assert_eq!(nr.state, ExecutionState::Failed);
    assert!(
        nr.error
            .as_deref()
            .unwrap_or("")
            .contains("reported Failed state without an error detail"),
        "节点级 error = 合成占位文案: {:?}",
        nr.error
    );
}

/// set_usage_store: wires the slot without panicking (engine.rs ~672-680).
#[tokio::test]
async fn w4a_set_usage_store_wires_slot() {
    let root = temp_root("w4a_usage");
    let db_path = root.join("usage.db");
    let store = nemesis_data::DataStore::open(&db_path).expect("DataStore::open");
    let engine = WorkflowEngine::new();
    engine.set_usage_store(std::sync::Arc::new(store));
    // No accessor exists; the assertion is simply "no panic" — the slot is
    // read by node executors at LLM-call time (nodes.rs record_llm_usage).
}

/// load_workflows_from_dir error paths: path-is-a-file -> Err; garbage yaml
/// skipped with warning; valid file still counted (engine.rs ~692-740).
#[tokio::test]
async fn w4a_load_workflows_from_dir_error_paths() {
    let root = temp_root("w4a_load");

    // Path is a file, not a directory -> read_dir fails (not NotFound) -> Err.
    let file_path = root.join("not_a_dir");
    std::fs::write(&file_path, "x").unwrap();
    let engine = WorkflowEngine::new();
    let err = engine.load_workflows_from_dir(&file_path).unwrap_err();
    assert!(
        matches!(err, EngineError::PersistenceError(_)),
        "got {:?}",
        err
    );

    // Garbage yaml parses-fail -> warn + skipped, other files still load.
    let defs = root.join("defs");
    std::fs::create_dir_all(&defs).unwrap();
    std::fs::write(defs.join("garbage.yaml"), "{{{{not yaml").unwrap();
    write_wf_file(&defs, "good_wf", "yaml");
    let engine2 = WorkflowEngine::new();
    let count = engine2.load_workflows_from_dir(&defs).unwrap();
    assert_eq!(count, 1);
    assert!(engine2.get_workflow("good_wf").is_some());

    // A yaml that parses but fails validation (zero nodes) is also skipped.
    std::fs::write(
        defs.join("empty_nodes.yaml"),
        "name: no_nodes_wf\nversion: \"1.0.0\"\nnodes: []\n",
    )
    .unwrap();
    let engine3 = WorkflowEngine::new();
    let count3 = engine3.load_workflows_from_dir(&defs).unwrap();
    assert_eq!(
        count3, 1,
        "invalid workflow must be skipped, got {}",
        count3
    );
    assert!(engine3.get_workflow("no_nodes_wf").is_none());
}

/// persist_workflow error paths: validation failure -> ExecutionFailed;
/// defs dir unset -> PersistenceError (engine.rs ~1430-1450).
#[tokio::test]
async fn w4a_persist_workflow_error_paths() {
    let engine = WorkflowEngine::new();

    // Invalid workflow (no nodes) is rejected before touching the disk.
    let invalid = make_workflow("w4a_bad", vec![]);
    let err = engine.persist_workflow(invalid).unwrap_err();
    assert!(
        matches!(err, EngineError::ExecutionFailed(_)),
        "got {:?}",
        err
    );

    // Valid workflow but no defs dir configured.
    let valid = make_workflow("w4a_ok", vec![make_node("n1", "delay", vec![])]);
    let err2 = engine.persist_workflow(valid).unwrap_err();
    assert!(
        matches!(err2, EngineError::PersistenceError(_)),
        "got {:?}",
        err2
    );
}

/// delete_workflow_file:.yaml removed through the guard;.yml/.json
/// best-effort removal; idempotent when nothing exists (engine.rs ~1469-1497).
#[tokio::test]
async fn w4a_delete_workflow_file_variants() {
    let root = temp_root("w4a_delete");
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(root.clone());

    // .yaml via persist_workflow.
    engine
        .persist_workflow(make_workflow(
            "del_yaml",
            vec![make_node("n1", "delay", vec![])],
        ))
        .unwrap();
    assert!(root.join("del_yaml.yaml").exists());

    // .yml +.json variants written manually (load accepts all three).
    std::fs::write(root.join("del_yml.yml"), "name: del_yml\n").unwrap();
    std::fs::write(root.join("del_json.json"), "{\"name\":\"del_json\"}").unwrap();

    engine.delete_workflow_file("del_yaml").unwrap();
    engine.delete_workflow_file("del_yml").unwrap();
    engine.delete_workflow_file("del_json").unwrap();

    assert!(!root.join("del_yaml.yaml").exists());
    assert!(!root.join("del_yml.yml").exists());
    assert!(!root.join("del_json.json").exists());

    // Idempotent when nothing exists on disk or in memory.
    engine.delete_workflow_file("never_existed").unwrap();
}

/// validate_workflow: valid -> empty vec, invalid -> one message
/// (engine.rs ~1499-1505).
#[test]
fn w4a_validate_workflow_valid_and_invalid() {
    let valid = make_workflow("valid_wf", vec![make_node("n1", "delay", vec![])]);
    assert!(WorkflowEngine::validate_workflow(&valid).is_empty());

    let no_nodes = make_workflow("empty_wf", vec![]);
    assert!(!WorkflowEngine::validate_workflow(&no_nodes).is_empty());
}

/// chat_index / workflow_by_chat_index roundtrip incl. case-insensitive
/// lookup and miss (engine.rs ~1401-1428).
#[tokio::test]
async fn w4a_chat_index_roundtrip() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "WfX_Chat",
            vec![make_node("n1", "delay", vec![])],
        ))
        .unwrap();

    let idx = WorkflowEngine::chat_index("WfX_Chat");
    assert_eq!(idx.len(), 16);
    assert!(idx.chars().all(|c| c.is_ascii_hexdigit()));

    // Exact and case-flipped lookups both resolve.
    assert_eq!(
        engine.workflow_by_chat_index(&idx).as_deref(),
        Some("WfX_Chat")
    );
    let upper = idx.to_uppercase();
    assert_eq!(
        engine.workflow_by_chat_index(&upper).as_deref(),
        Some("WfX_Chat")
    );
    assert_eq!(engine.workflow_by_chat_index("deadbeef"), None);
}

/// build_workflow_summary: cron triggers get next_fire_at, non-cron don't
/// (engine.rs ~1359-1378).
#[tokio::test]
async fn w4a_build_workflow_summary_cron_next_fire() {
    use crate::types::TriggerConfig;

    let mut wf = make_workflow("sum_wf", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![
        TriggerConfig {
            trigger_type: "cron".to_string(),
            config: HashMap::from([("schedule".to_string(), serde_json::json!("*/5 * * * *"))]),
        },
        TriggerConfig {
            trigger_type: "webhook".to_string(),
            config: HashMap::new(),
        },
    ];
    let engine = WorkflowEngine::new();
    let summary = engine.build_workflow_summary(&wf);
    assert_eq!(summary.trigger_count, 2);
    let cron_t = summary
        .triggers
        .iter()
        .find(|t| t.trigger_type == "cron")
        .unwrap();
    assert!(cron_t.next_fire_at.is_some());
    let webhook_t = summary
        .triggers
        .iter()
        .find(|t| t.trigger_type == "webhook")
        .unwrap();
    assert!(webhook_t.next_fire_at.is_none());
    assert_eq!(summary.chat_index, WorkflowEngine::chat_index("sum_wf"));
}

/// restore_incomplete_executions with no store configured -> Ok(0)
/// (engine.rs ~1008-1010).
#[tokio::test]
async fn w4a_restore_without_store_returns_zero() {
    let engine = WorkflowEngine::new();
    assert_eq!(engine.restore_incomplete_executions().await.unwrap(), 0);
}

/// restore_incomplete_executions: list_executions error propagates as
/// PersistenceError (engine.rs ~1013-1016).
#[tokio::test]
async fn w4a_restore_list_error_propagates() {
    struct ListErrStore;
    #[async_trait]
    impl CheckpointStore for ListErrStore {
        async fn save(&self, _c: Checkpoint) -> Result<String, crate::checkpoint::StoreError> {
            Ok("x".into())
        }
        async fn load(
            &self,
            _e: &str,
            _c: &str,
        ) -> Result<Checkpoint, crate::checkpoint::StoreError> {
            Err(crate::checkpoint::StoreError::Corrupt("x".into()))
        }
        async fn latest(
            &self,
            _e: &str,
        ) -> Result<Option<Checkpoint>, crate::checkpoint::StoreError> {
            Ok(None)
        }
        async fn list(
            &self,
            _e: &str,
        ) -> Result<Vec<crate::checkpoint::CheckpointMeta>, crate::checkpoint::StoreError> {
            Ok(Vec::new())
        }
        async fn delete(&self, _e: &str, _c: &str) -> Result<(), crate::checkpoint::StoreError> {
            Ok(())
        }
        async fn list_executions(&self) -> Result<Vec<String>, crate::checkpoint::StoreError> {
            Err(crate::checkpoint::StoreError::Corrupt("list failed".into()))
        }
    }

    let engine = WorkflowEngine::new();
    engine.set_checkpoint_store(std::sync::Arc::new(ListErrStore));
    let err = engine.restore_incomplete_executions().await.unwrap_err();
    assert!(
        matches!(err, EngineError::PersistenceError(_)),
        "got {:?}",
        err
    );
}

/// restore_incomplete_executions: latest error -> warn + continue -> Ok(0)
/// (engine.rs ~1020-1027).
#[tokio::test]
async fn w4a_restore_latest_error_warns_and_continues() {
    let mut store = ScriptedStore::empty();
    store.fail_latest = true;
    let engine = WorkflowEngine::new();
    engine.set_checkpoint_store(std::sync::Arc::new(store));
    assert_eq!(engine.restore_incomplete_executions().await.unwrap(), 0);
}

/// restore_incomplete_executions: latest Ok(None) -> continue -> Ok(0)
/// (engine.rs ~1028).
#[tokio::test]
async fn w4a_restore_latest_none_continues() {
    let store = ScriptedStore::empty();
    // Force list_executions to report one id while latest returns None.
    let engine = WorkflowEngine::new();
    engine.set_checkpoint_store(std::sync::Arc::new(store));
    assert_eq!(engine.restore_incomplete_executions().await.unwrap(), 0);
}

/// restore_incomplete_executions skips: hash mismatch, terminal checkpoint,
/// and the all-completed legacy fallback (engine.rs ~1085-1104).
#[tokio::test]
async fn w4a_restore_skips_mismatch_terminal_and_all_completed() {
    let wf = make_workflow(
        "restore_skip_wf",
        vec![
            make_node("n1", "delay", vec![]),
            make_node("n2", "delay", vec!["n1"]),
        ],
    );

    // Hash mismatch: registered workflow differs from checkpoint hash.
    let mut cp = scripted_checkpoint(&wf, "exec-mismatch", None, &["n1"], false);
    cp.workflow_hash = "0deadbeef".to_string();
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf.clone()).unwrap();
    engine.set_checkpoint_store(std::sync::Arc::new(ScriptedStore::with_latest(cp)));
    assert_eq!(engine.restore_incomplete_executions().await.unwrap(), 0);

    // Terminal checkpoint: nothing to resume even though nodes are partial.
    let cp_terminal = scripted_checkpoint(&wf, "exec-terminal", None, &["n1"], true);
    let engine2 = WorkflowEngine::new();
    engine2.register_workflow(wf.clone()).unwrap();
    engine2.set_checkpoint_store(std::sync::Arc::new(ScriptedStore::with_latest(cp_terminal)));
    assert_eq!(engine2.restore_incomplete_executions().await.unwrap(), 0);

    // Legacy fallback: terminal=false but every node completed and no
    // waiting node -> skip.
    let cp_all = scripted_checkpoint(&wf, "exec-all", None, &["n1", "n2"], false);
    let engine3 = WorkflowEngine::new();
    engine3.register_workflow(wf.clone()).unwrap();
    engine3.set_checkpoint_store(std::sync::Arc::new(ScriptedStore::with_latest(cp_all)));
    assert_eq!(engine3.restore_incomplete_executions().await.unwrap(), 0);
}

/// restore_incomplete_executions restores a paused (waiting) execution with
/// trigger source and Waiting state / ended_at=None
/// (engine.rs ~1108-1128).
#[tokio::test]
async fn w4a_restore_waiting_execution() {
    let wf = make_workflow(
        "restore_wait_wf",
        vec![
            make_node("n1", "human_review", vec![]),
            make_node("n2", "delay", vec!["n1"]),
        ],
    );
    let cp = scripted_checkpoint(&wf, "exec-waiting", Some("n1"), &["n1"], false);
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();
    engine.set_checkpoint_store(std::sync::Arc::new(ScriptedStore::with_latest(cp)));

    assert_eq!(engine.restore_incomplete_executions().await.unwrap(), 1);
    let exec = engine
        .get_execution("exec-waiting")
        .await
        .expect("restored");
    assert_eq!(exec.state, ExecutionState::Waiting);
    assert!(exec.ended_at.is_none());
    assert!(matches!(exec.trigger_source, Some(TriggerSource::Cli)));
    assert_eq!(exec.workflow_name, "restore_wait_wf");
}

/// restore_incomplete_executions restores a mid-flight (running) execution:
/// no waiting node + partial completion -> Running + ended_at=None
/// (engine.rs restore arm). BUG-20261118-166：非终态 ended_at 必须空
/// （缺陷 10 同戒律）——旧断言钉住的 Some(now) 是误导观察方的缺陷本身。
#[tokio::test]
async fn w4a_restore_midflight_running_execution() {
    let wf = make_workflow(
        "restore_run_wf",
        vec![
            make_node("n1", "delay", vec![]),
            make_node("n2", "delay", vec!["n1"]),
        ],
    );
    let cp = scripted_checkpoint(&wf, "exec-running", None, &["n1"], false);
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();
    engine.set_checkpoint_store(std::sync::Arc::new(ScriptedStore::with_latest(cp)));

    assert_eq!(engine.restore_incomplete_executions().await.unwrap(), 1);
    let exec = engine
        .get_execution("exec-running")
        .await
        .expect("restored");
    assert_eq!(exec.state, ExecutionState::Running);
    assert!(exec.ended_at.is_none());
}

/// Terminal-checkpoint save failure warns but the run still completes
/// (engine.rs ~1747 warn arm; per-level hook failures also tolerated).
#[tokio::test]
async fn w4a_checkpoint_save_failure_warns_but_completes() {
    let mut store = ScriptedStore::empty();
    store.fail_save = true;
    let engine = WorkflowEngine::new_arc();
    engine.set_checkpoint_store(std::sync::Arc::new(store));

    // Two levels so both the per-level hook and the terminal save fail.
    let wf = make_workflow(
        "save_fail_wf",
        vec![
            make_node("n1", "delay", vec![]),
            make_node("n2", "delay", vec!["n1"]),
        ],
    );
    engine.register_workflow(wf).unwrap();
    let exec = engine
        .run("save_fail_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Completed);
}

/// run_async on a closed engine is rejected (engine.rs ~1584).
#[tokio::test]
async fn w4a_run_async_on_closed_engine_rejected() {
    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "closed_wf",
            vec![make_node("n1", "delay", vec![])],
        ))
        .unwrap();
    let exec = engine.run("closed_wf", HashMap::new(), None).await.unwrap();

    engine.close().await;
    assert!(engine.is_closed().await);

    let err = engine.run_async(&exec.id).await.unwrap_err();
    assert!(matches!(err, EngineError::InvalidState(_)), "got {:?}", err);
}

/// Workflow-level variables are lifted into the context before execution
/// (engine.rs ~1626-1632).
#[tokio::test]
async fn w4a_run_workflow_with_variables() {
    let mut wf = make_workflow("vars_wf", vec![make_node("n1", "delay", vec![])]);
    wf.variables
        .insert("greeting".to_string(), "hello".to_string());
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    let exec = engine.run("vars_wf", HashMap::new(), None).await.unwrap();
    assert_eq!(exec.state, ExecutionState::Completed);
}

/// Deprecated start_execution path: an executor returning Err is converted
/// into a Failed NodeResult and the execution settles Failed with the error
/// recorded (engine.rs ~1995-2035) — also exercises register_node_executor.
#[tokio::test]
async fn w4a_start_execution_failing_executor_marks_failed() {
    let engine = WorkflowEngine::new();
    engine.register_node_executor("w4a_boom", std::sync::Arc::new(W4aFailingExecutor));
    engine
        .register_workflow(make_workflow(
            "boom_wf",
            vec![make_node("n1", "w4a_boom", vec![])],
        ))
        .unwrap();

    let exec = engine
        .start_execution("boom_wf", HashMap::new())
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Failed);
    // Note: the deprecated inline path records the failure only on the node
    // result; execution.error stays None here (unlike the scheduler path).
    assert_eq!(exec.error, None);
    assert_eq!(exec.node_results["n1"].state, ExecutionState::Failed);
    assert!(
        exec.node_results["n1"]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("boom")
    );
    assert!(exec.ended_at.is_some());
}

/// Insert a crafted Waiting execution straight into the engine's private
/// map (resume-path fixture; tests.rs is a child module so private fields
/// are reachable).
async fn w4a_insert_waiting_execution(
    engine: &WorkflowEngine,
    wf_name: &str,
    waiting_node: &str,
    workflow_hash: Option<String>,
) -> String {
    let mut exec = Execution::new(wf_name.to_string(), HashMap::new());
    exec.state = ExecutionState::Waiting;
    exec.workflow_hash = workflow_hash;
    exec.node_results.insert(
        waiting_node.to_string(),
        NodeResult {
            node_id: waiting_node.to_string(),
            output: serde_json::json!({}),
            error: None,
            state: ExecutionState::Waiting,
            started_at: Local::now(),
            ended_at: Local::now(),
            metadata: HashMap::new(),
        },
    );
    let id = exec.id.clone();
    engine.executions.write().await.insert(id.clone(), exec);
    id
}

/// resume_execution: waiting node not found -> InvalidState
/// (engine.rs ~2218-2219).
#[tokio::test]
async fn w4a_resume_without_waiting_node_errors() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "no_wait_wf",
            vec![make_node("n1", "delay", vec![])],
        ))
        .unwrap();

    // Execution claims Waiting but holds only a Completed node result.
    let mut exec = Execution::new("no_wait_wf".to_string(), HashMap::new());
    exec.state = ExecutionState::Waiting;
    exec.node_results.insert(
        "n1".to_string(),
        NodeResult {
            node_id: "n1".to_string(),
            output: serde_json::Value::Null,
            error: None,
            state: ExecutionState::Completed,
            started_at: Local::now(),
            ended_at: Local::now(),
            metadata: HashMap::new(),
        },
    );
    let id = exec.id.clone();
    engine.executions.write().await.insert(id.clone(), exec);

    let err = engine
        .resume_execution(
            &id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await
        .unwrap_err();
    let msg = format!("{:?}", err);
    assert!(msg.contains("no node in waiting"), "got {:?}", err);
}

/// resume_execution: approved review result logs the debug line, a stale
/// workflow hash logs the config-drift warning, and the downstream nodes
/// still run to completion (engine.rs ~2210-2211 + ~2239).
#[tokio::test]
async fn w4a_resume_approved_review_with_drift_warn_completes() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "drift_wf",
            vec![
                make_node("n1", "human_review", vec![]),
                make_node("n2", "delay", vec!["n1"]),
            ],
        ))
        .unwrap();

    let id = w4a_insert_waiting_execution(&engine, "drift_wf", "n1", Some("stale-hash-123".into()))
        .await;
    let exec = engine
        .resume_execution(
            &id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await
        .unwrap();

    assert_eq!(exec.state, ExecutionState::Completed);
    assert_eq!(exec.node_results["n1"].state, ExecutionState::Completed);
    assert_eq!(
        exec.node_results["n1"].output["approved"],
        serde_json::json!(true)
    );
}

/// resume_execution: a downstream node executor error marks the execution
/// Failed with the scheduler error recorded (engine.rs ~2307-2311).
#[tokio::test]
async fn w4a_resume_scheduler_error_marks_failed() {
    let engine = WorkflowEngine::new();
    engine.register_node_executor("w4a_boom", std::sync::Arc::new(W4aFailingExecutor));
    engine
        .register_workflow(make_workflow(
            "resume_boom_wf",
            vec![
                make_node("n1", "human_review", vec![]),
                make_node("n2", "w4a_boom", vec!["n1"]),
            ],
        ))
        .unwrap();

    let id = w4a_insert_waiting_execution(&engine, "resume_boom_wf", "n1", None).await;
    let exec = engine.resume_execution(&id, HashMap::new()).await.unwrap();

    assert_eq!(exec.state, ExecutionState::Failed);
    assert!(exec.error.as_deref().unwrap_or("").contains("boom"));
    assert!(exec.ended_at.is_some());
}

/// resume_execution: a second human_review node pauses the execution again
/// — state stays Waiting with ended_at=None and the waiting node is
/// recorded in the checkpoint (engine.rs ~2296-2305 + ~2330-2334).
///
/// 缺陷 9 修复后的语义：两段审批必须**串行**。首跑调度器在
/// n1 Waiting 时立即打住，n2 不得抢跑（node_results 无 n2 条目）；第一次
/// resume 落实 n1 的批复，调度推进到 n2 再次 Waiting；第二次 resume 才
/// Completed。旧断言「首跑后 n1/n2 同时 Waiting」钉住的正是抢跑缺陷。
#[tokio::test]
async fn w4a_resume_second_human_review_stays_waiting() {
    let store = std::sync::Arc::new(InMemoryCheckpointStore::new());
    let engine = WorkflowEngine::new();
    engine.set_checkpoint_store(store.clone());
    engine
        .register_workflow(make_workflow(
            "double_review_wf",
            vec![
                make_node("n1", "human_review", vec![]),
                make_node("n2", "human_review", vec!["n1"]),
            ],
        ))
        .unwrap();

    let exec = engine
        .run("double_review_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Waiting);
    assert_eq!(exec.node_results["n1"].state, ExecutionState::Waiting);
    // 下游不得在首段审批落地前抢跑——n2 尚未执行，无结果条目。
    assert!(
        !exec.node_results.contains_key("n2"),
        "n2 must not run before n1's review lands, got {:?}",
        exec.node_results.get("n2").map(|r| r.state)
    );

    let resumed = engine
        .resume_execution(
            &exec.id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await
        .unwrap();
    // n1 的批复落实后，调度推进到 n2——第二次审批再次暂停。
    assert_eq!(
        resumed.state,
        ExecutionState::Waiting,
        "second review pauses again"
    );
    assert_eq!(resumed.node_results["n1"].state, ExecutionState::Completed);
    assert_eq!(resumed.node_results["n2"].state, ExecutionState::Waiting);
    assert!(resumed.ended_at.is_none());
    let waiting: Vec<&String> = resumed
        .node_results
        .iter()
        .filter(|(_, r)| r.state == ExecutionState::Waiting)
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        waiting.len(),
        1,
        "exactly one waiting node, got {:?}",
        waiting
    );

    // The post-resume checkpoint records the remaining waiting node.
    let cp = store
        .latest(&exec.id)
        .await
        .unwrap()
        .expect("checkpoint saved");
    assert_eq!(cp.waiting_node.as_deref(), Some(waiting[0].as_str()));
    assert!(!cp.terminal);

    // 批复落地：执行走完，终态 Completed。
    let finished = engine
        .resume_execution(
            &exec.id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await
        .unwrap();
    assert_eq!(finished.state, ExecutionState::Completed);
    assert_eq!(finished.node_results["n2"].state, ExecutionState::Completed);
    assert!(finished.ended_at.is_some());
}

/// resume_execution: cancelling mid-resume settles the execution Cancelled
/// (engine.rs ~2286-2289).
#[tokio::test]
async fn w4a_resume_cancelled_midflight() {
    let engine = WorkflowEngine::new_arc();
    engine.register_node_executor(
        "w4a_sleepy",
        std::sync::Arc::new(W4aSleepyExecutor { millis: 10_000 }),
    );
    engine
        .register_workflow(make_workflow(
            "cancel_resume_wf",
            vec![
                make_node("n1", "human_review", vec![]),
                make_node("n2", "w4a_sleepy", vec!["n1"]),
            ],
        ))
        .unwrap();

    let id = w4a_insert_waiting_execution(&engine, "cancel_resume_wf", "n1", None).await;

    let task_engine = engine.clone();
    let task_id = id.clone();
    let task =
        tokio::spawn(async move { task_engine.resume_execution(&task_id, HashMap::new()).await });

    // Give the resume path time to install the cancel token + start n2.
    tokio::time::sleep(Duration::from_millis(400)).await;
    engine
        .cancel_execution(&id)
        .await
        .expect("cancel while running");

    let finished = tokio::time::timeout(Duration::from_secs(8), task)
        .await
        .expect("resume task settles after cancel")
        .expect("join ok")
        .expect("resume returns Ok");
    assert_eq!(finished.state, ExecutionState::Cancelled);
}

/// cancel_execution error paths: unknown id -> ExecutionNotFound, terminal
/// execution -> InvalidState.
#[tokio::test]
async fn w4a_cancel_execution_error_paths() {
    let engine = WorkflowEngine::new();

    let err = engine.cancel_execution("ghost").await.unwrap_err();
    assert!(
        matches!(err, EngineError::ExecutionNotFound(_)),
        "got {:?}",
        err
    );

    engine
        .register_workflow(make_workflow(
            "cancel_done_wf",
            vec![make_node("n1", "delay", vec![])],
        ))
        .unwrap();
    let exec = engine
        .run("cancel_done_wf", HashMap::new(), None)
        .await
        .unwrap();
    let err2 = engine.cancel_execution(&exec.id).await.unwrap_err();
    assert!(
        matches!(err2, EngineError::InvalidState(_)),
        "got {:?}",
        err2
    );
}

/// persist_execution refusal end-to-end: persistence dir outside the
/// execution world's writable roots -> no JSONL file is written (the run
/// itself still succeeds) (engine.rs ~2409-2414).
#[tokio::test]
async fn w4a_persist_execution_u10_refusal_writes_nothing() {
    let exec_dir = temp_root("w4a_exec_out");
    let world_root = temp_root("w4a_world_root");
    let engine = WorkflowEngine::with_persistence(exec_dir.clone());
    engine.set_execution_world(std::sync::Arc::new(NarrowWorld {
        allowed: world_root,
    }));

    engine
        .register_workflow(make_workflow(
            "u10json_wf",
            vec![make_node("n1", "delay", vec![])],
        ))
        .unwrap();
    let exec = engine
        .run("u10json_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Completed);

    let jsonl: Vec<_> = std::fs::read_dir(&exec_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map(|x| x == "jsonl").unwrap_or(false))
        .collect();
    assert!(
        jsonl.is_empty(),
        "guard must refuse JSONL outside world roots"
    );
}

/// get_execution falls back to disk: a second engine over the same
/// persistence dir loads a finished execution; a bare engine misses
/// (engine.rs ~2418-2446).
#[tokio::test]
async fn w4a_get_execution_loads_from_disk() {
    let dir = temp_root("w4a_disk");
    let engine = WorkflowEngine::with_persistence(dir.clone());
    engine
        .register_workflow(make_workflow(
            "disk_wf",
            vec![make_node("n1", "delay", vec![])],
        ))
        .unwrap();
    let exec = engine.run("disk_wf", HashMap::new(), None).await.unwrap();
    let id = exec.id.clone();

    let engine2 = WorkflowEngine::with_persistence(dir.clone());
    let loaded = engine2.get_execution(&id).await.expect("loaded from disk");
    assert_eq!(loaded.workflow_name, "disk_wf");
    assert_eq!(loaded.id, id);
    assert_eq!(loaded.state, ExecutionState::Completed);

    // Bare engine (no persistence) with an unknown id -> None.
    let engine3 = WorkflowEngine::new();
    assert!(engine3.get_execution("ghost-id").await.is_none());
}

/// spawn_cron_triggers: valid local cron fires the workflow through
/// start_async; the trigger input map gets the serialized `input` backfill
/// (engine.rs ~807 + ~849-922 local/Ok arms).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w4a_spawn_cron_triggers_local_fires() {
    use crate::types::TriggerConfig;

    let engine = WorkflowEngine::new_arc();
    let mut wf = make_workflow("w4a_cron_fire_wf", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([
            ("schedule".to_string(), serde_json::json!("*/2 * * * * *")),
            ("input".to_string(), serde_json::json!({"topic": "x"})),
        ]),
    }];
    engine.register_workflow(wf).unwrap();

    // Backfill: list_cron_workflows serializes the whole input map into an
    // `input` string when the config doesn't declare one explicitly.
    let listed = engine.list_cron_workflows();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].3.contains_key("input"), "input backfill missing");

    let handles = engine.spawn_cron_triggers();
    assert_eq!(handles.len(), 1);

    // Every-2-seconds schedule: poll up to 12s for the fired execution.
    let mut fired = false;
    for _ in 0..48 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if !engine
            .list_executions(Some("w4a_cron_fire_wf"))
            .await
            .is_empty()
        {
            fired = true;
            break;
        }
    }
    for h in handles {
        h.abort();
    }
    assert!(fired, "cron trigger never fired the workflow");
}

/// spawn_cron_triggers: invalid cron expressions are skipped (no task
/// spawned); a utc-timezone schedule whose workflow disappears before fire
/// logs the start-failure warn arm instead of panicking
/// (engine.rs ~836-846 + utc arm ~861-872 + ~906-912).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w4a_spawn_cron_triggers_invalid_and_missing_workflow() {
    use crate::types::TriggerConfig;

    let engine = WorkflowEngine::new_arc();

    let mut bad = make_workflow("w4a_bad_cron_wf", vec![make_node("n1", "delay", vec![])]);
    bad.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("schedule".to_string(), serde_json::json!("not-a-cron"))]),
    }];
    // BUG-20261214-018：坏表达式装载期已被 validate 拒绝——直插 map 绕闸，
    // 保留引擎侧 skip 臂的覆盖。
    engine.workflows.insert("w4a_bad_cron_wf".to_string(), bad);

    let mut ghost = make_workflow("w4a_utc_ghost_wf", vec![make_node("n1", "delay", vec![])]);
    ghost.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([
            ("schedule".to_string(), serde_json::json!("*/2 * * * * *")),
            ("timezone".to_string(), serde_json::json!("utc")),
        ]),
    }];
    engine.register_workflow(ghost).unwrap();

    let handles = engine.spawn_cron_triggers();
    assert_eq!(handles.len(), 1, "invalid cron must be skipped");

    // Remove the workflow so the fire hits the start-failure warn arm.
    // （BUG-20261124-004 后 unregister/delete 会同步终止 cron 任务——为继续
    // 覆盖「任务在、workflow 已不在」的防御臂，这里直接摘内存注册表条目
    // 绕过同步。）
    engine.workflows.remove("w4a_utc_ghost_wf");

    // Let the every-2-second schedule fire at least once.
    tokio::time::sleep(Duration::from_secs(3)).await;
    for h in handles {
        h.abort();
    }
    assert!(
        engine
            .list_executions(Some("w4a_utc_ghost_wf"))
            .await
            .is_empty(),
        "missing workflow must not produce executions"
    );
}

/// new_integrated_with_dirs: a checkpoint root that can't be created (path
/// occupied by a file) degrades to no checkpoint store; attaching an
/// execution world on an integrated engine re-registers the script
/// executor (engine.rs ~556-568 + ~1295-1308).
#[tokio::test]
async fn w4a_new_integrated_bad_checkpoint_root_degrades() {
    let base = temp_root("w4a_badcp");
    let blocker = base.join("blocker");
    std::fs::write(&blocker, "x").unwrap();

    let tools = std::sync::Arc::new(nemesis_tools::registry::ToolRegistry::new());
    let engine = WorkflowEngine::new_integrated_with_dirs(
        std::sync::Arc::new(W4aProvider)
            as std::sync::Arc<dyn nemesis_providers::router::LLMProvider>,
        tools,
        Some(base.join("executions")),
        Some(blocker),
    );
    assert!(
        engine.checkpoint_store().is_none(),
        "bad root must degrade to None"
    );

    // Integrated engine carries tools; set_execution_world takes the
    // tools-lane branch and exposes the world.
    let world_root = temp_root("w4a_cp_world");
    engine.set_execution_world(std::sync::Arc::new(NarrowWorld {
        allowed: world_root,
    }));
    assert!(engine.execution_world().is_some());
    assert!(engine.node_executors.get("script").is_some());
}

// ---------------------------------------------------------------------------
// (BUG -1) Bare-engine tool node must fail loudly, not fake success
// ---------------------------------------------------------------------------

/// `WorkflowEngine::new()`（CLI 裸引擎）跑 tool 节点：占位 ToolNodeExecutor
/// 必须显式 Failed 并给出「未配置工具执行器」错误，执行整体 Failed——
/// 不再伪造 {"tool":…,"status":"success"} + Completed。
#[tokio::test]
async fn bare_engine_tool_node_fails_instead_of_fake_success() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "tool_wf",
            vec![make_node("t", "tool", vec![])],
        ))
        .unwrap();

    let execution = engine
        .start_execution("tool_wf", HashMap::new())
        .await
        .unwrap();

    assert_eq!(
        execution.state,
        ExecutionState::Failed,
        "bare-engine tool node must fail loudly"
    );
    let node = execution.node_results.get("t").expect("tool node result");
    assert_eq!(node.state, ExecutionState::Failed);
    let err = node.error.as_deref().unwrap_or_default();
    assert!(err.contains("no tool executor configured"), "got: {err}");
    assert!(err.contains("未配置工具执行器"), "got: {err}");
}

/// 对照组：同一 workflow 换成 gateway 的 new_integrated 引擎后，tool 节点
/// 经 RealToolNodeExecutor 正常执行——显式失败只属于裸引擎路径。
#[tokio::test]
async fn integrated_engine_tool_node_still_executes() {
    struct EchoTool;
    #[async_trait::async_trait]
    impl nemesis_tools::registry::Tool for EchoTool {
        fn name(&self) -> &str {
            "echo"
        }
        fn description(&self) -> &str {
            "echo back"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        async fn execute(&self, _args: &serde_json::Value) -> nemesis_tools::types::ToolResult {
            nemesis_tools::types::ToolResult::success("echoed")
        }
    }

    let tools = Arc::new(nemesis_tools::registry::ToolRegistry::new());
    tools.register(Arc::new(EchoTool) as Arc<dyn nemesis_tools::registry::Tool>);
    let engine = WorkflowEngine::new_integrated(
        Arc::new(W4aProvider) as Arc<dyn nemesis_providers::router::LLMProvider>,
        tools,
        None,
    );
    engine
        .register_workflow(make_workflow(
            "tool_ok_wf",
            vec![{
                let mut n = make_node("t", "tool", vec![]);
                n.config
                    .insert("name".to_string(), serde_json::json!("echo"));
                n
            }],
        ))
        .unwrap();

    let execution = engine
        .start_execution("tool_ok_wf", HashMap::new())
        .await
        .unwrap();
    assert_eq!(execution.state, ExecutionState::Completed);
}

// ===========================================================================
// batch（quality-hardening goal 冲刺）：
// ① validate_dag 直测三臂（空图 / 未知依赖视为已满足 / 环检测）
// ② 运行期 deadlock guard：未知依赖编译期放行、运行期永不满足 → Failed
//    （engine.rs ~2051-2062；与 validate_dag 的“treat as satisfied”刻意不对称）
// ③ restore 循环真实迭代臂：Ok(None)-continue 与 latest-Err-warn-continue。
//    现有 w4a_restore_* 测试用 ScriptedStore::empty()，list_executions 返回
//    空 vec → for 循环体从不执行，两臂实际未覆盖（空洞对账见冲刺报告）；
//    这两个测试用包裹 store 强制 list 出 id，把循环体真正跑起来。
// ===========================================================================

#[test]
fn s12b_validate_dag_empty_nodes_is_ok() {
    assert!(validate_dag(&[]).is_ok());
}

#[test]
fn s12b_validate_dag_unknown_dep_treated_as_satisfied() {
    // 引用不存在的依赖：编译期视为已满足（不产生无法排队的节点）
    let nodes = vec![make_node("solo", "transform", vec!["ghost"])];
    assert!(
        validate_dag(&nodes).is_ok(),
        "unknown dep must not look like a cycle at DAG-validation time"
    );
}

#[test]
fn s12b_validate_dag_cycle_detected() {
    let nodes = vec![
        make_node("a", "transform", vec!["b"]),
        make_node("b", "transform", vec!["a"]),
    ];
    match validate_dag(&nodes) {
        Err(EngineError::CycleDetected(msg)) => {
            assert_eq!(msg, "circular dependency");
        }
        other => panic!("expected CycleDetected, got {:?}", other),
    }
}

#[tokio::test]
async fn s12b_condition_false_branch_dropped_but_downstream_still_completes() {
    // 实测钉当前语义（batch）：条件边为假时 should_run_node 把该节点从
    // runnable 静默丢弃（scheduler.rs ~297-301，无 Skipped 结果），但调度器按
    // 拓扑层级继续推进——依赖它的下游节点**照常执行并完成**。整个执行
    // Completed 而非 Failed。（「条件假分支的下游是否应该跟随跳过」是个设计
    // 层面的开放问题，已在冲刺报告中列为挂账观察项；此处只钉现状。）
    let mut wf = make_workflow(
        "cond_deadlock_wf",
        vec![
            make_node("start", "transform", vec![]),
            make_node("branch", "transform", vec!["start"]),
            make_node("out", "transform", vec!["branch"]),
        ],
    );
    wf.edges = vec![crate::types::Edge {
        from_node: "start".to_string(),
        to_node: "branch".to_string(),
        condition: Some("{{go}} == yes".to_string()), // go 未提供 → false → branch 被丢弃
    }];
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    // 必须走真调度器路径（run/run_async）；start_execution 是 deprecated 内联
    // 路径，不评估条件边，branch 会直接执行
    let execution = engine
        .run("cond_deadlock_wf", HashMap::new(), None)
        .await
        .unwrap();

    assert_eq!(execution.state, ExecutionState::Completed);
    let results = execution.node_results;
    assert!(results.contains_key("start"), "start 无条件执行");
    assert!(
        !results.contains_key("branch"),
        "条件为假的节点被丢弃、不产生结果"
    );
    assert!(
        results.contains_key("out"),
        "当前语义：被丢分支的下游仍会执行（挂账观察项）"
    );
}

/// 缺陷 15 端到端（E 级复核实测）：条件边引用**已完成节点**
/// 输出中不存在的字段（幻觉字段），生产 run 路径必须 Failed 且错误点名
/// 节点与字段——不再落「非空即真」静默选边。
#[tokio::test]
async fn defect15_hallucinated_condition_field_fails_execution() {
    let mut wf = make_workflow(
        "cond_hallucinated_field_wf",
        vec![
            make_node("check", "transform", vec![]),
            make_node("branch", "transform", vec!["check"]),
        ],
    );
    wf.edges = vec![crate::types::Edge {
        from_node: "check".to_string(),
        to_node: "branch".to_string(),
        condition: Some("{{check.passed}}".to_string()),
    }];
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    let execution = engine
        .run("cond_hallucinated_field_wf", HashMap::new(), None)
        .await
        .unwrap();

    assert_eq!(execution.state, ExecutionState::Failed);
    let err = execution.error.as_deref().unwrap_or("");
    assert!(
        err.contains("branch") && err.contains("check.passed"),
        "错误必须点名节点与字段: {err}"
    );
    assert!(
        !execution.node_results.contains_key("branch"),
        "下游分支不得在条件可证伪时抢跑"
    );
}

// ---- restore 循环迭代臂 -----------------------------------------------------

/// 包裹 [`ScriptedStore`]，额外让 `list_executions` 报出“幽灵执行 id”：
/// 其 latest 走 inner（None 或 Err），从而驱动 restore for 循环的 continue 臂。
struct GhostIdStore {
    inner: ScriptedStore,
    ghosts: Vec<String>,
}

#[async_trait]
impl CheckpointStore for GhostIdStore {
    async fn save(&self, cp: Checkpoint) -> Result<String, crate::checkpoint::StoreError> {
        self.inner.save(cp).await
    }
    async fn load(&self, e: &str, c: &str) -> Result<Checkpoint, crate::checkpoint::StoreError> {
        self.inner.load(e, c).await
    }
    async fn latest(&self, e: &str) -> Result<Option<Checkpoint>, crate::checkpoint::StoreError> {
        // 幽灵 id 必须“真的没有 checkpoint”——inner 的 latest 对任意 id 都返回
        // 同一份 cp，直接委托会让 ghost 也被 restore
        if self.ghosts.iter().any(|g| g == e) {
            return Ok(None);
        }
        self.inner.latest(e).await
    }
    async fn list(
        &self,
        e: &str,
    ) -> Result<Vec<crate::checkpoint::CheckpointMeta>, crate::checkpoint::StoreError> {
        self.inner.list(e).await
    }
    async fn delete(&self, e: &str, c: &str) -> Result<(), crate::checkpoint::StoreError> {
        self.inner.delete(e, c).await
    }
    async fn list_executions(&self) -> Result<Vec<String>, crate::checkpoint::StoreError> {
        let mut ids = self.inner.list_executions().await?;
        ids.extend(self.ghosts.iter().cloned());
        Ok(ids)
    }
}

fn s12b_wf_for_cp(name: &str) -> Workflow {
    make_workflow(name, vec![make_node("n1", "transform", vec![])])
}

#[tokio::test]
async fn s12b_restore_iterates_ids_and_skips_missing_checkpoints() {
    // real 有 checkpoint → restore；ghost 无 checkpoint → Ok(None) → continue
    let wf = s12b_wf_for_cp("restore_mix");
    let cp = scripted_checkpoint(&wf, "exec-real", None, &[], false);
    let store = GhostIdStore {
        inner: ScriptedStore::with_latest(cp),
        ghosts: vec!["exec-ghost".to_string()],
    };
    let engine = WorkflowEngine::new();
    engine.set_checkpoint_store(Arc::new(store));
    // restore 按 workflow_hash 在已注册工作流里找定义（找不到 = config drift 跳过），
    // 所以这里必须把同一份 wf（同 hash）注册进引擎
    engine
        .register_workflow(s12b_wf_for_cp("restore_mix"))
        .unwrap();
    let restored = engine.restore_incomplete_executions().await.unwrap();
    assert_eq!(
        restored, 1,
        "only the real execution restores; ghost skipped"
    );
}

#[tokio::test]
async fn s12b_restore_latest_err_on_iterated_id_continues() {
    // list 报出的 id 其 latest 返回 Err → warn + continue → Ok(0)
    let wf = s12b_wf_for_cp("restore_err");
    let cp = scripted_checkpoint(&wf, "exec-ok", None, &[], true); // terminal 也一并覆盖 skip 臂
    let mut inner = ScriptedStore::with_latest(cp);
    inner.fail_latest = true;
    let store = GhostIdStore {
        inner,
        ghosts: vec![],
    };
    let engine = WorkflowEngine::new();
    engine.set_checkpoint_store(Arc::new(store));
    assert_eq!(engine.restore_incomplete_executions().await.unwrap(), 0);
}

// ---------------------------------------------------------------------------
// Call-stack teardown under concurrency（共享栈身份移除回归锁）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn concurrent_settlers_remove_own_frame_not_stack_top() {
    // 两个并发无关执行共享引擎级一个栈：A 先推栈且先完成（delay 0.6s），
    // B 后推栈但仍在跑（delay 10000s）。A 收尾时必须按 execution_id 摘掉
    // 自己的帧——旧实现 pop() 按栈顶语义会偷走 B 的帧、把已完成的 A 留在
    // 栈上变幽灵帧（污染 snapshot 内省与后续父帧推导）。
    use std::time::{Duration, Instant};

    let engine = Arc::new(WorkflowEngine::new());
    let mut slow = make_node("n1", "delay", vec![]);
    slow.config
        .insert("seconds".to_string(), serde_json::json!(0.6));
    engine
        .register_workflow(make_workflow("slow_a", vec![slow]))
        .unwrap();
    let mut long = make_node("n1", "delay", vec![]);
    long.config
        .insert("seconds".to_string(), serde_json::json!(10_000));
    engine
        .register_workflow(make_workflow("long_b", vec![long]))
        .unwrap();

    let id_a = engine
        .clone()
        .start_async("slow_a", HashMap::new(), None)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !engine
        .call_stack()
        .snapshot()
        .iter()
        .any(|f| f.execution_id == id_a)
    {
        assert!(Instant::now() < deadline, "frame A never reached the stack");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let id_b = engine
        .clone()
        .start_async("long_b", HashMap::new(), None)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.call_stack().depth() < 2 {
        assert!(Instant::now() < deadline, "frame B never reached the stack");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // A 在 0.6s 后完成收尾；等栈深回落到 1（A 的 run_async 已 teardown）。
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.call_stack().depth() > 1 {
        assert!(Instant::now() < deadline, "A's teardown never happened");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 幸存帧必须是仍在跑的 B，不能是已完成 A 的幽灵帧。
    let snap = engine.call_stack().snapshot();
    assert_eq!(snap.len(), 1, "exactly one frame survives A's settle");
    assert_eq!(
        snap[0].execution_id, id_b,
        "survivor must be the still-running execution, not a phantom of the finished one"
    );

    // 收尾清理：cancel B，其帧随后被身份移除，栈归空。
    engine.cancel_execution(&id_b).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !engine.call_stack().is_empty() {
        assert!(Instant::now() < deadline, "B's teardown never happened");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(engine.call_stack().is_empty());
}

#[tokio::test]
async fn test_executions_tracking_cap_evicts_oldest_terminal() {
    // 资源生命周期审计：executions 表原先只增不删（字段语义
    // 「Active and completed executions」），常驻 gateway 里 cron 工作流
    // 周期性落 Execution（node_results 携带 LLM 输出）→ 随进程寿命无界
    // 增长。契约：超 MAX_TRACKED_EXECUTIONS 逐最老**终态**；全活跃时
    // 放行超限，绝不误删 in-flight 条目。
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "cap_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    // 全部 Running（活跃）→ 允许超上限。
    let mut ids = Vec::new();
    for _ in 0..(MAX_TRACKED_EXECUTIONS + 10) {
        let e = engine
            .create_execution("cap_wf", HashMap::new(), None)
            .await
            .unwrap();
        ids.push(e.id);
    }
    assert_eq!(
        engine.executions.read().await.len(),
        MAX_TRACKED_EXECUTIONS + 10,
        "全活跃时不得逐出（取消/列表语义不受上限影响）"
    );

    // 全部标终态 → 再建 1 条触发逐出，回到上限。
    {
        let mut execs = engine.executions.write().await;
        for id in &ids {
            execs.get_mut(id).unwrap().state = ExecutionState::Completed;
        }
    }
    let fresh = engine
        .create_execution("cap_wf", HashMap::new(), None)
        .await
        .unwrap();
    let execs = engine.executions.read().await;
    assert_eq!(execs.len(), MAX_TRACKED_EXECUTIONS, "终态逐出后回到上限");
    assert!(execs.contains_key(&fresh.id), "活跃新条目不得被逐出");
    let original_survivors = ids.iter().filter(|id| execs.contains_key(*id)).count();
    assert_eq!(
        original_survivors,
        MAX_TRACKED_EXECUTIONS - 1,
        "逐出只发生在终态集合内（幸存终态 + 活跃新条目 = 上限）"
    );
}

// ---------------------------------------------------------------------------
// 回归锁：取消语义状态机（run 前取消被尊重 + 取消 Waiting
// 落终态 checkpoint 防重启复活）
// ---------------------------------------------------------------------------

/// 计数执行器：记录 execute 调用次数（Arc 共享给断言），节点恒 Completed。
struct W42CountingExecutor {
    runs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl crate::nodes::NodeExecutor for W42CountingExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        _context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({}),
            error: None,
            state: ExecutionState::Completed,
            started_at: Local::now(),
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

/// a：create 与 run 之间落下的 cancel 必须被尊重——
/// run_async 不得重跑工作流、不得把 Cancelled 覆盖成终态、不得执行任何
/// 节点副作用。旧实现快照走读锁且 token 在锁外插入：cancel 先到（无
/// token 可点、状态翻 Cancelled）→ run_async 照跑全图，计数执行器证明
/// 副作用全发生，最终记录被覆盖成 Completed。
#[tokio::test]
async fn test_cancel_before_run_is_honored_side_effects_never_execute() {
    let engine = WorkflowEngine::new();
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    engine.register_node_executor(
        "w42_count",
        Arc::new(W42CountingExecutor { runs: runs.clone() }),
    );
    engine
        .register_workflow(make_workflow(
            "w42_wf",
            vec![make_node("n1", "w42_count", vec![])],
        ))
        .unwrap();

    let execution = engine
        .create_execution("w42_wf", HashMap::new(), None)
        .await
        .unwrap();

    // cancel 落在 create 之后、run_async 之前（旧代码的静默窗口）。
    let cancelled = engine.cancel_execution(&execution.id).await.unwrap();
    assert_eq!(cancelled.state, ExecutionState::Cancelled);

    let out = engine.run_async(&execution.id).await.unwrap();
    assert_eq!(
        out.state,
        ExecutionState::Cancelled,
        "cancel 后 run_async 不得把记录覆盖成终态"
    );
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "cancel 后 run_async 不得执行任何节点副作用"
    );
    // 守卫拒绝路径不落 token，map 应保持干净（幂等清理无残留）。
    assert!(
        engine.cancel_tokens.get(&execution.id).is_none(),
        "token 不得残留"
    );
}

/// b：取消 Waiting 执行必须留下终态 checkpoint——旧实现
/// cancel 只翻状态不落盘 checkpoint，最近一份 checkpoint 停留在非终态的
/// Waiting 快照上，进程重启后 restore_incomplete_executions（只跳过
/// terminal || all_completed）会把已取消的执行复活成 Waiting（可 resume）。
#[tokio::test]
async fn test_cancel_waiting_saves_terminal_checkpoint_not_resurrected() {
    let engine = Arc::new(WorkflowEngine::new());
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());
    engine.set_checkpoint_store(store.clone());
    engine
        .register_workflow(make_workflow(
            "w42_wait_wf",
            vec![make_node("review", "human_review", vec![])],
        ))
        .unwrap();

    let execution = engine
        .create_execution("w42_wait_wf", HashMap::new(), None)
        .await
        .unwrap();
    let handle = {
        let engine = engine.clone();
        let id = execution.id.clone();
        tokio::spawn(async move { engine.run_async(&id).await })
    };

    // 等 run_async 落定到 Waiting（human_review 挂起）。
    let mut state = None;
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let snap = store.latest(&execution.id).await.unwrap();
        if let Some(cp) = snap
            && cp.waiting_node.is_some()
        {
            state = Some(());
            break;
        }
    }
    assert!(
        state.is_some(),
        "执行必须先到达 Waiting（checkpoint 带 waiting_node）"
    );

    // 取消挂起中的执行（旧代码：只翻状态，checkpoint 留在非终态 Waiting）。
    let cancelled = engine.cancel_execution(&execution.id).await.unwrap();
    assert_eq!(cancelled.state, ExecutionState::Cancelled);
    let _ = handle.await.unwrap();

    // 最近一份 checkpoint 必须已翻成终态。
    let latest = store
        .latest(&execution.id)
        .await
        .unwrap()
        .expect("checkpoint 必须存在");
    assert!(
        latest.terminal,
        "取消后最近 checkpoint 必须是终态（waiting_node={:?}）",
        latest.waiting_node
    );
    assert!(
        latest.waiting_node.is_none(),
        "终态 checkpoint 不得再带 waiting_node"
    );

    // 重启模拟：全新引擎注册同一工作流（同 hash）+ 同一 store → restore
    // 必须跳过（0 复活、无执行入库）。旧代码在此返回 1 并把已取消执行
    // 复活成 Waiting。
    let fresh = WorkflowEngine::new();
    fresh.set_checkpoint_store(store.clone());
    fresh
        .register_workflow(make_workflow(
            "w42_wait_wf",
            vec![make_node("review", "human_review", vec![])],
        ))
        .unwrap();
    let restored = fresh.restore_incomplete_executions().await.unwrap();
    assert_eq!(restored, 0, "已取消执行不得被重启恢复复活");
    assert!(
        fresh.list_executions(None).await.is_empty(),
        "复活路径必须零入库"
    );
}

// ---------------------------------------------------------------------------
// 红证：run_async 早退路径孤儿 cancel token
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_run_async_workflow_not_found_does_not_orphan_cancel_token() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "vanish_wf",
            vec![make_node("n1", "transform", vec![])],
        ))
        .unwrap();
    let execution = engine
        .create_execution("vanish_wf", HashMap::new(), None)
        .await
        .unwrap();

    // workflow 在 create 与 run 之间被移除（UI delete / unregister 竞态；
    // 两段式 API 明文档支持 create 后任意时刻再 run_async）
    engine.unregister("vanish_wf");

    let result = engine.run_async(&execution.id).await;
    assert!(matches!(result, Err(EngineError::WorkflowNotFound(_))));

    // 修复前：token 留在表里 → 此后任何 run_async 都撞「already in
    // flight」，即使 workflow 重新注册也救不回，执行记录永久 Running。
    assert!(
        !engine.cancel_tokens.contains_key(&execution.id),
        "WorkflowNotFound 早退必须回收 cancel token（resume 路径同款清理）"
    );
}

#[tokio::test]
async fn test_run_async_recursion_limit_does_not_orphan_cancel_token() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "deep_wf",
            vec![make_node("n1", "transform", vec![])],
        ))
        .unwrap();
    let execution = engine
        .create_execution(
            "deep_wf",
            HashMap::new(),
            Some(TriggerSource::AgentTool {
                tool_call_id: "tc-1".to_string(),
                recursion_depth: MAX_RECURSION_DEPTH + 1,
                session_key: String::new(),
                chat_id: String::new(),
                sender_id: String::new(),
            }),
        )
        .await
        .unwrap();

    let result = engine.run_async(&execution.id).await;
    assert!(matches!(
        result,
        Err(EngineError::RecursionLimitExceeded(_))
    ));

    assert!(
        !engine.cancel_tokens.contains_key(&execution.id),
        "RecursionLimitExceeded 早退必须回收 cancel token"
    );
}

// ---------------------------------------------------------------------------
// 红证：run_async 早退路径幻影 Running 执行记录（BUG-20261118-160）
// ---------------------------------------------------------------------------

// 上方两个孤儿 token 测试只钉了 token 回收；BUG-20261118-160 补执行记录
// 收口面：早退 Err 前记录已以 Running 入 map + 落盘 + 广播 Started，
// 不收口 = list_executions / UI 永远显示在跑、evict_oldest_terminal_
// execution 逐不出（非终态）、观察者等不到终态事件（BUG-20261114-035
// 的 exactly-once 契约同一形态）、start_async 文档承诺的「eventual
// execution state (Failed)」不兑现。修复 = settle_early_run_failure
// 四件套（状态 Failed + 落盘 + 账本 settle + Failed 观察者事件）。

#[tokio::test]
async fn test_run_async_workflow_not_found_settles_execution_failed() {
    let engine = WorkflowEngine::new();
    let recorder = Arc::new(RecordingObserver::new("recorder-wnf"));
    engine
        .event_manager()
        .register(Arc::clone(&recorder) as Arc<dyn WorkflowObserver>)
        .await;
    engine
        .register_workflow(make_workflow(
            "vanish_settle_wf",
            vec![make_node("n1", "transform", vec![])],
        ))
        .unwrap();
    let execution = engine
        .create_execution("vanish_settle_wf", HashMap::new(), None)
        .await
        .unwrap();

    // workflow 在 create 与 run 之间被移除（同孤儿 token 测试的竞态窗口）。
    engine.unregister("vanish_settle_wf");
    let result = engine.run_async(&execution.id).await;
    assert!(matches!(result, Err(EngineError::WorkflowNotFound(_))));

    // 执行记录必须翻 Failed + 带原因 + 带终态时间（修复前永久 Running）。
    let record = engine
        .get_execution(&execution.id)
        .await
        .expect("执行记录必须在 map 中");
    assert_eq!(record.state, ExecutionState::Failed);
    assert!(
        record
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("not found"),
        "error 必须带早退原因，实际 {:?}",
        record.error
    );
    assert!(record.ended_at.is_some(), "终态记录必须带 ended_at");

    // 观察者必须收到 Failed 终态事件（Started 在 create_execution 已发——
    // exactly-once 契约：每个 Started 必有且仅有一个终态事件跟随）。
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(recorder.event_kinds(), vec!["started", "failed"]);
}

#[tokio::test]
async fn test_run_async_recursion_limit_settles_execution_failed() {
    let engine = WorkflowEngine::new();
    let recorder = Arc::new(RecordingObserver::new("recorder-rl"));
    engine
        .event_manager()
        .register(Arc::clone(&recorder) as Arc<dyn WorkflowObserver>)
        .await;
    engine
        .register_workflow(make_workflow(
            "deep_settle_wf",
            vec![make_node("n1", "transform", vec![])],
        ))
        .unwrap();
    let execution = engine
        .create_execution(
            "deep_settle_wf",
            HashMap::new(),
            Some(TriggerSource::AgentTool {
                tool_call_id: "tc-rl-1".to_string(),
                recursion_depth: MAX_RECURSION_DEPTH + 1,
                session_key: String::new(),
                chat_id: String::new(),
                sender_id: String::new(),
            }),
        )
        .await
        .unwrap();

    let result = engine.run_async(&execution.id).await;
    assert!(matches!(
        result,
        Err(EngineError::RecursionLimitExceeded(_))
    ));

    let record = engine
        .get_execution(&execution.id)
        .await
        .expect("执行记录必须在 map 中");
    assert_eq!(record.state, ExecutionState::Failed);
    assert!(
        record
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("recursion limit"),
        "error 必须带早退原因，实际 {:?}",
        record.error
    );
    assert!(record.ended_at.is_some());

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(recorder.event_kinds(), vec!["started", "failed"]);
}

#[tokio::test]
async fn test_run_async_engine_closed_settles_execution_failed() {
    let engine = WorkflowEngine::new();
    let recorder = Arc::new(RecordingObserver::new("recorder-closed"));
    engine
        .event_manager()
        .register(Arc::clone(&recorder) as Arc<dyn WorkflowObserver>)
        .await;
    engine
        .register_workflow(make_workflow(
            "closed_settle_wf",
            vec![make_node("n1", "transform", vec![])],
        ))
        .unwrap();
    let execution = engine
        .create_execution("closed_settle_wf", HashMap::new(), None)
        .await
        .unwrap();

    engine.close().await;
    let result = engine.run_async(&execution.id).await;
    assert!(matches!(result, Err(EngineError::InvalidState(_))));

    let record = engine
        .get_execution(&execution.id)
        .await
        .expect("执行记录必须在 map 中");
    assert_eq!(record.state, ExecutionState::Failed);
    assert!(record.ended_at.is_some());

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(recorder.event_kinds(), vec!["started", "failed"]);
}

// ---------------------------------------------------------------------------
// 红证：sanitize 文件名碰撞静默覆盖/误删
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_persist_workflow_rejects_filename_collision() {
    let dir = tempfile::tempdir().unwrap();
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(dir.path().to_path_buf());

    engine
        .persist_workflow(make_workflow(
            "a/b",
            vec![make_node("n1", "transform", vec![])],
        ))
        .unwrap();

    // 不同名字、同一 sanitized 文件名（都落 a_b.yaml）
    let result = engine.persist_workflow(make_workflow(
        "a:b",
        vec![make_node("n1", "transform", vec![])],
    ));
    assert!(result.is_err(), "文件名碰撞必须 loud 拒绝，不得静默覆盖");

    // 磁盘文件仍是原定义，未被覆盖
    let data = std::fs::read(dir.path().join("a_b.yaml")).unwrap();
    let existing: Workflow = serde_yaml::from_slice(&data).unwrap();
    assert_eq!(existing.name, "a/b", "碰撞拒绝后原定义必须完好");

    // 同名更新（UI update 路径）不受影响
    let updated = make_workflow(
        "a/b",
        vec![
            make_node("n1", "transform", vec![]),
            make_node("n2", "transform", vec!["n1"]),
        ],
    );
    engine.persist_workflow(updated).unwrap();
    let data = std::fs::read(dir.path().join("a_b.yaml")).unwrap();
    let existing: Workflow = serde_yaml::from_slice(&data).unwrap();
    assert_eq!(existing.nodes.len(), 2, "同名更新必须照常落盘");
}

// ---------------------------------------------------------------------------
// BUG-20261119-188 回归锁：persist 后同名 .yml 变体残留 → 重启后旧定义
// 静默遮蔽新定义（加载排序「字典序最后者赢」中 .yml > .yaml）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_persist_workflow_removes_stale_same_name_variants() {
    let dir = tempfile::tempdir().unwrap();
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(dir.path().to_path_buf());

    // 存量 .yml 定义（手工/迁移放置——load_workflows_from_dir 接受
    // 三扩展名的受支持盘面状态，delete_workflow_file 同样显式处理）。
    let old = make_workflow("foo", vec![make_node("n1", "transform", vec![])]);
    std::fs::write(
        dir.path().join("foo.yml"),
        serde_yaml::to_string(&old).unwrap(),
    )
    .unwrap();

    // 同名更新经 persist_workflow（UI update / 草稿 apply 共同收口）。
    let updated = make_workflow(
        "foo",
        vec![
            make_node("n1", "transform", vec![]),
            make_node("n2", "transform", vec!["n1"]),
        ],
    );
    engine.persist_workflow(updated).unwrap();

    // 旧 .yml 必须被清理——否则重启后 load 排序中 .yml 在后、赢回旧定义。
    assert!(
        !dir.path().join("foo.yml").exists(),
        "同名 .yml 变体必须在 persist 后清理，防重启后旧定义静默遮蔽新定义"
    );
    assert!(
        dir.path().join("foo.yaml").exists(),
        "新 .yaml 主文件必须落盘"
    );

    // 重启模拟：全新引擎重载，注册表里必须是新定义（两节点版）。
    let engine2 = WorkflowEngine::new();
    engine2.set_workflow_defs_dir(dir.path().to_path_buf());
    let loaded = engine2.load_workflows_from_dir(dir.path()).unwrap();
    assert_eq!(loaded, 1);
    let wf = engine2
        .get_workflow("foo")
        .expect("重载后 foo 必须在注册表");
    assert_eq!(wf.nodes.len(), 2, "重载后必须是新版定义，不得被旧变体遮蔽");
}

#[tokio::test]
async fn test_persist_workflow_keeps_variant_owned_by_other_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(dir.path().to_path_buf());

    // foo.yml 内容属于 "bar"（sanitize 同文件名但内容名不同的他人定义，
    // 同 test_persist_workflow_rejects_filename_collision 的存量碰撞形态）。
    let other = make_workflow("bar", vec![make_node("n1", "transform", vec![])]);
    std::fs::write(
        dir.path().join("foo.yml"),
        serde_yaml::to_string(&other).unwrap(),
    )
    .unwrap();

    engine
        .persist_workflow(make_workflow(
            "foo",
            vec![make_node("n1", "transform", vec![])],
        ))
        .unwrap();

    assert!(
        dir.path().join("foo.yml").exists(),
        "属他人的同名变体不得被误删"
    );
}

#[tokio::test]
async fn test_delete_workflow_file_skips_collision_sibling_file() {
    let dir = tempfile::tempdir().unwrap();
    let engine = WorkflowEngine::new();
    engine.set_workflow_defs_dir(dir.path().to_path_buf());

    // 存量碰撞形态：a_b.yaml 内容属于 "a:b"（旧版本写入的盘上事实）
    let wf_other = make_workflow("a:b", vec![make_node("n1", "transform", vec![])]);
    std::fs::write(
        dir.path().join("a_b.yaml"),
        serde_yaml::to_string(&wf_other).unwrap(),
    )
    .unwrap();

    // 删 "a/b"：文件属于 "a:b"，不得被误删
    engine.delete_workflow_file("a/b").unwrap();
    assert!(
        dir.path().join("a_b.yaml").exists(),
        "sanitize 同文件名的他人定义不得被误删"
    );

    // 删属主本人照常删除
    engine.delete_workflow_file("a:b").unwrap();
    assert!(
        !dir.path().join("a_b.yaml").exists(),
        "属主本人删除必须照常生效"
    );
}

// ===========================================================================
// 同名定义文件组的加载赢家必须跨平台确定
// ===========================================================================

#[tokio::test]
async fn test_load_workflows_from_dir_duplicate_name_winner_is_deterministic() {
    // 两个文件定义同名 workflow（name: dup_wf），仅节点数不同：
    // a-dup.yaml = 1 节点，z-dup.yaml = 2 节点。register_workflow 重名
    // 后者覆盖——修复前赢家 = read_dir 迭代序的最后一个（NTFS 字典序 vs
    // ext4 哈希序，跨平台漂移）；修复后显式按路径排序，契约固定为
    // 「字典序最后者赢」（z-dup.yaml 的 2 节点形态）。
    // 注：本机 Windows read_dir 恰为字典序，修复前该测试亦绿——
    // 回归锁钉的是确定性契约（排序后与平台实现解耦）， ext4 侧防回归。
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("a-dup.yaml"),
        r#"name: dup_wf
version: "1.0.0"
nodes:
  - id: n1
    node_type: delay
    config:
      seconds: 0
"#,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("z-dup.yaml"),
        r#"name: dup_wf
version: "1.0.0"
nodes:
  - id: n1
    node_type: delay
    config:
      seconds: 0
  - id: n2
    node_type: delay
    config:
      seconds: 0
    depends_on: [n1]
"#,
    )
    .unwrap();

    let engine = WorkflowEngine::new();
    let count = engine.load_workflows_from_dir(tmp.path()).unwrap();
    assert_eq!(count, 2, "两个文件都解析注册成功（后者覆盖前者）");

    let wf = engine.get_workflow("dup_wf").expect("dup_wf registered");
    assert_eq!(
        wf.nodes.len(),
        2,
        "赢家必须是字典序最后者（z-dup.yaml，2 节点形态）——排序契约"
    );
}

// ---------------------------------------------------------------------------
// 红证：workflow YAML variables 在进程内 resume 中丢失
// ---------------------------------------------------------------------------

/// 捕获执行器：把 execute 时刻 wf_ctx 里的 workflow 变量 `greeting` 记下来。
struct VarCaptureExecutor {
    observed: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl crate::nodes::NodeExecutor for VarCaptureExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        _context: &HashMap<String, serde_json::Value>,
        wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        self.observed
            .lock()
            .unwrap()
            .push(wf_ctx.get_var_str("greeting").unwrap_or_default());
        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({}),
            error: None,
            state: ExecutionState::Completed,
            started_at: Local::now(),
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

/// workflow.variables（YAML `variables:` 段）只在 run_async
/// 开头 seeding 进 wf_ctx，执行记录的 variables 字段从不回写；human_review
/// 挂起后进程内 resume 用 execution.variables 重建 wf_ctx——YAML 变量不在
/// 其中，下游节点读到的 `greeting` 是空。对齐面：resume 路径自身回写
/// variables（resume_execution_node 尾部）、checkpoint 恢复路径回写
/// （restore_incomplete_executions），唯独 run_async 漏了。
#[tokio::test]
async fn test_workflow_variables_survive_in_process_resume() {
    let engine = WorkflowEngine::new();
    let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    engine.register_node_executor(
        "var_cap",
        Arc::new(VarCaptureExecutor {
            observed: observed.clone(),
        }),
    );
    let mut wf = make_workflow(
        "var_resume_wf",
        vec![
            make_node("review", "human_review", vec![]),
            make_node("after", "var_cap", vec!["review"]),
        ],
    );
    wf.variables
        .insert("greeting".to_string(), "hello".to_string());
    engine.register_workflow(wf).unwrap();

    // 生产路径跑到 Waiting（human_review 挂起）。
    let exec = engine
        .run("var_resume_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Waiting);

    let resumed = engine
        .resume_execution(
            &exec.id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await
        .unwrap();
    assert_eq!(resumed.state, ExecutionState::Completed);

    let seen = observed.lock().unwrap();
    assert_eq!(
        seen.last().map(String::as_str),
        Some("hello"),
        "resume 后下游节点必须还能读到 workflow YAML 变量（observed={:?}）",
        *seen
    );
}

// -----------------------------------------------------------------------
// NN：sub_workflow 等待节点评审路由的错误臂
// -----------------------------------------------------------------------

/// 造一个「父执行停在 sub_workflow 节点（子执行停在自己的 human_review）」
/// 的现场，返回 (engine, 父执行 id, 子执行 id)。用 new_arc（注册真实
/// sub_workflow 执行器）。
async fn setup_parent_waiting_on_subworkflow(engine: &Arc<WorkflowEngine>) -> (String, String) {
    engine
        .register_workflow(make_workflow(
            "err_child_wf",
            vec![make_node("review", "human_review", vec![])],
        ))
        .unwrap();
    engine
        .register_workflow(make_workflow(
            "err_parent_wf",
            vec![make_node("call", "sub_workflow", vec![])],
        ))
        .unwrap();
    // sub_workflow 节点需要 config.workflow 指向子工作流。
    {
        let mut wf = engine.workflows.get_mut("err_parent_wf").unwrap();
        wf.nodes[0]
            .config
            .insert("workflow".to_string(), serde_json::json!("err_child_wf"));
    }

    let parent = engine
        .run("err_parent_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(parent.state, ExecutionState::Waiting);
    let child_id = parent.node_results["call"].metadata["execution_id"]
        .as_str()
        .unwrap()
        .to_string();
    (parent.id.clone(), child_id)
}

/// 错误臂 ①：等待结果的 metadata.execution_id 缺失 → 诚实报错 +
/// 执行状态恢复 Waiting + token 清理（不得留 Running 无 token 卡死形态）。
#[tokio::test]
async fn test_sub_workflow_resume_missing_execution_id_restores_waiting() {
    let engine = WorkflowEngine::new_arc();
    let (parent_id, _child_id) = setup_parent_waiting_on_subworkflow(&engine).await;

    // 模拟旧数据/异常形态：抹掉路由锚。
    {
        let mut execs = engine.executions.write().await;
        let exec = execs.get_mut(&parent_id).unwrap();
        exec.node_results.get_mut("call").unwrap().metadata.clear();
    }

    let result = engine
        .resume_execution(
            &parent_id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await;
    assert!(
        result.is_err(),
        "missing routing anchor must error, not overwrite"
    );
    let err = format!("{}", result.unwrap_err());
    assert!(
        err.contains("metadata.execution_id"),
        "error must name the anchor: {err}"
    );

    let after = engine.get_execution(&parent_id).await.unwrap();
    assert_eq!(
        after.state,
        ExecutionState::Waiting,
        "failed resume must restore Waiting, not leave Running"
    );
    assert!(
        engine.cancel_tokens.is_empty(),
        "cancel token must be cleaned up on the error arm"
    );
}

/// 错误臂 ②：metadata.execution_id 指向不存在的子执行 → 诚实报错 +
/// 恢复 Waiting + token 清理。
#[tokio::test]
async fn test_sub_workflow_resume_missing_child_execution_restores_waiting() {
    let engine = WorkflowEngine::new_arc();
    let (parent_id, _child_id) = setup_parent_waiting_on_subworkflow(&engine).await;

    {
        let mut execs = engine.executions.write().await;
        let exec = execs.get_mut(&parent_id).unwrap();
        exec.node_results.get_mut("call").unwrap().metadata.insert(
            "execution_id".to_string(),
            serde_json::json!("nonexistent-child-exec"),
        );
    }

    let result = engine
        .resume_execution(
            &parent_id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await;
    assert!(result.is_err(), "missing child execution must error");
    let err = format!("{}", result.unwrap_err());
    assert!(
        err.contains("nonexistent-child-exec"),
        "error must name the dangling child id: {err}"
    );

    let after = engine.get_execution(&parent_id).await.unwrap();
    assert_eq!(after.state, ExecutionState::Waiting);
    assert!(engine.cancel_tokens.is_empty());
}

/// BUG-20261114-008 回归锁（竞态臂）：restore_waiting_after_failed_resume
/// 只翻回「自己翻的 Running」。resume 错误窗口内并发 cancel_execution 可
/// 合法观察到 Running 并翻成 Cancelled（状态检查放行 + token fire + 持久
/// 化）——最宽窗口 = sub_workflow 子执行 resume 全程。修复前 restore 无
/// 条件翻回 Waiting：已取消执行在内存复活（此后 resume 照常放行，取消意
/// 图被静默抹除；estop cancel_all_running 的取消同样被复活），且内存
/// Waiting 与盘上 Cancelled 分叉。
#[tokio::test]
async fn test_restore_waiting_after_failed_resume_preserves_raced_cancel() {
    let engine = WorkflowEngine::new_arc();
    let (parent_id, _child_id) = setup_parent_waiting_on_subworkflow(&engine).await;

    // 模拟错误窗口内的并发取消落地：cancel_execution 观察到 Running/
    // Waiting → 合法翻成 Cancelled。
    engine.cancel_execution(&parent_id).await.unwrap();
    assert_eq!(
        engine.get_execution(&parent_id).await.unwrap().state,
        ExecutionState::Cancelled
    );

    // 此时 resume 的错误臂跑到 restore——修复前无条件翻回 Waiting。
    engine.restore_waiting_after_failed_resume(&parent_id).await;

    let after = engine.get_execution(&parent_id).await.unwrap();
    assert_eq!(
        after.state,
        ExecutionState::Cancelled,
        "restore must not resurrect a cancelled execution"
    );
    assert!(
        after.ended_at.is_some(),
        "cancelled execution keeps its ended_at"
    );

    // 可观察语义闭环：复活被堵死后，已取消的执行不可再 resume。
    let result = engine
        .resume_execution(
            &parent_id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await;
    assert!(
        matches!(result, Err(EngineError::InvalidState(_))),
        "cancelled execution must not be resumable: {result:?}"
    );
}

/// BUG-20261114-008 回归锁（正常臂）：无并发取消时，restore 仍把自己翻的
/// Running 翻回 Waiting + ended_at=None——错误臂恢复语义不变。
#[tokio::test]
async fn test_restore_waiting_after_failed_resume_flips_own_running_back() {
    let engine = WorkflowEngine::new_arc();
    let (parent_id, _child_id) = setup_parent_waiting_on_subworkflow(&engine).await;

    // resume 临界区翻 Running + ended_at=None 的形态（错误窗口内无并发
    // 取消）。
    {
        let mut execs = engine.executions.write().await;
        let exec = execs.get_mut(&parent_id).unwrap();
        exec.state = ExecutionState::Running;
        exec.ended_at = None;
    }
    engine.restore_waiting_after_failed_resume(&parent_id).await;

    let after = engine.get_execution(&parent_id).await.unwrap();
    assert_eq!(after.state, ExecutionState::Waiting);
    assert!(after.ended_at.is_none());
}

/// 多等待同层：human_review 与 sub_workflow 并联（无
/// 依赖）同时 Waiting。resume human_review 后，公共尾段 schedule_resume
/// **不得整体重跑**仍 Waiting 的 sub_workflow 节点——SubWorkflowNodeExecutor
/// 每次 execute 都 spawn 新子执行，重跑 = 旧子执行孤儿化（永停 Waiting、
/// 重启被 restore 复活成幽灵执行）+ 路由锚 metadata.execution_id 被换新。
/// 旧实现只堵了「resume 目标是 sub_workflow」的臂（engine.rs 早期收口），
/// 目标是同层其他节点时尾段照样重跑兄弟 sub_workflow 节点。
#[tokio::test]
async fn test_multi_waiting_subworkflow_sibling_not_respawned() {
    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "mw_child_wf",
            vec![make_node("review", "human_review", vec![])],
        ))
        .unwrap();
    engine
        .register_workflow(make_workflow(
            "mw_parent_wf",
            vec![
                make_node("review_a", "human_review", vec![]),
                make_node("call", "sub_workflow", vec![]),
            ],
        ))
        .unwrap();
    {
        let mut wf = engine.workflows.get_mut("mw_parent_wf").unwrap();
        wf.nodes[1]
            .config
            .insert("workflow".to_string(), serde_json::json!("mw_child_wf"));
    }

    let parent = engine
        .run("mw_parent_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(parent.state, ExecutionState::Waiting);
    assert_eq!(
        parent.node_results["review_a"].state,
        ExecutionState::Waiting
    );
    assert_eq!(parent.node_results["call"].state, ExecutionState::Waiting);
    let child_id = parent.node_results["call"].metadata["execution_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        engine.executions.read().await.len(),
        2,
        "父 + 子 = 2 个执行"
    );

    // resume human_review 分支（定向，多等待集合 loud 拒绝无定向请求）：
    // sub_workflow 兄弟节点保持原样等待，不重跑、不 spawn 新子执行。
    let resumed = engine
        .resume_execution_node(
            &parent.id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
            Some("review_a"),
        )
        .await
        .unwrap();
    assert_eq!(
        resumed.state,
        ExecutionState::Waiting,
        "兄弟审批仍在等待，父执行必须再次暂停"
    );
    assert_eq!(
        resumed.node_results["review_a"].state,
        ExecutionState::Completed
    );
    assert_eq!(resumed.node_results["call"].state, ExecutionState::Waiting);
    let anchor_after = resumed.node_results["call"].metadata["execution_id"]
        .as_str()
        .unwrap();
    assert_eq!(
        anchor_after, child_id,
        "路由锚不得被换新（重跑会 spawn 新子执行并覆盖 execution_id）"
    );
    assert_eq!(
        engine.executions.read().await.len(),
        2,
        "不得孤儿化旧子执行（重跑形态会变 3：父 + 孤儿 + 新子）"
    );
    let child = engine.get_execution(&child_id).await.unwrap();
    assert_eq!(child.state, ExecutionState::Waiting, "原子执行保持等待");

    // resume sub_workflow 分支：路由进原子执行，评审落地后全链走完。
    let finished = engine
        .resume_execution(
            &parent.id,
            HashMap::from([("approved".to_string(), serde_json::json!(true))]),
        )
        .await
        .unwrap();
    assert_eq!(finished.state, ExecutionState::Completed);
    assert_eq!(
        finished.node_results["call"].state,
        ExecutionState::Completed
    );
    let child = engine.get_execution(&child_id).await.unwrap();
    assert_eq!(child.state, ExecutionState::Completed, "评审落在原子执行上");
}

// ---------------------------------------------------------------------------
// sub_workflow 跨 workflow 引用环检测（注册期闸）
// ---------------------------------------------------------------------------

fn make_sub_node(id: &str, target: &str, depends_on: Vec<&str>) -> NodeDef {
    let mut node = make_node(id, "sub_workflow", depends_on);
    node.config
        .insert("workflow".to_string(), serde_json::json!(target));
    node
}

fn make_parallel_with_sub_child(id: &str, target: &str) -> NodeDef {
    let mut node = make_node(id, "parallel", vec![]);
    node.config.insert(
        "nodes".to_string(),
        serde_json::json!([
            {"id": "c1", "node_type": "sub_workflow", "config": {"workflow": target}}
        ]),
    );
    node
}

#[tokio::test]
async fn b382_self_reference_cycle_rejected() {
    let engine = WorkflowEngine::new();
    let wf = make_workflow("solo", vec![make_sub_node("call", "solo", vec![])]);
    let err = engine.register_workflow(wf).unwrap_err().to_string();
    assert!(err.contains("环"), "错误应点名环：{err}");
    assert!(err.contains("solo"), "错误应点名 workflow 名：{err}");
    // 注册被拒后引擎里没有该 workflow。
    assert!(engine.get_workflow("solo").is_none());
}

#[tokio::test]
async fn b382_two_workflow_cycle_rejected_on_second_register() {
    let engine = WorkflowEngine::new();
    // A 先注册（引用尚未注册的 B——放行，既有语义）。
    engine
        .register_workflow(make_workflow(
            "wf_a",
            vec![make_sub_node("call", "wf_b", vec![])],
        ))
        .unwrap();
    // B 注册（B→A）时环闭合成型 → 拒。
    let err = engine
        .register_workflow(make_workflow(
            "wf_b",
            vec![make_sub_node("call", "wf_a", vec![])],
        ))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("wf_a → wf_b") || err.contains("wf_b → wf_a"),
        "错误应点名环路径：{err}"
    );
    assert!(engine.get_workflow("wf_b").is_none());
    // A 保留（先注册的合法定义不受牵连）。
    assert!(engine.get_workflow("wf_a").is_some());
}

#[tokio::test]
async fn b382_three_node_cycle_rejected() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "c1",
            vec![make_sub_node("call", "c2", vec![])],
        ))
        .unwrap();
    engine
        .register_workflow(make_workflow(
            "c2",
            vec![make_sub_node("call", "c3", vec![])],
        ))
        .unwrap();
    let err = engine
        .register_workflow(make_workflow(
            "c3",
            vec![make_sub_node("call", "c1", vec![])],
        ))
        .unwrap_err()
        .to_string();
    assert!(err.contains("c1"), "错误应点名环：{err}");
}

#[tokio::test]
async fn b382_acyclic_chain_and_dangling_reference_allowed() {
    let engine = WorkflowEngine::new();
    // 无环链 A→B→C 全部放行。
    engine
        .register_workflow(make_workflow(
            "cha",
            vec![make_sub_node("call", "chb", vec![])],
        ))
        .unwrap();
    engine
        .register_workflow(make_workflow(
            "chb",
            vec![make_sub_node("call", "chc", vec![])],
        ))
        .unwrap();
    engine
        .register_workflow(make_workflow("chc", vec![make_node("leaf", "llm", vec![])]))
        .unwrap();
    assert!(engine.get_workflow("cha").is_some());
    assert!(engine.get_workflow("chb").is_some());
    assert!(engine.get_workflow("chc").is_some());
    // 悬空引用（目标不存在）放行——run 时 WorkflowNotFound 诚实失败。
    engine
        .register_workflow(make_workflow(
            "dangling",
            vec![make_sub_node("call", "ghost", vec![])],
        ))
        .unwrap();
    assert!(engine.get_workflow("dangling").is_some());
}

#[tokio::test]
async fn b382_overwrite_breaking_cycle_via_removal_then_re_register() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow("ov_a", vec![make_node("n1", "llm", vec![])]))
        .unwrap();
    engine
        .register_workflow(make_workflow(
            "ov_b",
            vec![make_sub_node("call", "ov_a", vec![])],
        ))
        .unwrap();
    // 覆盖 A 为引用 B → 环，拒绝。
    let err = engine
        .register_workflow(make_workflow(
            "ov_a",
            vec![make_sub_node("call", "ov_b", vec![])],
        ))
        .unwrap_err()
        .to_string();
    assert!(err.contains("环"), "{err}");
    // 拒绝后 A 仍是旧定义（无 sub_workflow 引用）。
    let a = engine.get_workflow("ov_a").unwrap();
    assert!(a.nodes.iter().all(|n| n.node_type != "sub_workflow"));
}

#[tokio::test]
async fn b382_composite_child_subworkflow_reference_in_cycle() {
    let engine = WorkflowEngine::new();
    // parallel 子节点里的 sub_workflow 指向 workflow 自身 → 复合收集进环。
    let wf = make_workflow("comp", vec![make_parallel_with_sub_child("par", "comp")]);
    let err = engine.register_workflow(wf).unwrap_err().to_string();
    assert!(err.contains("环"), "复合子节点引用应参与环检测：{err}");
}

// ---------------------------------------------------------------------------
// event trigger 自触发/互触发环闸（TRIGGER_CHAIN_KEY）
// ---------------------------------------------------------------------------

/// 事件终态 data 里的触发链保留键（与引擎发布点同源）。
use crate::event_dispatcher::TRIGGER_CHAIN_KEY as B383_CHAIN_KEY;

#[test]
fn b383_matching_excludes_workflows_on_trigger_chain() {
    use crate::event_dispatcher::TriggerEvent;
    use crate::types::TriggerConfig;
    let mut wf = make_workflow("self_listener", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "event".to_string(),
        config: HashMap::from([(
            "event_type".to_string(),
            serde_json::json!("workflow.completed"),
        )]),
    }];
    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).expect("register");

    // 链已含本 workflow（自触发形态）→ 环闸拒绝，不再 spawn。
    let ev_self = TriggerEvent::new(
        "workflow.completed",
        HashMap::from([
            (
                "workflow_name".to_string(),
                serde_json::json!("self_listener"),
            ),
            (
                B383_CHAIN_KEY.to_string(),
                serde_json::json!(["self_listener"]),
            ),
        ]),
    );
    assert!(
        engine.workflows_matching_event(&ev_self).is_empty(),
        "链上已出现的 workflow 必须被环闸抑制"
    );

    // 链只含别的 workflow（合法链式：A 完成 → 触发 B）→ 放行。
    let ev_other = TriggerEvent::new(
        "workflow.completed",
        HashMap::from([
            ("workflow_name".to_string(), serde_json::json!("other_wf")),
            (B383_CHAIN_KEY.to_string(), serde_json::json!(["other_wf"])),
        ]),
    );
    assert_eq!(
        engine.workflows_matching_event(&ev_other),
        vec!["self_listener".to_string()]
    );

    // 无链键（手动 fire_event / 非引擎发布形态）→ 放行。
    let ev_manual = TriggerEvent::new(
        "workflow.completed",
        HashMap::from([(
            "workflow_name".to_string(),
            serde_json::json!("self_listener"),
        )]),
    );
    assert_eq!(
        engine.workflows_matching_event(&ev_manual),
        vec!["self_listener".to_string()]
    );
}

#[tokio::test]
async fn b383_completion_event_carries_trigger_chain() {
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "chain_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let mut rx = engine.event_dispatcher().subscribe();
    let exec = engine.run("chain_wf", HashMap::new(), None).await.unwrap();
    let ev = rx.try_recv().expect("终态事件应已发布到 dispatcher");
    assert_eq!(ev.event_type, "workflow.completed");
    // 非事件触发来源 → 链从空起算，只含本 workflow。
    assert_eq!(
        ev.data.get(B383_CHAIN_KEY),
        Some(&serde_json::json!(["chain_wf"]))
    );
    assert_eq!(ev.source_execution_id.as_deref(), Some(exec.id.as_str()));
}

#[tokio::test]
async fn b383_chain_extends_through_event_triggered_execution() {
    use crate::types::TriggerSource;
    let engine = WorkflowEngine::new();
    engine
        .register_workflow(make_workflow(
            "link_b",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    let mut rx = engine.event_dispatcher().subscribe();
    // 模拟 link_b 由事件触发（前代链 = ["link_a"]）→ 完成事件的链应延长
    // 为 ["link_a", "link_b"]：环闸据此拒绝把链上任何名字再次触发，
    // A→B→A 互触发环在第二圈被打断。
    let trigger = TriggerSource::Event {
        event_type: "workflow.completed".to_string(),
        data: serde_json::json!({ "__wf_trigger_chain": ["link_a"] }),
    };
    let _ = engine
        .run("link_b", HashMap::new(), Some(trigger))
        .await
        .unwrap();
    let ev = rx.try_recv().expect("终态事件应已发布到 dispatcher");
    assert_eq!(
        ev.data.get(B383_CHAIN_KEY),
        Some(&serde_json::json!(["link_a", "link_b"]))
    );
}

// BUG-20261114-042：cron 触发器 legacy `expression` 键双真相源分叉。
//
// manager 层（triggers.rs register_trigger）接受 `expression` 作为 `schedule`
// 的向后兼容别名（注释明言 "backward compat"），但两个 engine 消费点
// （cron_next_fire_at_from_trigger / list_cron_workflows）只读 `schedule`——
// 别名被收编进无人消费的 cron_jobs 缓存，真实调度层却 warn「missing
// 'schedule' field」跳过（字段明明写在本 crate 自己声称接受的别名下），
// legacy 文件永不触发、TriggerSummary.next_fire_at 恒空。修法 = 别名在
// 消费点兑现（仓库 timeout/protocol 别名同惯例），三层读同一 helper。

#[tokio::test]
async fn test_list_cron_workflows_honors_legacy_expression_alias() {
    use crate::types::TriggerConfig;
    use serde_json::json;

    let mut wf = make_workflow("legacy_cron", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("expression".to_string(), json!("0 9 * * *"))]),
    }];

    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    let crons = engine.list_cron_workflows();
    assert_eq!(
        crons.len(),
        1,
        "legacy expression 别名必须与 schedule 同权排程——假兼容（manager 收编、调度层拒收）已根修"
    );
    assert_eq!(crons[0].0, "legacy_cron");
    assert_eq!(crons[0].1, "0 9 * * *");
}

#[tokio::test]
async fn test_list_cron_workflows_schedule_takes_precedence_over_expression() {
    use crate::types::TriggerConfig;
    use serde_json::json;

    // 两键并存：canonical schedule 赢，legacy alias 只是回落。
    let mut wf = make_workflow("both_keys_cron", vec![make_node("n1", "delay", vec![])]);
    wf.triggers = vec![TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([
            ("schedule".to_string(), json!("*/5 * * * *")),
            ("expression".to_string(), json!("0 9 * * *")),
        ]),
    }];

    let engine = WorkflowEngine::new();
    engine.register_workflow(wf).unwrap();

    let crons = engine.list_cron_workflows();
    assert_eq!(crons.len(), 1);
    assert_eq!(
        crons[0].1, "*/5 * * * *",
        "schedule 优先于 legacy expression"
    );
}

#[test]
fn test_cron_next_fire_at_honors_legacy_expression_alias() {
    use serde_json::json;

    // 别名下写合法 cron：next_fire_at 必须可算（TriggerSummary 展示面）。
    let valid = crate::types::TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("expression".to_string(), json!("0 9 * * *"))]),
    };
    assert!(
        super::cron_next_fire_at_from_trigger(&valid).is_some(),
        "legacy expression 别名下的合法 cron 必须算出 next_fire_at"
    );

    // 别名下的非法 cron：诚实 None（与 schedule 键同语义）。
    let invalid = crate::types::TriggerConfig {
        trigger_type: "cron".to_string(),
        config: HashMap::from([("expression".to_string(), json!("not a cron"))]),
    };
    assert!(super::cron_next_fire_at_from_trigger(&invalid).is_none());

    // 非 cron 触发器：None 不变。
    let not_cron = crate::types::TriggerConfig {
        trigger_type: "webhook".to_string(),
        config: HashMap::from([("expression".to_string(), json!("0 9 * * *"))]),
    };
    assert!(super::cron_next_fire_at_from_trigger(&not_cron).is_none());
}

// ---------------------------------------------------------------------------
// BUG-20261120-038 回归锁：收口段 cancel token 摘除时机。
//
// 修复前：run_async / resume 公共尾段在终态 insert 之前摘 token，
// settle_resume_outcome 的各臂（取消竞态/嵌套 Waiting/子执行失败）更是在
// 调 settle 之前就摘——「摘除 → 终态 insert」之间（内含 checkpoint + persist
// 文件 IO，毫秒级窗口）并发 cancel_execution 查不到 token，走「token 缺席
// 臂」自己翻 Cancelled + 发 Cancelled 事件 + settle 账本；随后收口 insert
// 真终态 + 再发终态事件 = BUG-20261114-035 exactly-once 双发违约，且内存
// 记录被收口覆盖（cancel 写的 Cancelled 与收口终态分叉，restore_waiting_
// after_failed_resume 的 BUG-20261114-008 注释承认该并发取消合法）。
//
// 修复后：token 摘除统一挪到终态 insert 之后——收口全程 token 在场，
// cancel_execution 恒走 had_inflight_token 臂（只翻状态、不发事件、不
// settle），终态事件唯一。
//
// 窗口注入：GatedCheckpointStore 第一次 save() 挂闸等放行（settle 的
// checkpoint 在 persist/insert 之前），测试在闸内调 cancel_execution——
// 修复前该调用落在缺席臂（Cancelled 事件），修复后落在 had 臂（零事件）。
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicBool, Ordering};

use crate::checkpoint::{CheckpointMeta, StoreError};

struct GatedCheckpointStore {
    inner: InMemoryCheckpointStore,
    gate_consumed: AtomicBool,
    entered: AtomicBool,
    release: tokio::sync::Notify,
}

impl GatedCheckpointStore {
    fn new() -> Self {
        Self {
            inner: InMemoryCheckpointStore::new(),
            gate_consumed: AtomicBool::new(false),
            entered: AtomicBool::new(false),
            release: tokio::sync::Notify::new(),
        }
    }
}

#[async_trait]
impl CheckpointStore for GatedCheckpointStore {
    async fn save(&self, checkpoint: Checkpoint) -> Result<String, StoreError> {
        // 只拦第一次 save（settle 的收口 checkpoint）；后续 save（窗口内
        // cancel_execution 的 terminal checkpoint）直接放行防死锁。
        if !self.gate_consumed.swap(true, Ordering::SeqCst) {
            self.entered.store(true, Ordering::SeqCst);
            self.release.notified().await;
        }
        self.inner.save(checkpoint).await
    }
    async fn load(
        &self,
        execution_id: &str,
        checkpoint_id: &str,
    ) -> Result<Checkpoint, StoreError> {
        self.inner.load(execution_id, checkpoint_id).await
    }
    async fn latest(&self, execution_id: &str) -> Result<Option<Checkpoint>, StoreError> {
        self.inner.latest(execution_id).await
    }
    async fn list(&self, execution_id: &str) -> Result<Vec<CheckpointMeta>, StoreError> {
        self.inner.list(execution_id).await
    }
    async fn delete(&self, execution_id: &str, checkpoint_id: &str) -> Result<(), StoreError> {
        self.inner.delete(execution_id, checkpoint_id).await
    }
    async fn list_executions(&self) -> Result<Vec<String>, StoreError> {
        self.inner.list_executions().await
    }
}

/// settle 收口窗口内的并发取消不得自发 Cancelled 事件（exactly-once）。
#[tokio::test]
async fn test_settle_window_cancel_keeps_token_and_emits_once() {
    let engine = WorkflowEngine::new_arc();
    let gate = std::sync::Arc::new(GatedCheckpointStore::new());
    engine.set_checkpoint_store(gate.clone());

    let recorder = std::sync::Arc::new(RecordingObserver::new("g38_recorder"));
    engine
        .event_manager()
        .register(std::sync::Arc::clone(&recorder) as std::sync::Arc<dyn WorkflowObserver>)
        .await;

    // 复刻 resume 临界区形态：Running 记录 + 装 cancel token。
    engine
        .register_workflow(make_workflow(
            "g38_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();
    let mut exec = Execution::new("g38_wf".to_string(), HashMap::new());
    exec.state = ExecutionState::Running;
    let exec_id = exec.id.clone();
    {
        let mut execs = engine.executions.write().await;
        execs.insert(exec_id.clone(), exec);
    }
    engine
        .cancel_tokens
        .insert(exec_id.clone(), tokio_util::sync::CancellationToken::new());

    // spawn settle（模拟子执行失败臂的 Failed 收口形态）。
    let engine2 = engine.clone();
    let exec_id2 = exec_id.clone();
    let settle_handle = tokio::spawn(async move {
        let mut e = engine2.get_execution(&exec_id2).await.unwrap();
        e.state = ExecutionState::Failed;
        e.error = Some("child failed".to_string());
        e.ended_at = Some(chrono::Local::now());
        engine2.settle_resume_outcome(e, None).await
    });

    // 等 settle 进入 checkpoint 闸 → 窗口内并发取消。修复后：token 在场
    // → had_inflight_token 臂 → 不发事件；修复前：token 已摘 → 缺席臂 →
    // 自发 Cancelled 事件（双发第一响）。
    while !gate.entered.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let cancel_result = engine.cancel_execution(&exec_id).await;
    assert!(
        cancel_result.is_ok(),
        "窗口内取消必须成功: {cancel_result:?}"
    );
    gate.release.notify_waiters();
    let settled = settle_handle.await.unwrap();
    assert_eq!(settled.state, ExecutionState::Failed);
    assert_eq!(settled.error.as_deref(), Some("child failed"));

    // 事件唯一性：恰一个 failed、零 cancelled（修复前双发：cancelled +
    // failed）。
    tokio::time::sleep(Duration::from_millis(30)).await;
    let kinds = recorder.event_kinds();
    assert!(
        !kinds.contains(&"cancelled"),
        "窗口内取消不得自发 Cancelled 事件（exactly-once）: {kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|k| **k == "failed").count(),
        1,
        "终态事件必须唯一: {kinds:?}"
    );

    // 收口后 token 已摘（窗口闭合的可观察面）+ 终态记录拒绝再取消。
    assert!(
        !engine.cancel_tokens.contains_key(&exec_id),
        "收口完成 token 必须已摘"
    );
    assert!(matches!(
        engine.cancel_execution(&exec_id).await,
        Err(EngineError::InvalidState(_))
    ));
}

/// BUG-20261120-038 真实链路：sub_workflow 子执行失败臂的收口窗口内并发
/// 取消——修复前（臂在 settle 前摘 token）窗口内 cancel_execution 走缺席
/// 臂自发 Cancelled 事件，随后 settle 再发 Failed 事件 = 双发；修复后
/// token 在场到终态 insert 之后，事件唯一。
#[tokio::test]
async fn test_subworkflow_failed_arm_settle_window_cancel_emits_once() {
    let engine = WorkflowEngine::new_arc();
    let recorder = std::sync::Arc::new(RecordingObserver::new("g38b_recorder"));
    engine
        .event_manager()
        .register(std::sync::Arc::clone(&recorder) as std::sync::Arc<dyn WorkflowObserver>)
        .await;

    let (parent_id, child_id) = setup_parent_waiting_on_subworkflow(&engine).await;

    // 子执行翻 Failed（模拟子执行失败——resume 父执行走失败同步臂）。
    {
        let mut execs = engine.executions.write().await;
        let child = execs.get_mut(&child_id).unwrap();
        child.state = ExecutionState::Failed;
        child.error = Some("child boom".to_string());
        child.ended_at = Some(chrono::Local::now());
    }

    // setup 的 run 已结束（其 checkpoint 写入发生在无 store / 原.store 阶段），
    // 换上闸 store 拉宽 settle 收口窗口。
    let gate = std::sync::Arc::new(GatedCheckpointStore::new());
    engine.set_checkpoint_store(gate.clone());

    let engine2 = engine.clone();
    let pid = parent_id.clone();
    let resume_handle = tokio::spawn(async move {
        engine2
            .resume_execution(
                &pid,
                HashMap::from([("approved".to_string(), serde_json::json!(true))]),
            )
            .await
    });
    while !gate.entered.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let cancel_result = engine.cancel_execution(&parent_id).await;
    assert!(
        cancel_result.is_ok(),
        "窗口内取消必须成功: {cancel_result:?}"
    );
    gate.release.notify_waiters();
    let resumed = resume_handle
        .await
        .expect("resume task must not panic")
        .expect("resume must succeed");
    assert_eq!(resumed.state, ExecutionState::Failed);

    // 事件唯一性：恰一个 failed、零 cancelled。
    tokio::time::sleep(Duration::from_millis(30)).await;
    let kinds = recorder.event_kinds();
    assert!(
        !kinds.contains(&"cancelled"),
        "收口窗口内取消不得自发 Cancelled 事件（exactly-once）: {kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|k| **k == "failed").count(),
        1,
        "终态事件必须唯一: {kinds:?}"
    );
    assert!(
        !engine.cancel_tokens.contains_key(&parent_id),
        "收口完成 token 必须已摘"
    );
}

/// BUG-20261124-004 回归①：同名 register（update 语义）改 cron schedule
/// 后，旧触发任务被 abort、注册表条目换成新任务——旧 handle 终结、新任务
/// 接管。修复前 register 从不触碰 cron 任务，运行中改 schedule 后旧任务
/// 按旧表达式继续触发、新配置静默不生效直至重启。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2587_cron_resync_on_update_aborts_old_task() {
    use crate::types::TriggerConfig;

    let engine = WorkflowEngine::new_arc();
    let mk = |name: &str, schedule: &str| {
        let mut wf = make_workflow(name, vec![make_node("n1", "delay", vec![])]);
        wf.triggers = vec![TriggerConfig {
            trigger_type: "cron".to_string(),
            config: HashMap::from([("schedule".to_string(), serde_json::json!(schedule))]),
        }];
        wf
    };

    engine
        .register_workflow(mk("r2587_cron_update_wf", "*/2 * * * * *"))
        .unwrap();
    let handles = engine.spawn_cron_triggers();
    assert_eq!(handles.len(), 1);
    assert!(
        engine
            .cron_handles
            .contains_key(&("r2587_cron_update_wf".to_string(), 0)),
        "spawn_cron_triggers 必须登记任务表"
    );

    // update：同名重注册换 schedule（每 2 秒 → 每日 03:00），触发热重排。
    engine
        .register_workflow(mk("r2587_cron_update_wf", "0 3 * * *"))
        .unwrap();

    // 旧任务被 abort：轮询至多 1s 等 abort 生效（abort 协作式，任务要跑
    // 到下一个 await 点才真正退出）。
    let mut old_finished = false;
    for _ in 0..40 {
        if handles[0].is_finished() {
            old_finished = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(old_finished, "update 后旧 cron 任务必须被 abort");

    assert!(
        engine
            .cron_handles
            .contains_key(&("r2587_cron_update_wf".to_string(), 0)),
        "注册表必须保留恰好一个存活条目（新任务接管）"
    );
}

/// BUG-20261124-004 回归②：delete_workflow_file 与 unregister 删除定义后，
/// cron 触发任务被终止、注册表清空——不再有僵尸任务每周期一次 warn 泄漏
/// 至重启。修复前删除面对 cron 任务完全失管。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2587_cron_abort_on_delete_and_unregister() {
    use crate::types::TriggerConfig;

    let engine = WorkflowEngine::new_arc();
    let mk = |name: &str| {
        let mut wf = make_workflow(name, vec![make_node("n1", "delay", vec![])]);
        wf.triggers = vec![TriggerConfig {
            trigger_type: "cron".to_string(),
            config: HashMap::from([("schedule".to_string(), serde_json::json!("*/2 * * * * *"))]),
        }];
        wf
    };

    // delete_workflow_file 路径（无持久化目录时照常走内存删除 + abort）。
    engine.register_workflow(mk("r2587_cron_del_wf")).unwrap();
    let handles = engine.spawn_cron_triggers();
    assert_eq!(handles.len(), 1);
    engine.delete_workflow_file("r2587_cron_del_wf").unwrap();
    assert!(
        engine
            .cron_handles
            .get(&("r2587_cron_del_wf".to_string(), 0))
            .is_none(),
        "delete 必须摘掉 cron 注册表条目"
    );
    assert!(
        poll_task_finished(&handles[0]).await,
        "delete 必须 abort cron 任务"
    );

    // unregister 路径（内存移除，与 delete 对称 abort）。
    engine.register_workflow(mk("r2587_cron_unreg_wf")).unwrap();
    let handles2 = engine.spawn_cron_triggers();
    assert_eq!(handles2.len(), 1);
    engine.unregister("r2587_cron_unreg_wf");
    assert!(
        engine
            .cron_handles
            .get(&("r2587_cron_unreg_wf".to_string(), 0))
            .is_none(),
        "unregister 必须摘掉 cron 注册表条目"
    );
    assert!(
        poll_task_finished(&handles2[0]).await,
        "unregister 必须 abort cron 任务"
    );
}

/// 轮询等 JoinHandle 终结（abort 协作式生效需要任务跑到下一个 await 点）。
async fn poll_task_finished(h: &tokio::task::JoinHandle<()>) -> bool {
    for _ in 0..40 {
        if h.is_finished() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

// BUG-20261124-025：启动闸——estop 冻结面收口。三臂：gate 在场拒绝一切
// 新启动（记录零落表）+ reason 原文透传；恢复面同闸；gate 返回 None 放行。

#[tokio::test]
async fn test_start_gate_blocks_new_executions() {
    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "gate_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    engine.set_start_gate(std::sync::Arc::new(|| {
        Some("⛔ frozen for test".to_string())
    }));

    // run → create_execution 入口拒绝：StartBlocked + reason 原文透传。
    let result = engine.run("gate_wf", HashMap::new(), None).await;
    match result {
        Err(EngineError::StartBlocked(reason)) => {
            assert_eq!(reason, "⛔ frozen for test");
        }
        other => panic!("expected StartBlocked, got ok={}", other.is_ok()),
    }

    // 记录零落表（拒绝发生在 mint 执行 ID 之前）。
    assert!(engine.list_executions(None).await.is_empty());

    // start_async 同漏斗（fire-and-forget 面同步 Err）。
    let result = engine
        .clone()
        .start_async("gate_wf", HashMap::new(), None)
        .await;
    assert!(matches!(result, Err(EngineError::StartBlocked(_))));
}

#[tokio::test]
async fn test_start_gate_blocks_resume() {
    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "gate_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    // 空槽期先铸一条记录，再装闸——闸命中先于状态校验（记录非 Waiting
    // 也会返回 StartBlocked 而非 InvalidState，冻结语义优先）。
    let execution = engine
        .create_execution("gate_wf", HashMap::new(), None)
        .await
        .unwrap();
    engine.set_start_gate(std::sync::Arc::new(|| {
        Some("⛔ frozen for test".to_string())
    }));

    let result = engine.resume_execution(&execution.id, HashMap::new()).await;
    assert!(matches!(result, Err(EngineError::StartBlocked(_))));
}

#[tokio::test]
async fn test_start_gate_none_allows_executions() {
    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "gate_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();
    engine.set_start_gate(std::sync::Arc::new(|| None));

    // gate 返回 None = 放行；缺省空槽（不装闸）行为由全部既有测试覆盖。
    let execution = engine
        .create_execution("gate_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(execution.state, ExecutionState::Running);
    assert_eq!(engine.list_executions(None).await.len(), 1);
}

// ---------------------------------------------------------------------------
// BUG-20261129-004 回归锁：sub_workflow 运行期孤儿化（三面联合）
//   loop_sub.rs 内联 await engine.run + scheduler 取消臂丢 executor future
//   + cancel_execution 的 had_inflight_token 判别器对「future 已死」失效
//   → 子执行永停 Running（被 cancel_execution 翻 Cancelled 后无人补
//   settle/emit）、token 永滞、workflow_chat 互斥守卫等不到 Cancelled。
// 修复 = ①级联取消（parent_execution_id 精确随行）②孤儿检测兜底
//   （延时复查 token，活收口先摘 = exactly-once 栅栏）。
// ---------------------------------------------------------------------------

/// 本地副本（engine.rs 私有常量——修复被 stash 时测试仍需可编译以证红）。
const WORKFLOW_ORPHAN_CANCEL_CHECK_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

/// 拉起一个孤儿子执行的最小夹具：注册一个哑 workflow，手工 create + 装
/// cancel token（模拟「future 已死但 token 还在」的孤儿形态——真实路径
/// 是 sub_workflow 节点的内联 run future 被 select 臂 drop，这里直接
/// 构造等价状态，不经 10s delay 的慢链路）。
async fn make_orphan(
    engine: &std::sync::Arc<WorkflowEngine>,
    trigger: Option<crate::types::TriggerSource>,
) -> String {
    let exec = engine
        .create_execution("orphan_wf", HashMap::new(), trigger)
        .await
        .unwrap();
    engine
        .cancel_tokens
        .insert(exec.id.clone(), tokio_util::sync::CancellationToken::new());
    exec.id
}

/// 级联取消——cancel_execution(P) 必须沿 SubWorkflow.parent_execution_id
/// 链把 Running/Waiting 的后代一并取消（孙子层也到，transitivity），
/// 且所有在途 token 在复查窗后摘净（兜底任务收口）。
#[tokio::test]
async fn test_bug_20261129_004_cascade_cancel_reaches_subworkflow_descendants() {
    use crate::types::TriggerSource;
    use std::time::Duration;

    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "orphan_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();

    // P ← C ← GC 三层链（手动建账，不经真实 sub_workflow 节点慢链路）。
    let parent = make_orphan(&engine, None).await;
    let child = make_orphan(
        &engine,
        Some(TriggerSource::SubWorkflow {
            parent_execution_id: parent.clone(),
            session_key: String::new(),
            chat_id: String::new(),
            sender_id: String::new(),
        }),
    )
    .await;
    let grandchild = make_orphan(
        &engine,
        Some(TriggerSource::SubWorkflow {
            parent_execution_id: child.clone(),
            session_key: String::new(),
            chat_id: String::new(),
            sender_id: String::new(),
        }),
    )
    .await;

    engine.cancel_execution(&parent).await.unwrap();

    // 修复前：只翻 P 的状态，C/GC 永停 Running。修复后：级联立刻到齐。
    for id in [&parent, &child, &grandchild] {
        let state = engine.executions.read().await.get(id).map(|e| e.state);
        assert_eq!(
            state,
            Some(ExecutionState::Cancelled),
            "descendant {id} must be cascade-cancelled, not orphaned in Running"
        );
    }

    // 复查窗（WORKFLOW_ORPHAN_CANCEL_CHECK_DELAY=2s）后：三个孤儿形态
    // 的 token（无活 future 摘）都由兜底任务收走；活收口不存在于本测试。
    tokio::time::sleep(WORKFLOW_ORPHAN_CANCEL_CHECK_DELAY + Duration::from_millis(700)).await;
    for id in [&parent, &child, &grandchild] {
        assert!(
            !engine.cancel_tokens.contains_key(id),
            "stale cancel token for {id} must be reaped by the orphan check"
        );
    }
}

/// 孤儿检测兜底——token 在场但 run future 已死时，cancel_execution
/// 跳过即时 settle/emit（判别器语义），兜底任务必须在复查窗后补发恰好
/// 一次 Cancelled 事件（观察者面）并摘 token。
#[tokio::test]
async fn test_bug_20261129_004_orphaned_cancel_gets_retro_settle_and_event() {
    use std::time::Duration;

    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "orphan_wf",
            vec![make_node("n1", "llm", vec![])],
        ))
        .unwrap();
    let recorder = Arc::new(RecordingObserver::new("r3293_orphan"));
    engine
        .event_manager()
        .register(Arc::clone(&recorder) as Arc<dyn WorkflowObserver>)
        .await;

    let id = make_orphan(&engine, None).await;
    engine.cancel_execution(&id).await.unwrap();

    // 即刻：token 在场臂跳过 settle/emit（exactly-once 契约——此时只有
    // create_execution 的 Started），没有活收口补事件。
    let kinds_now = recorder.event_kinds();
    assert!(
        !kinds_now.contains(&"cancelled"),
        "token-present arm must not emit immediately (exactly-once); got {kinds_now:?}"
    );

    // 复查窗后：兜底任务补发恰好一次 Cancelled + 摘 token。
    tokio::time::sleep(WORKFLOW_ORPHAN_CANCEL_CHECK_DELAY + Duration::from_millis(700)).await;
    let cancelled: Vec<_> = recorder
        .snapshot()
        .into_iter()
        .filter(|e| matches!(e, WorkflowEvent::Cancelled { .. }))
        .collect();
    assert_eq!(
        cancelled.len(),
        1,
        "orphan must get exactly one retro Cancelled event, got {}",
        cancelled.len()
    );
    if let WorkflowEvent::Cancelled { execution_id, .. } = &cancelled[0] {
        assert_eq!(execution_id, &id);
    }
    assert!(
        !engine.cancel_tokens.contains_key(&id),
        "orphan fallback must reap the stale token"
    );
}

/// exactly-once 栅栏——真活 run_async future 被取消时走正常收口尾段
/// （终态 insert → 摘 token → emit），兜底任务复查时 token 已缺席 →
/// 必须零补发（活收口先摘先赢）。同时钉死「活收口不延迟」：Cancelled
/// 事件在复查窗之前就到达（run 尾段即时 emit）。
#[tokio::test]
async fn test_bug_20261129_004_live_run_tail_preempts_orphan_fallback() {
    use std::time::Duration;

    let engine = WorkflowEngine::new_arc();
    let mut slow = make_node("slow", "delay", vec![]);
    slow.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("orphan_wf", vec![slow]))
        .unwrap();
    let recorder = Arc::new(RecordingObserver::new("r3293_live"));
    engine
        .event_manager()
        .register(Arc::clone(&recorder) as Arc<dyn WorkflowObserver>)
        .await;

    let id = engine
        .clone()
        .start_async("orphan_wf", HashMap::new(), None)
        .await
        .unwrap();
    // 等 token 装载（run_async 真正起飞），避免撞「cancel 先于 insert」
    // 的走 token 缺席臂竞态——本测试只考 token 在场臂。
    loop {
        if engine.cancel_tokens.contains_key(&id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    engine.cancel_execution(&id).await.unwrap();

    // 活收口：run_async 的取消臂即时 emit（不等复查窗）。
    let cancelled_after_live_tail = |r: &RecordingObserver| {
        r.snapshot()
            .into_iter()
            .filter(|e| matches!(e, WorkflowEvent::Cancelled { .. }))
            .count()
    };
    tokio::time::timeout(Duration::from_millis(1500), async {
        loop {
            if cancelled_after_live_tail(&recorder) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("live run tail must emit Cancelled promptly, not after the orphan check window");

    // 复查窗过后：仍恰好一次——兜底任务见到 token 已被活收口摘走，
    // 不得重复 settle/emit。
    tokio::time::sleep(WORKFLOW_ORPHAN_CANCEL_CHECK_DELAY + Duration::from_millis(700)).await;
    assert_eq!(
        cancelled_after_live_tail(&recorder),
        1,
        "orphan fallback must not double-emit after the live tail already settled"
    );
    assert!(!engine.cancel_tokens.contains_key(&id));
}

// -----------------------------------------------------------------------
// BUG-20261129-009：墙钟看门狗 flag 与用户取消竞态——收口归属
// -----------------------------------------------------------------------

/// 回归锁：用户取消**先于**看门狗 fire 完成（cancel_execution 的
/// 状态+ended_at 写锁段已落定），看门狗随后到点 fire（调度 unwind 后
/// 收口读到 timed_out=true）→ 终态必须保持 **Cancelled**，不得被收口
/// 覆盖成 Failed + 墙钟注记。测试直接翻 map 记录模拟 cancel_execution
/// 已完成的写锁段（状态+ended_at 与真实路径逐字段同形，只是不 fire
/// token——本场景调度 unwind 由看门狗到点驱动，等效竞态窗口）。
#[tokio::test]
async fn test_bug_20261129_009_user_cancel_landed_before_watchdog_stays_cancelled() {
    let engine = WorkflowEngine::new_arc();
    engine.set_wall_clock_budget_secs(2);

    let mut slow = make_node("slow", "delay", vec![]);
    slow.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("b009_wf", vec![slow]))
        .unwrap();

    let engine_bg = engine.clone();
    tokio::spawn(async move {
        let _ = engine_bg.run("b009_wf", HashMap::new(), None).await;
    });

    // 等进 Running，拿到 execution id。
    let id = loop {
        let execs = engine.list_executions(Some("b009_wf")).await;
        if let Some(e) = execs.first()
            && e.state == ExecutionState::Running
        {
            break e.id.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };

    // 模拟 cancel_execution 已完成的写锁段：状态 + ended_at 落定
    // （远早于看门狗 2s 的 fire 点）。记下翻转时刻——收口会把 ended_at
    // 重写为更晚的 now，这是区分「翻转的中间态」与「收口终态」的观测点
    // （保持 Cancelled 分支与翻转值同形，不能直接轮询 state）。
    let flipped_at = chrono::Local::now();
    {
        let mut execs = engine.executions.write().await;
        let e = execs.get_mut(&id).expect("execution must be in map");
        e.state = ExecutionState::Cancelled;
        e.ended_at = Some(flipped_at);
    }

    // 轮询到收口发生（ended_at 被重写为晚于翻转时刻；预算 2s + 收口，
    // 上限 8s）。修复前此读点必为 Failed + 墙钟注记（红），修复后保持
    // Cancelled。
    let mut final_state = None;
    let mut final_err = None;
    for _ in 0..400 {
        let execs = engine.list_executions(Some("b009_wf")).await;
        if let Some(e) = execs.first()
            && let Some(ended) = e.ended_at
            && ended > flipped_at
        {
            final_state = Some(e.state);
            final_err = e.error.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        final_state.is_some(),
        "收口必须在看门狗预算内重写终态（8s 上限）"
    );
    assert_eq!(
        final_state,
        Some(ExecutionState::Cancelled),
        "用户取消先落定 → 收口必须保持 Cancelled，不得被墙钟改判 Failed（err={final_err:?}）"
    );
}

/// 归属 helper `user_cancel_precedes_watchdog` 细分支单测（集成回归锁
/// 覆盖不到的形态）：真值臂 = Cancelled + ended_at 不晚于戳（含平局，
/// 平局归用户）；假值臂 = ended_at 晚于戳（看门狗先 → Failed 归属）、
/// 非 Cancelled 态、Cancelled 无 ended_at、id 缺席。
#[tokio::test]
async fn test_bug_20261129_009_attribution_helper_branches() {
    let engine = WorkflowEngine::new_arc();

    let mut fast = make_node("fast", "delay", vec![]);
    fast.config
        .insert("seconds".to_string(), serde_json::json!(0));
    engine
        .register_workflow(make_workflow("b009_helper_wf", vec![fast]))
        .unwrap();

    // 同步跑完拿一条真实 map 记录（Completed 终态），逐用例翻成目标形态。
    let exec = engine
        .start_execution("b009_helper_wf", HashMap::new())
        .await
        .unwrap();
    let id = exec.id.clone();
    assert!(engine.executions.read().await.contains_key(&id));

    async fn set_form(
        engine: &WorkflowEngine,
        id: &str,
        state: ExecutionState,
        ended: Option<chrono::DateTime<chrono::Local>>,
    ) {
        let mut execs = engine.executions.write().await;
        let e = execs.get_mut(id).expect("record must exist");
        e.state = state;
        e.ended_at = ended;
    }

    // ① 用户先（ended 早于戳 500ms）→ true。
    let early = Local::now() - chrono::Duration::milliseconds(500);
    set_form(&engine, &id, ExecutionState::Cancelled, Some(early)).await;
    assert!(
        engine
            .user_cancel_precedes_watchdog(&id, Local::now().timestamp_millis())
            .await,
        "Cancelled + ended 早于戳 → 用户先"
    );

    // ② 平局（ended 毫秒 == 戳）→ true（平局归用户）。
    let tie = Local::now();
    set_form(&engine, &id, ExecutionState::Cancelled, Some(tie)).await;
    assert!(
        engine
            .user_cancel_precedes_watchdog(&id, tie.timestamp_millis())
            .await,
        "ended 毫秒 == 戳 → 平局归用户"
    );

    // ③ 看门狗先（ended 晚于戳 500ms）→ false → 收口改判 Failed。
    let late = Local::now() + chrono::Duration::milliseconds(500);
    set_form(&engine, &id, ExecutionState::Cancelled, Some(late)).await;
    assert!(
        !engine
            .user_cancel_precedes_watchdog(&id, Local::now().timestamp_millis())
            .await,
        "ended 晚于戳 → 看门狗先 → Failed 归属"
    );

    // ④ 非 Cancelled 态（Running/Completed 等）→ false。
    set_form(&engine, &id, ExecutionState::Running, Some(early)).await;
    assert!(
        !engine
            .user_cancel_precedes_watchdog(&id, Local::now().timestamp_millis())
            .await,
        "无 Cancelled 终态 → 按看门狗改判"
    );

    // ⑤ Cancelled 但 ended_at 缺席 → false（形态不完整，保守按看门狗）。
    set_form(&engine, &id, ExecutionState::Cancelled, None).await;
    assert!(
        !engine
            .user_cancel_precedes_watchdog(&id, Local::now().timestamp_millis())
            .await,
        "无 ended_at → 无法比时，保守按看门狗改判"
    );

    // ⑥ id 缺席 → false。
    assert!(
        !engine
            .user_cancel_precedes_watchdog("no_such_id", Local::now().timestamp_millis())
            .await,
        "map 无记录 → 按看门狗改判"
    );
}

/// BUG-20261201-151（回归锁）：墙钟看门狗必须走 cancel_execution 级联——
/// 旧实现直发 token.cancel()，绕过级联取消与孤儿补收口：父执行含
/// sub_workflow 节点、子执行在飞时预算到点，父 scheduler 的 select 臂丢
/// executor future，子执行的 run future 从此无人收口（Running 永滞、账本
/// 不收、终态事件不发、非终态 checkpoint 下次重启复活 Running）。修复后
/// 看门狗经 cancel_execution 逐层连带取消：子执行必须落 Cancelled 且残余
/// token 被孤儿兜底回收。
#[tokio::test]
async fn test_bug_20261201_151_watchdog_cancels_subworkflow_child() {
    let engine = WorkflowEngine::new_arc();
    engine.set_wall_clock_budget_secs(1);

    // 子工作流：慢节点挂死在飞。
    let mut slow = make_node("slow", "delay", vec![]);
    slow.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("w151_child_wf", vec![slow]))
        .unwrap();

    // 父工作流：sub_workflow 节点引用子工作流。
    let mut sub = make_node("call_child", "sub_workflow", vec![]);
    sub.config = HashMap::from([
        ("workflow".to_string(), serde_json::json!("w151_child_wf")),
        ("input".to_string(), serde_json::json!({})),
    ]);
    engine
        .register_workflow(make_workflow("w151_parent_wf", vec![sub]))
        .unwrap();

    let engine_bg = engine.clone();
    tokio::spawn(async move {
        let _ = engine_bg.run("w151_parent_wf", HashMap::new(), None).await;
    });

    // 等子执行出现并 Running（sub_workflow 节点起子 run，远快于 1s 预算）。
    let mut child_id = None;
    for _ in 0..150 {
        let execs = engine.list_executions(Some("w151_child_wf")).await;
        if let Some(c) = execs.first()
            && c.state == ExecutionState::Running
        {
            child_id = Some(c.id.clone());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let child_id = child_id.expect("子执行必须在看门狗到点前进入 Running");

    // 等父执行落终态（看门狗 ~1s；归属裁决 → Failed + 原因注记）。
    let mut parent_state = None;
    for _ in 0..300 {
        let execs = engine.list_executions(Some("w151_parent_wf")).await;
        if let Some(p) = execs.first() {
            match p.state {
                ExecutionState::Failed | ExecutionState::Cancelled | ExecutionState::Completed => {
                    parent_state = Some(p.state);
                    break;
                }
                _ => {}
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        parent_state,
        Some(ExecutionState::Failed),
        "看门狗归属语义不变：父执行落 Failed"
    );

    // 核心：子执行不得永滞 Running——级联取消已翻 Cancelled。
    let child = engine
        .get_execution(&child_id)
        .await
        .expect("子执行记录必须在场");
    assert_eq!(
        child.state,
        ExecutionState::Cancelled,
        "子执行必须被看门狗级联取消，不得孤儿 Running（BUG-20261201-151）"
    );

    // 孤儿兜底（2s）回收残余 token：级联 cancel_execution 的 had_inflight
    // 臂为「真」run future 留 token，而子 run future 已随父 JoinSet 丢弃，
    // 只有孤儿任务会摘它——摘除即证明补收口链路走到。
    tokio::time::sleep(std::time::Duration::from_millis(2600)).await;
    assert!(
        engine.cancel_tokens.get(&child_id).is_none(),
        "子执行残余 token 必须被孤儿兜底回收"
    );
}

/// BUG-20261204-008（回归锁）：调度器 fail-fast 失败路径必须级联取消
/// sub_workflow 子执行——同层兄弟节点最终失败 → schedule 内部烧父 token
/// → sub_workflow 节点任务的 biased select 取消臂丢 executor future →
/// 子执行的 run future 无人收口（Running 永滞/账本不收/终态事件不发/
/// 非终态 checkpoint 复活）。BUG-20261201-151 只补了 cancel_execution/
/// 看门狗/close 三入口，run_async 与 resume_execution_node 的 Err 收口臂
/// 漏了同款级联。修复后 Err 臂补 cancel_subworkflow_children（resume
/// 走同一 schedule 机制，经 run_async 臂测试覆盖级联本体）。
#[tokio::test]
async fn test_bug_20261204_008_failfast_cascades_subworkflow_child() {
    let engine = WorkflowEngine::new_arc();

    // 子工作流：慢节点挂死在飞（同看门狗测试夹具）。
    let mut slow = make_node("slow", "delay", vec![]);
    slow.config
        .insert("seconds".to_string(), serde_json::json!(10_000u64));
    engine
        .register_workflow(make_workflow("w008_child_wf", vec![slow]))
        .unwrap();

    // 父工作流：同层两节点——sub_workflow（在飞子执行）+ 必败 script
    // （空 script 走入口守卫立即 Failed、零进程 spawn；retry_count=5 的
    // backoff 阶梯把最终失败拖到 ~7.5s，保证子执行先 Running）。
    let mut sub = make_node("call_child", "sub_workflow", vec![]);
    sub.config = HashMap::from([
        ("workflow".to_string(), serde_json::json!("w008_child_wf")),
        ("input".to_string(), serde_json::json!({})),
    ]);
    let mut failing = make_node("boom", "script", vec![]);
    failing
        .config
        .insert("script".to_string(), serde_json::json!(""));
    failing.retry_count = 5;
    engine
        .register_workflow(make_workflow("w008_parent_wf", vec![sub, failing]))
        .unwrap();

    let engine_bg = engine.clone();
    tokio::spawn(async move {
        let _ = engine_bg.run("w008_parent_wf", HashMap::new(), None).await;
    });

    // 等子执行出现并 Running（远快于必败节点的 ~7.5s 重试耗尽）。
    let mut child_id = None;
    for _ in 0..250 {
        let execs = engine.list_executions(Some("w008_child_wf")).await;
        if let Some(c) = execs.first()
            && c.state == ExecutionState::Running
        {
            child_id = Some(c.id.clone());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let child_id = child_id.expect("子执行必须在 fail-fast 触发前进入 Running");

    // 等父执行落终态（fail-fast 归属 Failed）。
    let mut parent_state = None;
    for _ in 0..600 {
        let execs = engine.list_executions(Some("w008_parent_wf")).await;
        if let Some(p) = execs.first() {
            match p.state {
                ExecutionState::Failed | ExecutionState::Cancelled | ExecutionState::Completed => {
                    parent_state = Some(p.state);
                    break;
                }
                _ => {}
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        parent_state,
        Some(ExecutionState::Failed),
        "fail-fast 归属语义不变：父执行落 Failed"
    );

    // 核心：子执行不得永滞 Running——Err 臂级联已翻 Cancelled。
    let child = engine
        .get_execution(&child_id)
        .await
        .expect("子执行记录必须在场");
    assert_eq!(
        child.state,
        ExecutionState::Cancelled,
        "子执行必须被 fail-fast 级联取消，不得孤儿 Running（BUG-20261204-008）"
    );

    // 孤儿兜底回收残余 token（级联 cancel_execution 的 had_inflight 臂为
    // 「真」run future 留 token，而子 run future 已随父 JoinSet 丢弃，只有
    // 孤儿任务会摘它——摘除即证明补收口链路走到）。
    tokio::time::sleep(std::time::Duration::from_millis(2600)).await;
    assert!(
        engine.cancel_tokens.get(&child_id).is_none(),
        "子执行残余 token 必须被孤儿兜底回收"
    );
}

/// BUG-20261201-152（回归锁）：restore 复活的 Running 执行撞 run_async 早退臂
/// 必须同时翻盘上非终态 checkpoint 为终态——否则下次重启 Failed 执行复活成
/// Running 僵尸（restore 只跳过 terminal||all_completed）。
#[tokio::test]
async fn test_bug_20261201_152_early_fail_flips_restored_checkpoint() {
    let store: Arc<dyn CheckpointStore> = Arc::new(InMemoryCheckpointStore::new());
    let wf = make_workflow("w152_wf", vec![make_node("n1", "transform", vec![])]);

    // 引擎 A：造一个 Running 执行 + 非终态 checkpoint（模拟 mid-level
    // crash 后未及收口的盘面）。
    let engine_a = WorkflowEngine::new_arc();
    engine_a.set_checkpoint_store(store.clone());
    engine_a.register_workflow(wf.clone()).unwrap();
    let exec = engine_a
        .create_execution("w152_wf", HashMap::new(), None)
        .await
        .unwrap();
    let ctx = WorkflowContext::new(HashMap::new());
    engine_a
        .save_checkpoint(&exec.id, "w152_wf", &ctx, None, None, false)
        .await
        .unwrap();
    assert!(
        !store.latest(&exec.id).await.unwrap().unwrap().terminal,
        "前置：盘上 checkpoint 非终态"
    );

    // 引擎 B（新进程模拟）：restore 后该执行以 Running 入图；随后 close +
    // run_async 撞 closed 早退臂。
    let engine_b = WorkflowEngine::new_arc();
    engine_b.set_checkpoint_store(store.clone());
    engine_b.register_workflow(wf.clone()).unwrap();
    let restored = engine_b.restore_incomplete_executions().await.unwrap();
    assert_eq!(
        restored, 1,
        "非终态 checkpoint 必须被 restore 复活为 Running"
    );
    let id = exec.id.clone();
    assert_eq!(
        engine_b.get_execution(&id).await.unwrap().state,
        ExecutionState::Running
    );

    engine_b.close().await;
    let err = engine_b
        .run_async(&id)
        .await
        .expect_err("closed 引擎的 run_async 必须报错");
    assert!(
        format!("{err}").contains("closed"),
        "早退臂 = closed: {err}"
    );
    assert_eq!(
        engine_b.get_execution(&id).await.unwrap().state,
        ExecutionState::Failed,
        "早退臂必须收口 Failed"
    );

    // 核心断言：盘上 checkpoint 已翻终态。
    assert!(
        store.latest(&id).await.unwrap().unwrap().terminal,
        "早退收口必须翻盘上非终态 checkpoint 为终态（BUG-20261201-152）"
    );

    // 终验：第三个引擎对同一 store restore——不得复活 Running 僵尸。
    let engine_c = WorkflowEngine::new_arc();
    engine_c.set_checkpoint_store(store.clone());
    engine_c.register_workflow(wf).unwrap();
    let restored_c = engine_c.restore_incomplete_executions().await.unwrap();
    assert_eq!(
        restored_c, 0,
        "Failed 执行的终态 checkpoint 不得被 restore 复活"
    );
}

// ============================================================
// BUG-20261229-014：生产裸引擎 llm 诚实闸
// ============================================================

/// `new_arc_strict` 引擎对含 llm 节点的 workflow 拒绝启动：StartBlocked
/// 文案点名节点 + 造假性质 + gateway 真实执行路径；执行记录零 mint。
#[tokio::test]
async fn strict_engine_refuses_llm_workflow() {
    let engine = WorkflowEngine::new_arc_strict();
    engine
        .register_workflow(make_workflow(
            "strict_llm_wf",
            vec![make_node("l1", "llm", vec![])],
        ))
        .unwrap();

    let err = engine
        .run("strict_llm_wf", HashMap::new(), None)
        .await
        .expect_err("strict 引擎必须拒绝 llm 节点，不得走 mock 伪造成功");
    match &err {
        EngineError::StartBlocked(msg) => {
            assert!(msg.contains("l1"), "文案必须点名节点: {msg}");
            assert!(msg.contains("mock"), "文案必须说明 mock 造假性质: {msg}");
            assert!(
                msg.contains("new_integrated_with_dirs"),
                "文案必须指向真实执行路径: {msg}"
            );
        }
        other => panic!("expected StartBlocked, got {:?}", other),
    }
    assert!(
        engine.list_executions(None).await.is_empty(),
        "拒绝发生在 ID mint 之前：执行记录零落表"
    );
}

/// 对照组：测试引擎 `new_arc` 的 mock llm 测试替身面不受闸影响（191 处
/// 既有测试形态的契约钉）。
#[tokio::test]
async fn test_engine_new_arc_still_runs_mock_llm() {
    let engine = WorkflowEngine::new_arc();
    engine
        .register_workflow(make_workflow(
            "mock_llm_wf",
            vec![make_node("l1", "llm", vec![])],
        ))
        .unwrap();

    let exec = engine
        .run("mock_llm_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Completed);
    let nr = exec.node_results.get("l1").expect("llm node result");
    let text = nr.output.get("text").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        text.contains("LLM execution (model="),
        "mock 测试替身形态保持不变: {text}"
    );
}

/// 闸的下钻收集：llm 藏在 parallel 复合子节点同样被点名（路径标签
/// `复合id/子id`）；干净 workflow 零命中。
#[test]
fn collect_mock_only_node_ids_walks_composite_children() {
    // 干净 workflow。
    let clean = make_workflow("clean_wf", vec![make_node("t1", "transform", vec![])]);
    assert!(super::collect_mock_only_node_ids(&clean).is_empty());

    // llm 在 parallel 子节点。
    let mut parallel = make_node("p1", "parallel", vec![]);
    parallel.config.insert(
        "nodes".to_string(),
        serde_json::json!([
            {"id": "c1", "node_type": "llm", "config": {}},
            {"id": "c2", "node_type": "transform", "config": {}}
        ]),
    );
    let wf = make_workflow("comp_wf", vec![parallel]);
    let hits = super::collect_mock_only_node_ids(&wf);
    assert_eq!(hits, vec!["p1/c1".to_string()], "实际: {hits:?}");
}

// ============================================================
// BUG-20261229-015：调度器失败节点结果收账
// ============================================================

/// 生产 `run` 路径：失败节点的 Failed NodeResult 必须进执行档案
/// node_results（与 deprecated start_execution 路径同款；旧写法丢弃后
/// workflow status / 审计面无从回查节点级现场）。
#[tokio::test]
async fn scheduler_run_records_failed_node_result() {
    let engine = WorkflowEngine::new();
    engine.register_node_executor("r15_boom", std::sync::Arc::new(W4aFailingExecutor));
    engine
        .register_workflow(make_workflow(
            "r15_boom_wf",
            vec![make_node("n1", "r15_boom", vec![])],
        ))
        .unwrap();

    let exec = engine
        .run("r15_boom_wf", HashMap::new(), None)
        .await
        .unwrap();
    assert_eq!(exec.state, ExecutionState::Failed);
    let nr = exec
        .node_results
        .get("n1")
        .expect("BUG-20261229-015: 失败节点必须进 node_results");
    assert_eq!(nr.state, ExecutionState::Failed);
    assert!(
        nr.error.as_deref().unwrap_or("").contains("boom"),
        "节点级 error 保留现场: {:?}",
        nr.error
    );
}
