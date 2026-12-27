// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 nodes.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

/// Built-in loop node executor.
///
/// Executes child nodes repeatedly until a condition is met or
/// max_iterations is reached.
pub struct LoopNodeExecutor {
    registry: Arc<NodeExecutorRegistry>,
}

impl LoopNodeExecutor {
    /// Create a new loop executor with access to the given registry.
    pub fn new(registry: Arc<NodeExecutorRegistry>) -> Self {
        Self { registry }
    }
}

#[async_trait]
impl NodeExecutor for LoopNodeExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        context: &HashMap<String, serde_json::Value>,
        wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let now = Local::now();
        let mode = node
            .config
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("counter")
            .to_string();
        let max_iter = node
            .config
            .get("max_iterations")
            .and_then(|v| v.as_u64())
            .unwrap_or(10) as usize;

        let cond_expr = node
            .config
            .get("condition")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let children = get_config_node_list(&node.config, "nodes");

        if children.is_empty() {
            return Ok(NodeResult {
                node_id: node.id.clone(),
                output: serde_json::json!({
                    "iterations": 0,
                    "last_output": null,
                    "mode": mode,
                }),
                error: None,
                state: ExecutionState::Completed,
                started_at: now,
                ended_at: Local::now(),
                metadata: HashMap::new(),
            });
        }

        let safety_cap = max_iter.min(100);

        // Resolve the iteration plan. In `foreach` mode the loop iterates over
        // a resolved list (binding the current element to `{{item}}` /
        // `{{item_index}}`); in `counter` mode it runs a fixed number of times.
        let items: Vec<serde_json::Value> = if mode == "foreach" {
            let raw_items = node
                .config
                .get("items")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            match resolve_items_list(&raw_items, context) {
                Ok(list) => list,
                Err(e) => {
                    return Ok(NodeResult {
                        node_id: node.id.clone(),
                        output: serde_json::json!({ "iterations": 0, "mode": mode }),
                        error: Some(e),
                        state: ExecutionState::Failed,
                        started_at: now,
                        ended_at: Local::now(),
                        metadata: HashMap::new(),
                    });
                }
            }
        } else {
            Vec::new()
        };

        let items_total = items.len();
        let iter_count = if mode == "foreach" {
            items_total.min(safety_cap)
        } else {
            safety_cap
        };

        // Optional custom name for the per-iteration element variable
        // (defaults to `item`; the standard `item`/`item_index` are always set).
        let item_var = node
            .config
            .get("item_var")
            .and_then(|v| v.as_str())
            .unwrap_or("item")
            .to_string();

        // Create a local context for child node execution so loop variables
        // don't pollute the parent context.
        // BUG-20261112-115 同族：local_wf_ctx 必须继承父 identity——旧实现
        // `WorkflowContext::new` 落全空默认值，loop 体里的 tool 子节点经
        // SecureExecutor 透传的 RequestContext 三键全空（审批卡无法回源触发
        // 会话 / 会话级豁免不命中 / 归因清空），fresh run 即中招。
        // BUG-20261206-083：local_wf_ctx 还必须继承父 node_results——
        // `new_with_identity` 以空 node_results 起步且 body 子节点从不记账，
        // body 内 condition 子节点的可证性判定（eval_condition_with_falsifiability
        // 的 completed 集合）恒空：引用已完成节点输出中不存在的字段（顶层
        // 承诺 Err 诚实失败）在 body 内静默降级 Ok(false)。整克隆继承。
        let local_wf_ctx = wf_ctx.clone();
        let mut local_ctx = context.clone();
        let mut last_output = serde_json::Value::Null;
        let mut actual_iterations: usize = 0;
        let mut loop_error: Option<String> = None;

        // 条件守卫的已完成集合（缺陷 15 同类清账）：全部 body 子节点——
        // 走到条件检查（i>0）时上一轮已全部跑完——∪ 外层已完成节点。
        let mut completed: std::collections::HashSet<String> =
            children.iter().map(|c| c.id.clone()).collect();
        completed.extend(
            wf_ctx
                .get_all_node_results()
                .into_iter()
                .filter(|(_, r)| r.state == ExecutionState::Completed)
                .map(|(id, _)| id),
        );

        for i in 0..iter_count {
            // Insert iteration index BEFORE condition check and child execution
            // so both `{{i}}` (form-placeholder syntax) and `{{loop_index}}`
            // (legacy) resolve correctly. Inserting at the start also means
            // iter-0 children see `i=0` instead of having no key available.
            local_ctx.insert("i".to_string(), serde_json::json!(i));
            local_ctx.insert("loop_index".to_string(), serde_json::json!(i));

            // In foreach mode, bind the current element.
            if mode == "foreach" {
                let item = items.get(i).cloned().unwrap_or(serde_json::Value::Null);
                local_ctx.insert("item_index".to_string(), serde_json::json!(i));
                local_ctx.insert("item".to_string(), item.clone());
                if item_var != "item" {
                    local_ctx.insert(item_var.clone(), item);
                }
            }

            // Check loop condition (if provided) after the first iteration.
            // 守卫求值（缺陷 15 同类清账）：幻觉字段 → loop 诚实失败；
            // 不可证残留 → 条件按不成立停止，绝不按「非空即真」恒真跑满
            // safety_cap。
            if !cond_expr.is_empty() && i > 0 {
                let site = format!("节点 {:?}（loop）第 {} 轮条件", node.id, i);
                match eval_condition_with_falsifiability(cond_expr, &local_ctx, &completed, &site) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        loop_error = Some(e);
                        break;
                    }
                }
            }

            // Execute child nodes sequentially within the loop body
            let mut iteration_failed = false;
            for child_def in &children {
                let executor = match self.registry.get(&child_def.node_type) {
                    Some(e) => e,
                    None => {
                        loop_error = Some(format!(
                            "unknown node type {:?} in loop body",
                            child_def.node_type
                        ));
                        iteration_failed = true;
                        break;
                    }
                };

                // B62（2026-12-27）：内联子节点也兑现 retry_count/timeout
                // （BUG-20261129-008 死配置面收口）——与 scheduler 顶层同源
                // 共用函数。loop 体顺序执行拿不到工作流取消令牌，detach 一个
                // 永不取消的本地令牌：工作流级取消/超时仍由 scheduler 包裹
                // loop 节点整体生效（future drop 即断迭代），子节点层不缺
                // 取消语义只是无外部取消源。retry_count 缺省 0 = 单次执行，
                // 执行语义与旧实现等价（存量工作流零迁移）；子节点 Failed
                // 的 loop_error 文案带迭代位置前缀/诚实占位（w4a 测试钉定），
                // 属刻意强化非字节等价。
                let child_cancel = tokio_util::sync::CancellationToken::new();
                let (maybe_result, retry_err) = crate::scheduler::execute_node_with_retry_timeout(
                    executor.as_ref(),
                    child_def,
                    &local_ctx,
                    &local_wf_ctx,
                    &child_cancel,
                )
                .await;
                match (maybe_result, retry_err) {
                    (Some(result), None) => {
                        if matches!(
                            result.state,
                            ExecutionState::Waiting | ExecutionState::Cancelled
                        ) {
                            // 运行期兜底：同 parallel——
                            // 暂停类子状态诚实失败，绝不静默当成功继续迭代。
                            loop_error = Some(format!(
                                "loop iteration {} node {} 返回 {} 状态：暂停类节点不支持在 composite 内（审批落地前 workflow 不得继续）",
                                i, child_def.id, result.state
                            ));
                            iteration_failed = true;
                            break;
                        }
                        last_output = result.output.clone();
                        // Merge output into local context for subsequent
                        // iterations AND for sibling children in the same
                        // iteration. We expose both the top-level field keys
                        // (e.g. `result`, `text`) and `{child_id}.{field}`
                        // keys so siblings can reference this child's output
                        // unambiguously — matching how the top-level scheduler
                        // exposes node outputs ({{node_id.field}}).
                        local_ctx.insert(child_def.id.clone(), result.output.clone());
                        if let Some(obj) = result.output.as_object() {
                            for (k, v) in obj {
                                local_ctx.insert(k.clone(), v.clone());
                                local_ctx.insert(format!("{}.{}", child_def.id, k), v.clone());
                            }
                        }
                    }
                    (Some(_), Some(retry_e)) => {
                        // 重试耗尽仍 Failed：位置上下文 + error 原文回灌
                        // loop_error（含 Failed+None 的合成占位文案，
                        // BUG-20261123-030 同源——诊断保真不丢迭代位置）。
                        loop_error = Some(format!(
                            "loop iteration {} node {}: {}",
                            i, child_def.id, retry_e
                        ));
                        iteration_failed = true;
                        break;
                    }
                    (None, Some(retry_e)) => {
                        loop_error = Some(format!(
                            "loop iteration {} node {}: {}",
                            i, child_def.id, retry_e
                        ));
                        iteration_failed = true;
                        break;
                    }
                    (None, None) => {
                        // 仅 cancel 命中可达；本调用传入 detach 令牌（永不
                        // 取消），防御性兜底不 panic——按诚实失败收账。
                        loop_error = Some(format!(
                            "loop iteration {} node {} 无结果返回（重试环内部取消）",
                            i, child_def.id
                        ));
                        iteration_failed = true;
                        break;
                    }
                }
            }

            if iteration_failed {
                break;
            }

            actual_iterations = i + 1;
        }

        let mut output = serde_json::json!({
            "iterations": actual_iterations,
            "last_output": last_output,
            "mode": mode,
        });
        if mode == "foreach" {
            output["items_count"] = serde_json::json!(items_total);
            output["items_iterated"] = serde_json::json!(actual_iterations);
        }

        // Honest failure: when the loop aborted mid-run, report Failed so the
        // scheduler's retry / failure-tracking path runs and downstream nodes
        // can branch on the failure. Reporting Completed with `error: Some`
        // would silently swallow the failure (the scheduler keys off `state`).
        let state = if loop_error.is_some() {
            ExecutionState::Failed
        } else {
            ExecutionState::Completed
        };

        Ok(NodeResult {
            node_id: node.id.clone(),
            output,
            error: loop_error,
            state,
            started_at: now,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// SubWorkflow Node
// ---------------------------------------------------------------------------

/// Built-in sub_workflow node executor.
///
/// Recursively executes another registered workflow via the Engine.
pub struct SubWorkflowNodeExecutor {
    engine: Arc<crate::engine::WorkflowEngine>,
}

impl SubWorkflowNodeExecutor {
    /// Create a new sub_workflow executor with a reference to the engine.
    pub fn new(engine: Arc<crate::engine::WorkflowEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl NodeExecutor for SubWorkflowNodeExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        context: &HashMap<String, serde_json::Value>,
        wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let now = Local::now();

        let workflow_name = node
            .config
            .get("workflow")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if workflow_name.is_empty() {
            return Ok(NodeResult {
                node_id: node.id.clone(),
                output: serde_json::Value::Null,
                error: Some("sub_workflow requires 'workflow' config".to_string()),
                state: ExecutionState::Failed,
                started_at: now,
                ended_at: Local::now(),
                metadata: HashMap::new(),
            });
        }

        // Build sub-workflow input from config, resolving context references
        let sub_input_config = node
            .config
            .get("input")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();

        let mut sub_input: HashMap<String, serde_json::Value> = HashMap::new();
        for (k, v) in &sub_input_config {
            if let Some(s) = v.as_str() {
                // Two supported syntaxes (form placeholder shows {{var}}):
                //   1. Bare variable name (legacy/convenience): if the string
                //      is itself a context key, substitute the context value.
                //   2. {{var}} template: resolve placeholders inside the
                //      string — matches what the form placeholder promises.
                if let Some(resolved) = context.get(s) {
                    sub_input.insert(k.clone(), resolved.clone());
                } else {
                    let resolved = match resolve_runtime_string(s, context, "sub_workflow.input") {
                        Ok(v) => v,
                        Err(e) => return Ok(failed_node_result(&node.id, now, &e)),
                    };
                    sub_input.insert(k.clone(), serde_json::Value::String(resolved));
                }
            } else {
                // Arrays / objects: recurse so {{var}} inside nested values
                // also resolves.
                let resolved = match resolve_template_value(v, context, "sub_workflow.input") {
                    Ok(v) => v,
                    Err(e) => return Ok(failed_node_result(&node.id, now, &e)),
                };
                sub_input.insert(k.clone(), resolved);
            }
        }

        // Execute sub-workflow via engine.
        // BUG-20261121-024（BUG-20261112-115 第四面）：触发源带
        // `TriggerSource::SubWorkflow`——父执行身份三元组随行下行。旧实现传
        // `None`，子执行 `identity_triple().unwrap_or_default()` 从构造即全
        // 空：子 workflow 内 tool 节点的审批卡断路由（chat_id 空）、会话级
        // 豁免失效（session_key 空）、审计归因五元清空。
        // `depth_from_trigger` 对本变体仍映射 0（递归闸只数 AgentTool 帧，
        // 子 workflow 环依赖注册期 `check_subworkflow_cycle` 闸，语义不变）。
        let trigger = TriggerSource::SubWorkflow {
            parent_execution_id: wf_ctx.identity().execution_id.clone(),
            session_key: wf_ctx.identity().session_key.clone(),
            chat_id: wf_ctx.identity().chat_id.clone(),
            sender_id: wf_ctx.identity().sender_id.clone(),
        };
        let exec_result = self
            .engine
            .run(workflow_name, sub_input, Some(trigger))
            .await
            .map_err(|e| e.to_string())?;

        let mut result_metadata = HashMap::new();
        result_metadata.insert(
            "execution_id".to_string(),
            serde_json::json!(exec_result.id),
        );

        // Build output from node_results
        let mut output_map = serde_json::Map::new();
        for (node_id, nr) in &exec_result.node_results {
            output_map.insert(node_id.clone(), nr.output.clone());
        }

        // When the child execution failed, surface an error string alongside
        // the Failed state so parent-side retry / failure-tracking has a
        // concrete cause message. Failure propagation itself keys off
        // `state: exec_result.state` (the scheduler branches on
        // `state != Failed`), not off `error`; without the state passthrough
        // a Failed child would be treated as success regardless of `error`.
        //
        // BUG-20261106-018：子执行被外部 cancel_execution 打成终态
        // Cancelled 时不得原样透传——调度器失败判定 keyed off
        // `state != Failed`，透传 Cancelled 会被收进成功臂，父执行继续跑
        // 下游并最终报 Completed（取消语义被静默吞掉）。改写为 Failed +
        // 点名子执行 id 的错误，对齐 resume 侧 resume_subworkflow_node
        // （engine.rs：子执行 Failed/Cancelled → 父诚实失败）与
        // BUG-20261030-211 composite 守卫（暂停类子状态不得当成功吞掉）。
        // Waiting 保持透传：sub_workflow 停在审批是父执行暂停屏障的
        // 正当形态（resume 经 resume_subworkflow_node 路由进子执行）。
        let (state, error) = match exec_result.state {
            ExecutionState::Failed => (
                ExecutionState::Failed,
                Some(
                    exec_result
                        .error
                        .clone()
                        .unwrap_or_else(|| "sub_workflow child execution failed".to_string()),
                ),
            ),
            ExecutionState::Cancelled => (
                ExecutionState::Failed,
                Some(format!(
                    "sub_workflow 子执行 {} 已被取消（终态 Cancelled）——父节点诚实失败",
                    exec_result.id
                )),
            ),
            other => (other, None),
        };

        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::Value::Object(output_map),
            error,
            state,
            started_at: now,
            ended_at: Local::now(),
            metadata: result_metadata,
        })
    }
}

// ---------------------------------------------------------------------------
// HTTP Node
// ---------------------------------------------------------------------------
