//! Workflow scheduler - Topological sort and level-based DAG execution.
//!
//! Mirrors the Go `scheduler.go` with topological sort that produces execution
//! levels for parallel node execution, and a `Schedule` function that runs
//! nodes level-by-level with retry support.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use async_trait::async_trait;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::context::WorkflowContext;
use crate::nodes::{NodeExecutor, NodeExecutorRegistry};
use crate::types::{Edge, ExecutionState, NodeDef, NodeResult};

/// 单节点「重试 + 超时」执行共用函数（B62，2026-12-27）。
///
/// 此前重试/超时逻辑内联在 scheduler 的顶层节点 JoinSet 闭包里，复合节点
/// （loop/parallel）的内联子节点层不经过 scheduler——子节点 `retry_count`/
/// `timeout` 是死配置（BUG-20261129-008：解析器接受、validate 不拒、执行
/// 路径无视，作者写 retry_count=3 期待重试 → 静默零重试首败即终）。
/// 收口 = 抽出本函数，scheduler 顶层与复合执行器子节点调用同源消费。
///
/// 语义（与原内联块逐行一致）：
/// - `retry_count` 次（`0..=max_retries`），attempt 间退避 `(n+1)*500ms`；
/// - 每次 attempt 单独包 `timeout_duration()`（超时 future 中途丢弃重试）；
/// - 全程监听 `cancel`（attempt 前 / select 双臂 / 退避 sleep 三处）；
/// - Failed 态 `error` 缺省合成诚实占位文案（BUG-20261123-030：Failed+None
///   不得被当成功收账——三方 register_node_executor 对 NodeResult 无
///   schema 约束，Failed+None 可达）。
///
/// 返回 `(last_result, last_error)`：成功 = `(Some, None)`；Failed/耗尽 =
/// `(Some(failed_r), Some(err))` 或 `(None, Some(err))`；取消可能 =
/// `(None, None)`（调用方按各自取消语义收账）。
pub(crate) async fn execute_node_with_retry_timeout(
    executor: &dyn NodeExecutor,
    node: &NodeDef,
    ctx: &HashMap<String, serde_json::Value>,
    wf_ctx: &WorkflowContext,
    cancel: &CancellationToken,
) -> (Option<NodeResult>, Option<String>) {
    let max_retries = node.retry_count;
    let node_timeout = node.timeout_duration();
    let mut last_result = None;
    let mut last_error: Option<String> = None;

    for attempt in 0..=max_retries {
        if cancel.is_cancelled() {
            break;
        }

        let result = if let Some(dur) = node_timeout {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                r = timeout(dur, executor.execute(node, ctx, wf_ctx)) => {
                    match r {
                        Ok(inner) => inner,
                        Err(_) => Err(format!("node {:?} timed out after {:?}", node.id, dur)),
                    }
                }
            }
        } else {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                r = executor.execute(node, ctx, wf_ctx) => r,
            }
        };

        match result {
            Ok(r) if r.state != ExecutionState::Failed => {
                last_result = Some(r);
                last_error = None;
                break;
            }
            Ok(r) => {
                // BUG-20261123-030：executor 返回 Failed 但 error
                // 为 None 不得被当成功收账。三方
                // register_node_executor 对 NodeResult 无 schema
                // 约束，Failed+None 可达；旧实现 last_error =
                // None 使收集侧命中 (Some, None) 成功臂——Failed
                // 节点的 output 照常写入下游变量、工作流继续跑，
                // 失败被静默吞掉。error 缺省合成诚实占位文案
                // （与 Failed-with-error 同走重试/失败路径）。
                let err = r.error.clone().unwrap_or_else(|| {
                    format!(
                        "node {:?} reported Failed state without an error detail",
                        node.id
                    )
                });
                last_result = Some(r);
                last_error = Some(err);
            }
            Err(e) => {
                last_error = Some(e);
            }
        }

        // Backoff before retry, but bail if cancelled during sleep.
        if attempt < max_retries {
            let backoff = Duration::from_millis((attempt as u64 + 1) * 500);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(backoff) => {}
            }
        }
    }

    (last_result, last_error)
}

