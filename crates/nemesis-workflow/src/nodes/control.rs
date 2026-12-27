// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 nodes.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

// 跨子文件引用（机械拆分）：helpers 定义在 llm.rs
use super::llm::{failed_node_result, padded_placeholders, resolve_runtime_string};

/// Built-in condition node executor.
pub struct ConditionNodeExecutor;

#[async_trait]
impl NodeExecutor for ConditionNodeExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        context: &HashMap<String, serde_json::Value>,
        wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let now = Local::now();
        let condition = node
            .config
            .get("condition")
            .and_then(|v| v.as_str())
            .unwrap_or("false");

        // 守卫求值（缺陷 15 同类清账）：幻觉字段 → 节点 Failed 点名，
        // 不可证残留 → 条件按不成立（false），绝不静默选边。已完成集合
        // 每次执行取一次快照。
        let completed: std::collections::HashSet<String> = wf_ctx
            .get_all_node_results()
            .into_iter()
            .filter(|(_, r)| r.state == ExecutionState::Completed)
            .map(|(id, _)| id)
            .collect();
        let result = match eval_condition_with_falsifiability(
            condition,
            context,
            &completed,
            &format!("节点 {:?}（condition）的条件表达式", node.id),
        ) {
            Ok(r) => r,
            Err(e) => return Ok(failed_node_result(&node.id, now, &e)),
        };

        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({ "condition_result": result }),
            error: None,
            state: ExecutionState::Completed,
            started_at: now,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// Parallel Node
// ---------------------------------------------------------------------------

/// Built-in parallel node executor.
///
/// Executes child nodes concurrently using tokio tasks. Child nodes are
/// looked up from the executor registry by their node_type.
pub struct ParallelNodeExecutor {
    registry: Arc<NodeExecutorRegistry>,
}

impl ParallelNodeExecutor {
    /// Create a new parallel executor with access to the given registry.
    pub fn new(registry: Arc<NodeExecutorRegistry>) -> Self {
        Self { registry }
    }
}