/// Optional progress hook invoked by the scheduler after each level finishes.
///
/// Used by the engine (1b step 6) to persist a checkpoint of the current
/// `wf_ctx` between levels so an interrupted execution can resume without
/// re-running completed nodes.
///
/// The hook receives the workflow context as it stands *after* the level's
/// results have been merged in. Implementations must be cheap — they run on
/// the scheduler's task, blocking further levels until they return.
#[async_trait]
pub trait ProgressHook: Send + Sync {
    async fn on_level_completed(&self, wf_ctx: &WorkflowContext);
}
/// Performs a topological sort on the workflow graph.
///
/// Returns execution levels where each level contains node IDs that can be
/// executed in parallel. Returns an error if a cycle is detected.
pub fn topological_sort(nodes: &[NodeDef], edges: &[Edge]) -> Result<Vec<Vec<String>>, String> {
    let mut in_degree: HashMap<String, usize> = HashMap::new();
    let mut adjacency: HashMap<String, Vec<String>> = HashMap::new();
    let mut node_ids: HashSet<String> = HashSet::new();

    for n in nodes {
        node_ids.insert(n.id.clone());
        in_degree.insert(n.id.clone(), 0);
    }

    for e in edges {
        adjacency
            .entry(e.from_node.clone())
            .or_default()
            .push(e.to_node.clone());
        *in_degree.entry(e.to_node.clone()).or_insert(0) += 1;
    }

    // Account for DependsOn
    for n in nodes {
        for dep in &n.depends_on {
            adjacency.entry(dep.clone()).or_default().push(n.id.clone());
            *in_degree.entry(n.id.clone()).or_insert(0) += 1;
        }
    }

    // Kahn's algorithm with level tracking
    let mut levels: Vec<Vec<String>> = Vec::new();
    let mut queue: Vec<String> = in_degree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(id, _)| id.clone())
        .collect();

    let mut visited = 0;

    while !queue.is_empty() {
        levels.push(queue.clone());
        let mut next_queue = Vec::new();

        for id in &queue {
            visited += 1;
            if let Some(neighbors) = adjacency.get(id) {
                for neighbor in neighbors {
                    if let Some(deg) = in_degree.get_mut(neighbor) {
                        *deg -= 1;
                        if *deg == 0 {
                            next_queue.push(neighbor.clone());
                        }
                    }
                }
            }
        }

        queue = next_queue;
    }

    if visited != node_ids.len() {
        return Err("cycle detected in workflow graph".to_string());
    }

    Ok(levels)
}

/// Build a flat context map from the workflow context.
///
/// Combines workflow input, variables, and previous node result outputs into
/// a single HashMap suitable for passing to node executors. For node outputs,
/// each field is stored as `node_id.field` so downstream nodes can reference
/// them.
///
/// **Merge order matters**: input < variables < node_results. If a key is
/// claimed by multiple stores, the later store wins — so a workflow author
/// can't accidentally shadow `node_id.field` references by naming a variable
/// `some_node.x`, and a `set_var` call can't be silently overwritten by a
/// stale input field of the same name. Trigger-time inputs (workflow_chat's
/// `input`/`content`/`chat_id`/...) are the lowest-priority baseline.
///
/// 缺陷 13 修复：对象型 input 条目除整体键外还按
/// `key.field` 平铺一层（与 node_results 的平铺约定一致）。模板解析是
/// 平铺字符串替换（`{{payload.value}}` 需字面键），webhook 契约把外部
/// 载荷整体挂在 `input.payload` 对象下，不平铺则 `{{payload.value}}`
/// 恒解析为空串原样留在输出里（静默错）。
fn build_executor_context(wf_ctx: &WorkflowContext) -> HashMap<String, serde_json::Value> {
    let mut ctx: HashMap<String, serde_json::Value> = HashMap::new();

    // Workflow input (trigger-time fields). Lowest precedence — variables
    // and node results can override.
    for (k, v) in wf_ctx.get_all_input() {
        if let Some(obj) = v.as_object() {
            for (field, val) in obj {
                ctx.insert(format!("{}.{}", k, field), val.clone());
            }
        }
        ctx.insert(k, v);
    }

    // Workflow variables (already JSON-typed since 1b-).
    for (k, v) in wf_ctx.get_all_variables() {
        ctx.insert(k, v);
    }

    // Previous node results: store each output field as node_id.field
    for (node_id, result) in wf_ctx.get_all_node_results() {
        if let Some(obj) = result.output.as_object() {
            for (field, val) in obj {
                ctx.insert(format!("{}.{}", node_id, field), val.clone());
            }
        }
        // Also store the full output under the node_id
        ctx.insert(node_id, result.output.clone());
    }

    ctx
}