#[async_trait]
impl NodeExecutor for ParallelNodeExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        context: &HashMap<String, serde_json::Value>,
        wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let now = Local::now();

        // Try "nodes" first, fall back to "branches"
        let children = {
            let nodes = get_config_node_list(&node.config, "nodes");
            if nodes.is_empty() {
                get_config_node_list(&node.config, "branches")
            } else {
                nodes
            }
        };

        if children.is_empty() {
            return Ok(NodeResult {
                node_id: node.id.clone(),
                output: serde_json::json!({ "results": [] }),
                error: None,
                state: ExecutionState::Completed,
                started_at: now,
                ended_at: Local::now(),
                metadata: HashMap::new(),
            });
        }

        // Spawn a task for each child node. JoinSet（而非 Vec<JoinHandle>）：
        // scheduler 的 node timeout/cancel 是靠丢弃本 executor future 停节点
        // 的——JoinHandle drop = detach（子分支带副作用继续跑完；timeout+
        // retry 组合下重试再 spawn 同一节点 = 子分支并发双跑），JoinSet
        // drop = abort 全部子分支（BUG-20261113-169），父死子亡与 DAG 层
        // future-drop 取消语义一致。
        let mut children_set = tokio::task::JoinSet::new();
        // BUG-20261112-115 同族：子分支 local_wf_ctx 必须继承父 identity——
        // 旧实现 `WorkflowContext::new` 落全空默认值，parallel 块里的 tool
        // 子节点经 SecureExecutor 透传的 RequestContext 三键全空（审批卡
        // 无法回源触发会话 / 会话级豁免不命中 / 归因清空），fresh run 即
        // 中招。
        // BUG-20261206-083：还必须继承父 node_results——`new_with_identity`
        // 以空 node_results 起步，分支内 condition 子节点的可证性判定
        // （completed 集合）恒空：引用已完成节点输出中不存在的字段（顶层
        // 承诺 Err 诚实失败）在分支内静默降级 Ok(false)。整克隆继承
        // （每分支独立快照，分支内写入互不污染）。
        for (idx, child_def) in children.into_iter().enumerate() {
            let registry = Arc::clone(&self.registry);
            let ctx = context.clone();
            let branch_key = format!("branch_{}", idx);
            let branch_wf_ctx = wf_ctx.clone();

            children_set.spawn(async move {
                let executor = match registry.get(&child_def.node_type) {
                    Some(e) => e,
                    None => {
                        return (
                            branch_key,
                            Err(format!(
                                "unknown node type {:?} in parallel block",
                                child_def.node_type
                            )),
                        );
                    }
                };

                // B62（2026-12-27）：内联分支也兑现 retry_count/timeout
                // （BUG-20261129-008 死配置面收口）——与 scheduler 顶层同源
                // 共用函数。分支任务拿不到工作流取消令牌，detach 一个永不
                // 取消的本地令牌：工作流级取消/超时仍由 scheduler 包裹
                // parallel 节点整体生效（父 future drop → JoinSet abort 全部
                // 分支）。retry_count 缺省 0 = 单次执行，执行语义与旧实现
                // 等价（存量工作流零迁移）；失败分支改走 Err 臂收账
                // （Failed+None 不再静默当成功、merged 丢 output 字段），
                // 属刻意强化非字节等价。per-attempt 超时丢弃的 inner future
                // 在本任务内串行重试——不产生旧的「JoinHandle drop 后子分支
                // 带副作用并发双跑」问题（重试在同一 JoinSet 任务内顺序执行）。
                let branch_cancel = tokio_util::sync::CancellationToken::new();
                let (maybe_result, retry_err) = crate::scheduler::execute_node_with_retry_timeout(
                    executor.as_ref(),
                    &child_def,
                    &ctx,
                    &branch_wf_ctx,
                    &branch_cancel,
                )
                .await;
                match (maybe_result, retry_err) {
                    (Some(result), None) => (branch_key, Ok(result)),
                    // Failed 态重试耗尽（含 Failed+None 的合成占位文案）：
                    // 走 Err 臂收账——并行收集器不再可能把 Failed+None 静默
                    // 当成功（与 scheduler 侧 BUG-20261123-030 同族口径）。
                    (_, Some(e)) => (branch_key, Err(e)),
                    (None, None) => (
                        branch_key,
                        Err("分支无结果返回（重试环内部取消）".to_string()),
                    ),
                }
            });
        }

        // Collect results
        let mut merged = serde_json::Map::new();
        let mut first_error: Option<String> = None;

        while let Some(joined) = children_set.join_next().await {
            match joined {
                Ok((key, Ok(result))) => {
                    if result.state == ExecutionState::Failed {
                        if first_error.is_none() {
                            first_error = result.error.clone();
                        }
                        merged.insert(
                            key,
                            serde_json::json!({ "error": result.error, "output": result.output }),
                        );
                    } else if matches!(
                        result.state,
                        ExecutionState::Waiting | ExecutionState::Cancelled
                    ) {
                        // 运行期兜底：暂停类子状态不得被
                        // 当成功吞掉。注册期 validate 已拒绝 human_review 复合
                        // 子节点；此臂防程序化构造（绕过 validate 的直接
                        // schedule 路径）与子工作流停在审批的 sub_workflow
                        // 分支——诚实失败，绝不静默放行。
                        let msg = format!(
                            "parallel 分支 {key} 返回 {} 状态：暂停类节点不支持在 composite 内（审批落地前 workflow 不得继续）",
                            result.state
                        );
                        if first_error.is_none() {
                            first_error = Some(msg.clone());
                        }
                        merged.insert(
                            key,
                            serde_json::json!({ "error": msg, "state": result.state }),
                        );
                    } else {
                        merged.insert(key, result.output);
                    }
                }
                Ok((key, Err(e))) => {
                    if first_error.is_none() {
                        first_error = Some(e.clone());
                    }
                    merged.insert(key, serde_json::json!({ "error": e }));
                }
                Err(e) => {
                    if first_error.is_none() {
                        first_error = Some(e.to_string());
                    }
                }
            }
        }

        let state = if first_error.is_some() {
            ExecutionState::Failed
        } else {
            ExecutionState::Completed
        };

        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::Value::Object(merged),
            error: first_error,
            state,
            started_at: now,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// Delay Node
// ---------------------------------------------------------------------------

/// Built-in delay node executor.
pub struct DelayNodeExecutor;

#[async_trait]
impl NodeExecutor for DelayNodeExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        _context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let now = Local::now();
        // Form label is "等待秒数" — treat the value as seconds, not millis.
        // Parse as f64 so fractional seconds work (e.g. seconds=0.01 → 10ms),
        // matching what every form placeholder implies. Whole numbers (2) and
        // floats (0.5) both serialize to JSON numbers that as_f64() accepts.
        // (Earlier code used `from_millis(secs)` which made a `seconds=2` config
        // delay for 2ms, contradicting every form placeholder.)
        let secs = node
            .config
            .get("seconds")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        // from_secs_f64 对负数/NaN/超 u64 秒直接 panic（工作流引擎任务被
        // 一个坏节点配置炸掉）；try 形态把非法值归约为诚实节点失败，引擎
        // 照常存活。
        let delay = std::time::Duration::try_from_secs_f64(secs)
            .map_err(|e| format!("延迟秒数非法 {secs}: {e}"))?;
        tokio::time::sleep(delay).await;
        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({ "delayed_seconds": secs }),
            error: None,
            state: ExecutionState::Completed,
            started_at: now,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// Transform Node