/// Scheduler outcome indicating how a schedule/schedule_resume call ended.
///
/// `Ok` variants represent expected paths (completed normally, cancelled by user).
/// `Err` carries an internal failure (node panic, I/O error, etc.).
///
/// `Waiting` is detected *after* the scheduler returns — by inspecting node
/// results — so the scheduler itself never produces a `Waiting` outcome. This
/// matches the engine's existing post-schedule inspection logic and keeps the
/// outcome enum focused on how the scheduler exited.
#[derive(Debug, Clone, PartialEq)]
pub enum ScheduleOutcome {
    /// All runnable nodes completed without cancellation.
    Completed,
    /// Cancellation token was triggered mid-execution.
    Cancelled,
}

/// Execute workflow nodes respecting dependencies and parallelism.
///
/// Nodes at the same topological level are executed concurrently.
/// Supports retry, per-node timeout, and conditional edge evaluation.
/// After each node executes, its output fields are propagated into the
/// workflow context as `node_id.field = value` entries.
///
/// Cancellation: pass a `CancellationToken` that, when triggered, causes the
/// scheduler to stop spawning new levels and abort waiting on in-flight nodes.
/// Already-running node executors receive `cancel.cancelled()` via select! and
/// are expected to bail out promptly.
///
/// Fresh-run entry point: see [`schedule_resume`] for the checkpoint-driven
/// resume path that skips already-completed nodes.
#[allow(clippy::too_many_arguments)]
pub async fn schedule(
    nodes: &[NodeDef],
    edges: &[Edge],
    executors: &NodeExecutorRegistry,
    wf_ctx: &mut WorkflowContext,
    cancel: CancellationToken,
) -> Result<ScheduleOutcome, String> {
    let empty = HashSet::new();
    schedule_inner(nodes, edges, executors, wf_ctx, &empty, cancel, None).await
}

/// Like [`schedule`] but with a per-level progress hook (1b step 6).
#[allow(clippy::too_many_arguments)]
pub async fn schedule_with_hook(
    nodes: &[NodeDef],
    edges: &[Edge],
    executors: &NodeExecutorRegistry,
    wf_ctx: &mut WorkflowContext,
    cancel: CancellationToken,
    hook: &dyn ProgressHook,
) -> Result<ScheduleOutcome, String> {
    let empty = HashSet::new();
    schedule_inner(nodes, edges, executors, wf_ctx, &empty, cancel, Some(hook)).await
}

/// Resume execution from a checkpoint.
///
/// `completed_nodes` lists nodes that already ran successfully before the
/// crash / pause and must not be re-executed. Their previous outputs are
/// expected to already be present in `wf_ctx` (the caller restores them from
/// the checkpoint's `context_snapshot` before invoking this function).
///
/// The scheduler runs the same DAG, just with the skip filter applied. This
/// is what lets us resume deterministically after a crash: the topology is
/// unchanged, only the set of "still needs to run" nodes differs.
///
/// Conditional edges, retry, timeout, and cancellation behave identically to
/// [`schedule`]. A node that lands in `ExecutionState::Waiting` is saved to
/// the workflow context like any other result — the caller detects Waiting
/// state after this function returns.
#[allow(clippy::too_many_arguments)]
pub async fn schedule_resume(
    nodes: &[NodeDef],
    edges: &[Edge],
    executors: &NodeExecutorRegistry,
    wf_ctx: &mut WorkflowContext,
    completed_nodes: &HashSet<String>,
    cancel: CancellationToken,
) -> Result<ScheduleOutcome, String> {
    schedule_inner(
        nodes,
        edges,
        executors,
        wf_ctx,
        completed_nodes,
        cancel,
        None,
    )
    .await
}

/// Like [`schedule_resume`] but with a per-level progress hook.
#[allow(clippy::too_many_arguments)]
pub async fn schedule_resume_with_hook(
    nodes: &[NodeDef],
    edges: &[Edge],
    executors: &NodeExecutorRegistry,
    wf_ctx: &mut WorkflowContext,
    completed_nodes: &HashSet<String>,
    cancel: CancellationToken,
    hook: &dyn ProgressHook,
) -> Result<ScheduleOutcome, String> {
    schedule_inner(
        nodes,
        edges,
        executors,
        wf_ctx,
        completed_nodes,
        cancel,
        Some(hook),
    )
    .await
}

/// Shared body for [`schedule`] and [`schedule_resume`].
///
/// `skip` lists node IDs that must not be executed (already-completed nodes
/// when resuming from a checkpoint; empty for fresh runs).
/// `hook` is invoked after each level finishes (1b step 6) so callers can
/// persist progress; pass `None` to skip.
#[allow(clippy::too_many_arguments)]
async fn schedule_inner(
    nodes: &[NodeDef],
    edges: &[Edge],
    executors: &NodeExecutorRegistry,
    wf_ctx: &mut WorkflowContext,
    skip: &HashSet<String>,
    cancel: CancellationToken,
    hook: Option<&dyn ProgressHook>,
) -> Result<ScheduleOutcome, String> {
    // Build node lookup
    let node_map: HashMap<String, &NodeDef> = nodes.iter().map(|n| (n.id.clone(), n)).collect();

    // Build conditional edge map
    let mut cond_edges: HashMap<String, Vec<&Edge>> = HashMap::new();
    for e in edges {
        if e.condition.is_some() {
            cond_edges.entry(e.to_node.clone()).or_default().push(e);
        }
    }

    // Compute execution levels
    let levels = topological_sort(nodes, edges)?;

    // Execute level by level
    for level in levels {
        // Bail out early if cancelled before spawning the next level.
        if cancel.is_cancelled() {
            return Ok(ScheduleOutcome::Cancelled);
        }

        // Filter nodes that should run based on conditional edges and the
        // resume skip set. Skipped nodes (already-completed when resuming
        // from a checkpoint) are dropped here — their outputs were already
        // restored into wf_ctx by the caller.
        //
        // 缺陷 15 修复（E 级复核实测）：条件边引用了「已完成节点
        // 输出里不存在的字段」（生成器把 condition 输出幻觉成 `passed`）时，
        // 旧路径占位符原样残留落「非空即真」——正向恒放行、取反恒拦截，
        // 路由与真实数据脱钩。该节点输出已落定、字段存在与否可证 → 升级为
        // Err：执行 Failed 并点名节点与条件原文。引用未定义变量/未执行节点
        // 不可证伪（可能是可选入参/被丢弃的分支）→ 整条条件按不成立处理
        // （跳过分支，保持既有语义），绝不静默选边。
        let mut runnable: Vec<String> = Vec::new();
        let mut level_paused = false;
        for id in level {
            if skip.contains(&id) {
                continue;
            }
            // Preserved Waiting：仍停在审批的节点是
            // **暂停屏障**，不是「待运行」——重跑会重新执行其副作用
            // （sub_workflow 每次 execute 都 spawn 新子执行：旧子执行孤儿化、
            // 路由锚 metadata.execution_id 被换新）。跳过执行，靠本层收尾
            // 的 Waiting 检查据原结果暂停整轮；本层 runnable 为空时同样
            // 就此打住——「审批未落地下游不抢跑」（缺陷 9）对 skip 集之外
            // 的屏障同样成立，不得 `continue` 落空进下游层。
            if wf_ctx
                .get_node_result(&id)
                .is_some_and(|r| r.state == ExecutionState::Waiting)
            {
                level_paused = true;
                continue;
            }
            match eval_edge_conditions(&id, &cond_edges, wf_ctx) {
                Ok(true) => runnable.push(id),
                Ok(false) => {}
                Err(e) => return Err(e),
            }
        }

        if runnable.is_empty() {
            if level_paused {
                return Ok(ScheduleOutcome::Completed);
            }
            continue;
        }

        // Build context from current workflow state (before spawning tasks)
        let exec_ctx = build_executor_context(wf_ctx);

        // Execute all nodes in this level concurrently. JoinSet (not a
        // plain Vec of handles) so results are collected in COMPLETION
        // order: a fail-fast sibling must surface immediately instead of
        // waiting behind a long-running node collected earlier by spawn
        // order (the level order is non-deterministic).
        let mut tasks: JoinSet<(String, Option<NodeResult>, Option<String>)> = JoinSet::new();

        for node_id in runnable {
            let node = match node_map.get(&node_id) {
                Some(n) => (*n).clone(),
                None => return Err(format!("node {:?} not found in definition", node_id)),
            };

            let executor = match executors.get(&node.node_type) {
                Some(e) => e,
                None => {
                    return Err(format!(
                        "no executor for node type {:?} (node {})",
                        node.node_type, node_id
                    ));
                }
            };

            let node_id = node.id.clone();
            let ctx = exec_ctx.clone();
            let wf_ctx_clone = wf_ctx.clone();
            let task_cancel = cancel.clone();

            tasks.spawn(async move {
                // B62：重试/超时逻辑抽为 execute_node_with_retry_timeout
                // 共用函数（复合执行器子节点同源消费）——本闭包只负责收账。
                let (last_result, last_error) = execute_node_with_retry_timeout(
                    executor.as_ref(),
                    &node,
                    &ctx,
                    &wf_ctx_clone,
                    &task_cancel,
                )
                .await;

                (node_id, last_result, last_error)
            });
        }

        // Collect results; abort waiting if cancelled. A node failure must
        // cancel the remaining in-flight siblings and join them before
        // returning Err: dropping the JoinHandles would
        // detach those tasks — their side effects (exec/file writes) keep
        // running after the workflow was already declared Failed, and with
        // the token removed from the engine's cancel map there is no way to
        // cancel them anymore.
        let mut first_err: Option<String> = None;
        while !tasks.is_empty() {
            let collected: Result<(String, Option<NodeResult>, Option<String>), String> =
                if first_err.is_some() {
                    // Draining after a recorded failure: our own cancellation
                    // is in flight, so don't select on the token (it would
                    // misread the failure-driven cancel as a user cancel).
                    match tasks.join_next().await {
                        Some(Ok(triple)) => Ok(triple),
                        Some(Err(e)) => Err(format!("node task panicked: {}", e)),
                        None => break,
                    }
                } else {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Ok(ScheduleOutcome::Cancelled),
                        r = tasks.join_next() => match r {
                            Some(Ok(triple)) => Ok(triple),
                            Some(Err(e)) => Err(format!("node task panicked: {}", e)),
                            None => break,
                        },
                    }
                };

            match collected {
                Ok((node_id, Some(result), None)) => {
                    if let Some(obj) = result.output.as_object() {
                        for (field, val) in obj {
                            // Store as JSON value (1b-) — preserves structure
                            // for downstream nodes instead of stringifying.
                            wf_ctx.set_var(&format!("{}.{}", node_id, field), val.clone());
                        }
                    }
                    wf_ctx.set_node_result(&node_id, result);
                }
                Ok((node_id, result_opt, Some(err))) => {
                    // BUG-20261229-015：失败节点结果收账——重试 helper 特意把
                    // Failed NodeResult 带回（BUG-20261123-030），旧写法在此
                    // 直接丢弃，执行档案 node_results 缺失败节点（workflow
                    // status / 审计面无从回查节点级现场）。失败节点的部分
                    // 输出不回灌变量（fail-fast 立即终止，不得当可用产出）。
                    // 与 deprecated start_execution 路径（记录 Failed 节点）
                    // 对齐。取消竞态臂同样先收账再裁决（现场不丢）。
                    match result_opt {
                        Some(mut result) => {
                            // BUG-20261229-015：Failed+error=None 的结果
                            // （BUG-20261123-030 合成占位文案只进 last_error，
                            // 结果对象自带 error 仍 None）回填同一文案——
                            // 节点级档案不得留 Failed+None 反模式。
                            if result.error.is_none() {
                                result.error = Some(err.clone());
                            }
                            wf_ctx.set_node_result(&node_id, result);
                        }
                        None => wf_ctx.set_node_result(
                            &node_id,
                            NodeResult {
                                node_id: node_id.clone(),
                                output: serde_json::Value::Null,
                                error: Some(err.clone()),
                                state: ExecutionState::Failed,
                                started_at: chrono::Local::now(),
                                ended_at: chrono::Local::now(),
                                metadata: Default::default(),
                            },
                        ),
                    }
                    // A user cancel racing a failure (or cancel fallout after
                    // an already-recorded error) must not overwrite the first
                    // outcome: no failure recorded yet → user cancel wins.
                    if cancel.is_cancelled() {
                        if first_err.is_none() {
                            return Ok(ScheduleOutcome::Cancelled);
                        }
                    } else if first_err.is_none() {
                        first_err = Some(format!("node {:?} execution failed: {}", node_id, err));
                        cancel.cancel();
                    }
                }
                Ok((node_id, None, None)) => {
                    // Could be a cancellation during retry/backoff: check flag.
                    if cancel.is_cancelled() {
                        if first_err.is_none() {
                            return Ok(ScheduleOutcome::Cancelled);
                        }
                    } else if first_err.is_none() {
                        first_err = Some(format!("node {:?} produced no result", node_id));
                        cancel.cancel();
                    }
                }
                Err(panic_msg) => {
                    // panic 臂无节点身份（JoinError 不携带 node_id）——不合成
                    // 节点级记录（伪造 id 比缺记录更糟），现场在执行级 error
                    // （BUG-20261229-015 只收账可诚实归因的节点）。
                    if cancel.is_cancelled() {
                        if first_err.is_none() {
                            return Ok(ScheduleOutcome::Cancelled);
                        }
                    } else if first_err.is_none() {
                        first_err = Some(panic_msg);
                        cancel.cancel();
                    }
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }

        // After all nodes in this level have settled (some may be in Waiting
        // state), give the hook a chance to checkpoint progress before the
        // next level starts. Skipping on cancel keeps shutdown snappy.
        if let Some(h) = hook {
            h.on_level_completed(wf_ctx).await;
        }

        // 缺陷 9 修复：任一节点停在 Waiting（human_review）时
        // 必须就此打住——下游不得在审批落地前抢跑。旧实现一路跑完后续层，
        // 下游带着未解析占位符「完成」，resume 后因已完成被跳过，占位符
        // 输出被永久固化（静默错，违反诚实失败契约）。engine 在 schedule
        // 返回后按 node_results 判定 Waiting 并落含 waiting_node 的
        // checkpoint；resume 以已完成节点为 skip 集重建调度，从 Waiting
        // 节点的下游继续。deprecated `start_execution` 路径原本就
        // Waiting 即返回，无需改动。
        if wf_ctx
            .get_all_node_results()
            .values()
            .any(|r| r.state == ExecutionState::Waiting)
        {
            return Ok(ScheduleOutcome::Completed);
        }
    }

    Ok(ScheduleOutcome::Completed)
}

/// Check if a node should be executed based on conditional edges.
///
/// Each incoming conditional edge's expression is evaluated via the same
/// [`crate::nodes::evaluate_condition`] used by the ConditionNodeExecutor —
/// it resolves `{{var}}` placeholders itself, so the documented
/// `{{count}} > 5` style works uniformly. All incoming conditional edges
/// must pass (AND). Any condition evaluating false skips the node.
///
/// Unresolved placeholders (a `{{...}}` still present after template
/// resolution) are split by provability — the guard semantics are the single
/// source of truth in [`crate::nodes::eval_condition_with_falsifiability`],
/// shared with the condition node and loop conditions:
/// - head names a node whose result is **Completed** → its output is fully
///   known, the referenced field provably doesn't exist → `Err`: the
///   schedule aborts and the execution surfaces **Failed** naming the node
///   and the condition (缺陷 15) instead of truthy-ing the leftover literal;
/// - anything else (undefined variable, node that never ran — e.g. a branch
///   dropped by its own false condition, optional trigger input) → the whole
///   condition counts as **false** and the branch is skipped, preserving the
///   historical drop semantics (s12b 挂账观察项).
fn eval_edge_conditions(
    node_id: &str,
    cond_edges: &HashMap<String, Vec<&Edge>>,
    wf_ctx: &WorkflowContext,
) -> Result<bool, String> {
    let Some(edges) = cond_edges.get(node_id) else {
        return Ok(true);
    };
    let ctx = build_executor_context(wf_ctx);
    // 已完成集合提升到逐边循环外（同一 wf_ctx 快照，求值期间不变）。
    let completed: std::collections::HashSet<String> = wf_ctx
        .get_all_node_results()
        .into_iter()
        .filter(|(_, r)| r.state == ExecutionState::Completed)
        .map(|(id, _)| id)
        .collect();
    let site = format!("节点 {:?} 的条件边", node_id);
    for edge in edges {
        let Some(cond) = &edge.condition else {
            continue;
        };
        // 守卫求值（缺陷 15 单一真相源）：可证残留 → Err（本函数既有
        // 语义），不可证残留 → 整条条件按不成立。
        if !crate::nodes::eval_condition_with_falsifiability(cond, &ctx, &completed, &site)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod orphan_drain_tests;
#[cfg(test)]
mod tests;