// ---------------------------------------------------------------------------

/// Built-in transform node executor.
///
/// Applies a named transform to `config.input`. Available expressions:
/// - `identity` — return input unchanged
/// - `trim` — strip leading/trailing whitespace
/// - `first_line` / `last_line` — first/last non-empty line of input
/// - `split_lines` — split input into an array of lines
/// - `json_extract` — extract a field from a JSON document via dotted path
///   (`arg` = path, e.g. `data.user.name`); supports array index `data[0].id`
/// - `regex_match` — apply a regex (`arg` = pattern); if the pattern has a
///   capture group, returns the first capture, otherwise the full match
///
/// BUG-20261213-047：支持集单一真相源（执行器 match 臂与装载期校验共用）。
pub const SUPPORTED_TRANSFORM_EXPRESSIONS: &[&str] = &[
    "identity",
    "passthrough",
    "trim",
    "first_line",
    "last_line",
    "split_lines",
    "json_extract",
    "regex_match",
];
pub struct TransformNodeExecutor;

#[async_trait]
impl NodeExecutor for TransformNodeExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let started = Local::now();

        let expression = node
            .config
            .get("expression")
            .and_then(|v| v.as_str())
            .unwrap_or("identity")
            .to_string();

        let input_raw = node
            .config
            .get("input")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        // Resolve {{var}} (or a whole-value credential reference) in the
        // input before transforming.
        let input = match resolve_runtime_string(&input_raw, context, "transform.input") {
            Ok(v) => v,
            Err(e) => return Ok(failed_node_result(&node.id, started, &e)),
        };

        let arg = node
            .config
            .get("arg")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let output = match expression.as_str() {
            "identity" | "passthrough" => serde_json::json!({ "text": input }),

            "trim" => serde_json::json!({ "text": input.trim() }),

            "first_line" => {
                let line = input
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("")
                    .to_string();
                serde_json::json!({ "text": line })
            }

            "last_line" => {
                let line = input
                    .lines()
                    .map(str::trim)
                    .rfind(|l| !l.is_empty())
                    .unwrap_or("")
                    .to_string();
                serde_json::json!({ "text": line })
            }

            "split_lines" => {
                let lines: Vec<&str> = input
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                serde_json::json!({ "lines": lines })
            }

            "json_extract" => {
                let trimmed = input.trim();
                let parsed: serde_json::Value = if trimmed.is_empty() {
                    serde_json::Value::Null
                } else {
                    match serde_json::from_str(trimmed) {
                        Ok(v) => v,
                        Err(e) => {
                            return Ok(failed_node_result(
                                &node.id,
                                started,
                                &format!("json_extract: input is not valid JSON: {}", e),
                            ));
                        }
                    }
                };
                let extracted = json_path_lookup(&parsed, arg);
                match extracted {
                    serde_json::Value::String(s) => serde_json::json!({ "text": s }),
                    other => serde_json::json!({ "value": other }),
                }
            }

            "regex_match" => {
                if arg.is_empty() {
                    return Ok(failed_node_result(
                        &node.id,
                        started,
                        "regex_match: 'arg' (pattern) is required",
                    ));
                }
                let re = match regex::Regex::new(arg) {
                    Ok(r) => r,
                    Err(e) => {
                        return Ok(failed_node_result(
                            &node.id,
                            started,
                            &format!("regex_match: invalid pattern '{}': {}", arg, e),
                        ));
                    }
                };
                let matched = match re.captures(&input) {
                    Some(caps) => {
                        // If pattern has a capture group, return the first
                        // capture; otherwise return the full match.
                        if caps.len() > 1 {
                            caps.get(1).map(|m| m.as_str().to_string())
                        } else {
                            caps.get(0).map(|m| m.as_str().to_string())
                        }
                    }
                    None => None,
                };
                serde_json::json!({ "text": matched.unwrap_or_default() })
            }

            other => {
                return Ok(failed_node_result(
                    &node.id,
                    started,
                    &format!("transform: unknown expression '{}'", other),
                ));
            }
        };

        // If output_type is text/markdown/xml, unwrap {"text": "..."} into
        // a bare JSON string so downstream observers (workflow_chat reply)
        // can pass it through as the user-facing reply without JSON-dumping.
        // json/unset/incompatible-shape: leave the object shape unchanged
        // (best-effort; observer JSON-dumps as fallback).
        let output = unwrap_text_output_if_requested(output, node);

        Ok(NodeResult {
            node_id: node.id.clone(),
            output,
            error: None,
            state: ExecutionState::Completed,
            started_at: started,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

/// If the node declared `output_type: text|markdown|xml`, convert the
/// `{"text": "..."}` envelope into a bare JSON string. Returns the original
/// output unchanged for any other case (no output_type, output_type=json,
/// or the expression produced a shape we don't know how to unwrap).
///
/// Best-effort: when output_type is text/markdown/xml but the expression
/// produced a different shape (e.g. `split_lines` → `{lines: [...]}`),
/// the original output is returned as-is. The workflow_chat reply observer
/// will then JSON-dump it via the existing fallback path — same behavior
/// as if output_type had not been set.
fn unwrap_text_output_if_requested(output: serde_json::Value, node: &NodeDef) -> serde_json::Value {
    let output_type = match node.config.get("output_type").and_then(|v| v.as_str()) {
        Some(t) => t,
        None => return output,
    };
    match output_type {
        "text" | "markdown" | "xml" => {}
        // json or anything else: leave as-is.
        _ => return output,
    }
    match output.get("text").and_then(|v| v.as_str()) {
        Some(s) => serde_json::Value::String(s.to_string()),
        // Can't unwrap (e.g. split_lines → {lines: [...]}, or json_extract
        // hit a non-string). Leave as-is; observer's JSON-dump fallback
        // handles it.
        None => output,
    }
}

/// Look up a dotted path inside a JSON value.
///
/// Supports:
/// - Field access: `data.name`, `data.user.id`
/// - Array indexing: `items[0]`, `data.users[2].name`
/// - Negative indices: `items[-1]` (last element)
///
/// Missing keys / out-of-range indices resolve to `Value::Null`.
pub(super) fn json_path_lookup(root: &serde_json::Value, path: &str) -> serde_json::Value {
    if path.is_empty() {
        return root.clone();
    }
    let mut current = root.clone();
    // Tokenise: split on '.' but keep bracketed indices attached to the
    // preceding key (so `data.users[0].name` → ["data", "users[0]", "name"]).
    for raw in path.split('.') {
        // Extract a leading key (may be empty if path starts with [0]).
        let bytes = raw.as_bytes();
        let key_end = bytes.iter().position(|&b| b == b'[').unwrap_or(raw.len());
        if key_end > 0 {
            let key = &raw[..key_end];
            current = match &current {
                serde_json::Value::Object(obj) => {
                    obj.get(key).cloned().unwrap_or(serde_json::Value::Null)
                }
                _ => serde_json::Value::Null,
            };
        }
        // Apply each `[index]` after the key.
        let rest = &raw[key_end..];
        let mut idx = 0;
        while idx < rest.len() {
            let bytes = rest.as_bytes();
            if bytes[idx] != b'[' {
                break;
            }
            let close = rest[idx..].find(']').map(|p| p + idx);
            let close = match close {
                Some(p) => p,
                None => break,
            };
            let inner = &rest[idx + 1..close];
            let i: isize = match inner.parse() {
                Ok(n) => n,
                Err(_) => return serde_json::Value::Null,
            };
            current = match &current {
                serde_json::Value::Array(arr) => {
                    let real_idx = if i < 0 {
                        (arr.len() as isize + i) as usize
                    } else {
                        i as usize
                    };
                    arr.get(real_idx)
                        .cloned()
                        .unwrap_or(serde_json::Value::Null)
                }
                _ => serde_json::Value::Null,
            };
            idx = close + 1;
            // Skip optional UTF-8 whitespace.
            while idx < rest.len() && rest.as_bytes()[idx].is_ascii_whitespace() {
                idx += 1;
            }
        }
    }
    current
}

// ---------------------------------------------------------------------------
// Loop Node
// ---------------------------------------------------------------------------
/// Built-in human review node executor.
///
/// Pauses workflow execution until a human reviews and approves/rejects.
/// Returns a Waiting state; the engine is responsible for pausing.
pub struct HumanReviewNodeExecutor;

#[async_trait]
impl NodeExecutor for HumanReviewNodeExecutor {
    async fn execute(
        &self,
        node: &NodeDef,
        context: &HashMap<String, serde_json::Value>,
        _wf_ctx: &WorkflowContext,
    ) -> Result<NodeResult, String> {
        let now = Local::now();

        let raw_message = node
            .config
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("Human review required");
        // Form placeholder is `请审核是否发送给客户：{{draft}}` — resolve
        // {{var}} placeholders (or a whole-value credential reference)
        // against the execution context so reviewers see the actual
        // content, not literal `{{draft}}`.
        let message = match resolve_runtime_string(raw_message, context, "human_review.message") {
            Ok(v) => v,
            Err(e) => return Ok(failed_node_result(&node.id, now, &e)),
        };

        Ok(NodeResult {
            node_id: node.id.clone(),
            output: serde_json::json!({
                "message": message,
                "status": "waiting_for_review",
            }),
            error: None,
            state: ExecutionState::Waiting,
            started_at: now,
            ended_at: Local::now(),
            metadata: HashMap::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// Question Classifier Node (1b-)
// ---------------------------------------------------------------------------
/// Evaluate a condition string against the context.
///
/// Supports:
/// - `{{var}}` template substitution OR bare variable names
///   (both `{{count}} > 5` and `count > 5` work)
/// - `==`, `!=`, `>`, `<`, `>=`, `<=` operators
///   (numeric comparison when both sides parse as numbers,
///   otherwise lexicographic string comparison)
/// - Bare variable name — truthy check against the context value
///   (numbers: non-zero; strings: boolean-spelling-aware — empty and
///   `"false"`/`"no"`/`"0"`/`"0.0"` falsy, same table as the literal
///   form; BUG-20261126-086 对齐前是裸 `!is_empty`)
/// - Literal `"true"` / `"false"` — boolean
pub fn evaluate_condition(condition: &str, context: &HashMap<String, serde_json::Value>) -> bool {
    let condition = condition.trim();
    if condition.is_empty() {
        return false;
    }

    // Step 1: Resolve {{var}} placeholders. After this the condition is a
    // literal expression like `5 > 3` or `hello == hello`.
    // 注意：条件边是表达式不是数据通道，不走 `resolve_runtime_string` 的
    // 凭据引用识别（`env:` 开头的条件表达式无意义；且本函数无节点语境，
    // 解析失败无处落 Failed—— 计划类 B 范围裁定）。
    //
    // BUG-20261119-195：带区间解析——替换值（节点输出/触发器载荷，LLM
    // 生成）可携带运算符字符且替换无转义，Step 3 的运算符切分必须知道
    // 哪些字节来自数据（跳过），否则切进数据内部、两文档形态路由反转。
    let (resolved_full, template_ranges) = resolve_prompt_template_with_ranges(condition, context);
    let mut rest = resolved_full.trim();
    // trim 推进文本起点：区间坐标同步平移（只平移前导量；尾随 trim 不
    // 影响剩余文本内的坐标）。
    let mut ranges = shift_ranges(
        &template_ranges,
        resolved_full.len() - resolved_full.trim_start().len(),
    );

    // Step 1.5: Negation prefix（缺陷 14 修复）。`!{{flag}}` 是
    // LLM 生成器表达否定分支的自然写法（能力表已同步收录该语法）；模板解析
    // 后字面以 `!` 开头 → 对剩余表达式取反。旧实现四步全不匹配落到 Step 4
    // 「非空即真」，"!true" 恒为真——否定分支无条件放行（静默错，违反诚实
    // 失败契约）。`!=` 是中缀运算符不会出现在表达式开头，无歧义。
    //
    // BUG-20261117-062：**迭代剥前缀**（计数 + 按奇偶取反，核心只求值一次）
    // 取代旧的自递归形态——旧代码 `!×N` 每层一帧且无深度帽，模板解析后的
    // 数据值（节点输出，LLM 生成）可携带上万 `!`，tokio worker 2MB 栈下
    // 直接栈溢出 abort 全进程（栈溢出不走 unwind，catch_unwind 救不了）。
    // 迭代形态语义与旧递归逐字节一致（旧递归入口会 trim，此处 `trim`
    // 保持同口径）。
    //
    // BUG-20261119-195：每次剥除推进文本起点 1 字节（`!`）+ 前导空白，
    // 区间同步平移保持对齐（数据值以 `!` 开头时剩余部分仍是数据）。
    let mut negations = 0usize;
    while let Some(inner) = rest.strip_prefix('!') {
        negations += 1;
        let stripped_ws = inner.len() - inner.trim_start().len();
        rest = inner.trim();
        ranges = shift_ranges(&ranges, 1 + stripped_ws);
    }
    let core = eval_condition_core(rest, &ranges, context);
    if negations % 2 == 1 { !core } else { core }
}

/// Step 2-4 主体（`evaluate_condition` 剥完否定前缀后的核心求值）。
///
/// 从 `evaluate_condition` 原样抽出（BUG-20261117-062 迭代化重构），
/// 语义锚点逐条保留。`resolved` 必须已 trim（调用方保证）；`data_ranges`
/// 是模板替换值在 `resolved` 坐标的字节区间（BUG-20261119-195，调用方
/// 随 trim / `!` 前缀剥除平移对齐）——Step 3 切分跳过区间内与引号段内
/// 的运算符。
fn eval_condition_core(
    resolved: &str,
    data_ranges: &[(usize, usize)],
    context: &HashMap<String, serde_json::Value>,
) -> bool {
    if resolved.is_empty() {
        // 旧递归形态 `!!` 剥空后走 evaluate_condition 入口空串臂 → false；
        // 迭代化后由本臂保持同值。
        return false;
    }

    // Step 2: Literal booleans (also covers cases where {{var}} resolved to
    // a boolean JSON value, which `resolve_prompt_template` stringifies as
    // "true"/"false"). "yes"/"no"/"1"/"0" 是边条件与人工配置的常见布尔拼写，
    // 统一在此收敛（统一定义；原 should_run_node 私有表已随缺陷 8 修复并入）。
    match resolved.to_lowercase().as_str() {
        "true" | "yes" | "1" => return true,
        "false" | "no" | "0" => return false,
        _ => {}
    }

    // Step 3: Comparison operators（BUG-20261119-195 切分升级）。
    //
    // 旧实现 `split_once(op)` 取该运算符在全文的**第一个出现**——模板
    // 替换是裸字符串拼接（无转义），数据值内运算符字符会劫持切分位置：
    // `{{msg}} >= 5` 遇 msg="3>=1" → resolved="3>=1 >= 5"，`>=` 命中数据
    // 内位置 1 → left="3" right="1 >= 5" 字典序 → true；同条件的裸名形态
    // `msg >= 5` 走 context 查询得 "3>=1" 字典序 → false——两种文档形态
    // 给相反路由（BUG-20261112-105 注释自述的未修半边）。修复：候选出现
    // 位置必须落在数据值区间与引号字面量段之外（引号段与 resolve_operand
    // 首尾配对剥引号同口径：无闭合不成段）。运算符优先级序与「第一个
    // 出现」口径原样保留——纯字面量表达式（无数据/引号干扰）切分位置
    // 逐字节不变，行为只收窄缺陷形态。
    let quotes = quote_spans(resolved);
    for op in [">=", "<=", "==", "!=", ">", "<"] {
        if let Some(pos) = find_operator_outside(resolved, op, data_ranges, &quotes) {
            let left = &resolved[..pos];
            let right = &resolved[pos + op.len()..];
            return compare_values(left.trim(), right.trim(), op, context);
        }
    }

    // Step 4: No operator — truthy check. If the expression is a bare
    // variable name, look it up in context and use the JSON value's
    // truthiness. Otherwise fall back to string truthiness.
    if let Some(val) = context.get(resolved) {
        return is_truthy(val);
    }
    is_truthy_str(resolved)
}

/// 区间坐标平移（BUG-20261119-195）：文本剥除前 `delta` 字节后的新坐标。
/// 起点 < `delta` 的区间裁剪到 0（数据值与 trim / `!` 前缀重叠时保住
/// 剩余部分），终点 ≤ `delta` 的区间消亡。
fn shift_ranges(ranges: &[(usize, usize)], delta: usize) -> Vec<(usize, usize)> {
    ranges
        .iter()
        .filter_map(|(s, e)| {
            let s = (*s).max(delta);
            if s >= *e {
                None
            } else {
                Some((s - delta, e - delta))
            }
        })
        .collect()
}

/// 引号字面量段（BUG-20261119-195）：首尾配对 `"` / `'`，段含两侧引号
/// 字节。无闭合不成段（该字符按普通文本参与后续扫描）——与
/// `resolve_operand` 的首尾配对剥引号同口径。段内运算符不参与 Step 3
/// 切分（`{{x}} == "a>=b"` 的引号内 `>=` 是数据不是运算符）。
fn quote_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        // 引号字节是 ASCII；i 落在多字节字符内部时 bytes[i] ≥ 0x80，
        // 恒不进本分支——`text[i + 1..]` 切片只在 i 为字符边界时发生。
        if (b == b'"' || b == b'\'')
            && let Some(rel) = text[i + 1..].find(b as char)
        {
            let close = i + 1 + rel;
            spans.push((i, close + 1));
            i = close + 1;
            continue;
        }
        i += 1;
    }
    spans
}

/// 运算符切点查找（BUG-20261119-195）：`op` 在 `text` 中第一个**不落在
/// 数据值区间与引号段内**的出现位置。运算符首字节是 ASCII，`pos + 1`
/// 恒为字符边界，逐候选推进安全。
fn find_operator_outside(
    text: &str,
    op: &str,
    data_ranges: &[(usize, usize)],
    quotes: &[(usize, usize)],
) -> Option<usize> {
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(op) {
        let pos = from + rel;
        let excluded = quotes
            .iter()
            .chain(data_ranges.iter())
            .any(|(s, e)| pos >= *s && pos < *e);
        if !excluded {
            return Some(pos);
        }
        from = pos + 1;
    }
    None
}

fn compare_values(
    left: &str,
    right: &str,
    op: &str,
    context: &HashMap<String, serde_json::Value>,
) -> bool {
    let lv = resolve_operand(left, context);
    let rv = resolve_operand(right, context);

    // Numeric comparison when both sides parse as numbers.
    // BUG-20261112-105：数值化覆盖字符串型数值——LLM 节点输出天然是
    // JSON 字符串（提取的数字字段以 "10" 形态进上下文），旧实现只认
    // Value::Number（as_f64），裸名比较（`count > 5`，count="10"）落字
    // 典序——"10" > "5" 字典序为 false（数值应为 true），而同条件的
    // `{{count}} > 5` 模板形（字面量代入 → 双侧解析数值）为 true：两种
    // 文档形态给相反路由。引号括起的非数值操作数解析失败仍落字典序臂
    // （w4a 钉住的形态不变）。
    if let (Some(a), Some(b)) = (numeric_operand(&lv), numeric_operand(&rv)) {
        return match op {
            ">=" => a >= b,
            "<=" => a <= b,
            "==" => a == b,
            "!=" => a != b,
            ">" => a > b,
            "<" => a < b,
            _ => false,
        };
    }

    // Fall back to string comparison.
    let ls = match &lv {
        serde_json::Value::String(s) => s.clone(),
        o => o.to_string(),
    };
    let rs = match &rv {
        serde_json::Value::String(s) => s.clone(),
        o => o.to_string(),
    };
    match op {
        ">=" => ls >= rs,
        "<=" => ls <= rs,
        "==" => ls == rs,
        "!=" => ls != rs,
        ">" => ls > rs,
        "<" => ls < rs,
        _ => false,
    }
}

/// 数值比较的操作数数值化（BUG-20261112-105）：Number 直取；String 按
/// 数值解析（trim 后）。解析失败 = None（落字典序臂）。
fn numeric_operand(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

/// Resolve one operand (left or right side of a comparison) to a JSON value.
///
/// - `"quoted"` / `'quoted'` → unquoted literal string
/// - bare name in context → context value (variable lookup)
/// - numeric/bool/null literal → corresponding JSON value
/// - anything else → unquoted literal string
pub(super) fn resolve_operand(
    s: &str,
    context: &HashMap<String, serde_json::Value>,
) -> serde_json::Value {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return serde_json::Value::Null;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        return serde_json::Value::String(trimmed[1..trimmed.len() - 1].to_string());
    }
    if let Some(v) = context.get(trimmed) {
        return v.clone();
    }
    if let Ok(n) = trimmed.parse::<f64>()
        && let Some(num) = serde_json::Number::from_f64(n)
    {
        return serde_json::Value::Number(num);
    }
    if trimmed == "true" {
        return serde_json::Value::Bool(true);
    }
    if trimmed == "false" {
        return serde_json::Value::Bool(false);
    }
    if trimmed == "null" {
        return serde_json::Value::Null;
    }
    serde_json::Value::String(trimmed.to_string())
}

pub(super) fn is_truthy_str(s: &str) -> bool {
    // BUG-20261126-086：falsy 表与 Step 2 布尔字面量表（"false"/"no"/"0"）
    // 对齐——"no" 是文档化布尔拼写（能力表+Step 2 同收），缺它则裸名
    // String("no") 与模板形 `{{flag}}` 结论相反（本 BUG 同族）。
    let t = s.trim();
    !t.is_empty()
        && !t.eq_ignore_ascii_case("false")
        && !t.eq_ignore_ascii_case("no")
        && t != "0"
        && t != "0.0"
}

fn is_truthy(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
        // BUG-20261126-086：字符串值改走 is_truthy_str（布尔拼写感知），
        // 与模板形 `{{flag}}`（字符串化后 Step 2/回退臂同表）和 Step 4
        // 未知名回退臂对齐。旧形态 `!s.is_empty()` 把 String("false")
        // 判真——裸名 `flag`（flag="false"）恒真、同数据 `{{flag}}` 恒假，
        // 两种文档形态给相反路由（BUG-105/195 同族第三例）；LLM 节点输出
        // 天然是 JSON 字符串（BUG-105 注释自述），布尔字段以 "false" 形态
        // 进上下文是常态不是边角。
        serde_json::Value::String(s) => is_truthy_str(s),
        serde_json::Value::Array(a) => !a.is_empty(),
        serde_json::Value::Object(o) => !o.is_empty(),
    }
}

/// 条件表达式守卫求值——缺陷 15「可证伪性二分」的单一真相源。三个生产
/// 求值面共用：条件边（`scheduler::eval_edge_conditions`）、condition
/// 节点（[`ConditionNodeExecutor`]）、loop 条件（LoopNodeExecutor /
/// LoopNodeStub）。
///
/// `resolve_prompt_template` 对缺失键保留 `{{…}}` 原样，残留 = 不可解析
/// 信号，按可证伪性分流（可证性判定只查**残留**占位符——BUG-20261129-005）：
/// - `Err`：残留占位符首段命中 `completed`（已完成节点集合）——该引用的
///   上游输出已完全落定、字段不存在可证 → 调用方必须诚实失败（节点
///   Failed / 执行 Failed / loop_error），绝不静默选边（缺陷 15 语义，
///   能力表对条件边明文承诺的行为）；
/// - `Ok(false)`：不可证（未定义变量 / 未执行节点——被丢弃分支、可选
///   触发器入参；含混合引用中未落定的那个引用）→ 整条条件按不成立
///   （保留 s12b 跳过语义）；
/// - 无残留 → 正常 [`evaluate_condition`]。
///
/// `site` 是错误消息的位点描述（如 `节点 branch 的条件边`）。注意：上游
/// 数据值本身含 `{{` 字面量时会误判为不可解析——可证臂落诚实 Failed、
/// 不可证臂落 false，两个方向都确定，不产生垃圾真值（与条件边的既有
/// 语义一致）。
pub(crate) fn eval_condition_with_falsifiability(
    condition: &str,
    context: &HashMap<String, serde_json::Value>,
    completed: &std::collections::HashSet<String>,
    site: &str,
) -> Result<bool, String> {
    let resolved = resolve_prompt_template(condition, context);
    if resolved.contains("{{") {
        // BUG-20261129-005：可证性判定只查**残留**占位符（resolved），不是
        // 原文全部占位符。混合引用（`{{A.val}} == {{B.x}}`，A 已完成、B 未
        // 执行——Kahn 层级调度的求值时机保证本节点激活时前驱均已终态，B
        // 不在 completed = 已终态且非完成，即被丢弃分支）时残留只有 B.x：
        // A 命中 completed 不构成「字段不存在可证」——上方 Err 臂契约
        // 「上游输出已完全落定」在混合形态不成立（B 的输出永不落定，B.x
        // 存在性不可证）→ 应落不可证臂 Ok(false) 跳过（s12b 语义），而非
        // 把「被丢弃分支」形态误升级为执行 Failed。单占位符幻觉 / 全部
        // 不可证两臂行为不变（resolved 残留 = 原文占位符）。原文形态的
        // 正确消费面是草稿期 lint（静态扫描，天然无 resolved）。
        let provable = placeholder_refs(&resolved)
            .iter()
            .any(|(head, _)| completed.contains(head.as_str()));
        if provable {
            // BUG-20261126-088 同族诊断面：占位符键按原文 exact-match 匹配
            // （裁决契约），首尾空白使运行期必然解析不到——错误消息不能把
            // 原因单一归到「字段不存在」（padded 正确字段引用会引导作者
            // 排查本无问题的 id/字段名）。检测到空白时追加归因提示。
            let padding_hint = {
                let padded = padded_placeholders(condition);
                if padded.is_empty() {
                    String::new()
                } else {
                    format!(
                        "；另检测到占位符 {} 内含首尾空白——占位符键按原文 \
                         exact-match 匹配（不做 trim），运行期解析不到，\
                         请去掉占位符内空白",
                        padded.join("、")
                    )
                }
            };
            return Err(format!(
                "{site}引用了已完成节点输出中不存在的字段（模板解析后仍残留 \
                 {{{{…}}}}）：{:?}。请核对上游节点 id 与其输出字段名（condition 节点 \
                 的输出字段是 condition_result）{}",
                condition, padding_hint
            ));
        }
        // 引用不可证伪：变量未提供/节点未执行 → 整条条件不成立。
        return Ok(false);
    }
    Ok(evaluate_condition(condition, context))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
