//! YAML/JSON workflow parser and validator.
//!
//! Mirrors the Go `parser.go` with YAML/JSON parsing via serde,
//! and comprehensive validation (unique IDs, edge references, DAG check).

use std::collections::HashSet;
use std::path::Path;

use crate::scheduler::topological_sort;
use crate::types::Workflow;

/// BUG-20261123-031：retry_count 装载期上限。无界 retry_count（手写/三方
/// 生成的 YAML `retry_count: 1000000000000`）让裸 CLI workflow run（无
/// gateway 墙钟预算护栏）每节点退避自旋：退避 (attempt+1)*500ms 对 N 次
/// 重试求和 ~ N²·0.25s，巨值在数学上近似永久挂起，且每次重试都重放节点
/// 副作用。上限 100 与 loop 节点 safety_cap 同族：重试是瞬态故障手段，
/// 连续 100 次失败 = 系统性故障，该转人工不是继续烧。顶层与 parallel/loop
/// 内联复合子节点同判（BUG-20270101-002：子节点值被 B62 共用函数原样消费）。
pub(crate) const MAX_RETRY_COUNT: usize = 100;

/// Parse a YAML or JSON byte slice into a Workflow definition.
pub fn parse(data: &[u8]) -> Result<Workflow, String> {
    // YAML 嵌套深度词法闸（BUG-20261110-044 同族接线）：serde_yaml 0.9
    // 递归下降对深嵌套栈溢出（abort 不可捕获）；工作流定义文件可被模型
    // file-write 写入（defs/drafts 目录），与远端 SKILL.md 同一不可信
    // 输入面。JSON 字节也过此门（YAML 1.2 超集）——合法 workflow 深度
    // ≤10，64 上限不误伤（serde_json 直解路径另有原生 128 层递归闸）。
    let text = String::from_utf8_lossy(data);
    nemesis_utils::yaml_depth::check_yaml_nesting_depth(&text)?;
    // Try YAML first (YAML is a superset of JSON)
    serde_yaml::from_slice(data).map_err(|e| format!("parse error: {}", e))
}

/// Parse a JSON byte slice into a Workflow definition.
pub fn parse_json(data: &[u8]) -> Result<Workflow, String> {
    serde_json::from_slice(data).map_err(|e| format!("JSON parse error: {}", e))
}

/// Read and parse a file (YAML or JSON) into a Workflow definition.
pub fn parse_file(path: &Path) -> Result<Workflow, String> {
    let data = std::fs::read(path).map_err(|e| format!("read file {:?}: {}", path, e))?;
    parse(&data)
}

/// Validate a Workflow definition for correctness.
///
/// Checks:
/// - Workflow has a name
/// - At least one node exists
/// - All node IDs are unique
/// - All edge references point to valid nodes
/// - The graph is a valid DAG (no cycles)
/// - Trigger types are recognized
/// - Cron triggers have a parseable schedule (`schedule`/legacy `expression`;
///   BUG-20261214-018 — unparseable/missing silently never fires otherwise)
/// - transform expressions are in the supported set (BUG-20261213-047) and
///   regex_match patterns compile (BUG-20261214-018)
pub fn validate(wf: &Workflow) -> Result<(), String> {
    if wf.name.is_empty() {
        return Err("workflow must have a name".to_string());
    }

    if wf.nodes.is_empty() {
        return Err(format!(
            "workflow {:?} must have at least one node",
            wf.name
        ));
    }

    // Check unique node IDs
    let mut node_ids = HashSet::new();
    for n in &wf.nodes {
        if n.id.is_empty() {
            return Err(format!("node missing id in workflow {:?}", wf.name));
        }
        if node_ids.contains(&n.id) {
            return Err(format!(
                "duplicate node id {:?} in workflow {:?}",
                n.id, wf.name
            ));
        }
        node_ids.insert(n.id.clone());
    }

    // Validate edges reference existing nodes
    for (i, e) in wf.edges.iter().enumerate() {
        if !node_ids.contains(&e.from_node) {
            return Err(format!(
                "edge {} references unknown 'from' node {:?}",
                i, e.from_node
            ));
        }
        if !node_ids.contains(&e.to_node) {
            return Err(format!(
                "edge {} references unknown 'to' node {:?}",
                i, e.to_node
            ));
        }
    }

    // Validate DependsOn references
    for n in &wf.nodes {
        for dep in &n.depends_on {
            if !node_ids.contains(dep) {
                return Err(format!("node {:?} depends_on unknown node {:?}", n.id, dep));
            }
        }
    }

    // BUG-20261213-047：transform 表达式装载期校验——支持集单一真相源
    // SUPPORTED_TRANSFORM_EXPRESSIONS（nodes::control），未知表达式在装载
    // 期点名校验失败，不再漂移到运行期才爆（出厂模板 normalize 实证：
    // 首跑节点失败、整条 workflow 报废）。
    //
    // BUG-20261214-018（047 同族补齐）：regex_match 的 pattern 编译同样
    // 上下文无关——坏 pattern 装载期点名拒绝（否则每跑必炸）；空 arg
    // 刻意不拦（运行期 "arg (pattern) is required" 诚实报错，语义归运行期）。
    //
    // BUG-20261219-010：闸覆盖 parallel/loop 内联复合子节点——旧版只走顶层
    // wf.nodes，内联子节点运行期经 execute_inline_node 同样分派
    // TransformNodeExecutor 却完全绕过本闸：未知表达式/坏 pattern 首跑才败
    // （正是 047 要消灭的形态）。同模块两先例（human_review 拒绝闸、
    // subworkflow 环检测引用收集）都走内联，此处对齐；expression 缺席 =
    // 缺省 identity 语义放行（既有契约），顶层与内联同判。
    for n in &wf.nodes {
        let config_value = serde_json::to_value(&n.config).unwrap_or(serde_json::Value::Null);
        if n.node_type == "transform" {
            validate_transform_contract(&n.id, &config_value)?;
        }
        if matches!(n.node_type.as_str(), "parallel" | "loop") {
            validate_transform_composite_children(&n.id, &config_value)?;
        }
    }

    // 所有注册入口（register_workflow / persist_workflow / UI 实时校验 /
    // drafts apply）都过本函数，单点闸成立。上限值见模块级 MAX_RETRY_COUNT。
    for n in &wf.nodes {
        if n.retry_count > MAX_RETRY_COUNT {
            return Err(format!(
                "node {:?} retry_count {} exceeds max {} (retries are for transient \
                 failures; sustained failures need human attention, not unbounded \
                 re-execution)",
                n.id, n.retry_count, MAX_RETRY_COUNT
            ));
        }
    }
    // BUG-20270101-002（031 同族补齐）：上限闸递归覆盖 parallel/loop 内联
    // 复合子节点——上面只走顶层 wf.nodes，而内联子节点的 retry_count 由
    // get_config_node_list 解析（nodes/mod.rs，u64→usize）、被调度器 B62
    // 共用函数 execute_node_with_retry_timeout 原样消费（scheduler.rs
    // `let max_retries = node.retry_count`），完全绕过本闸：巨值注册成功，
    // 裸 CLI run 退避自旋近似永久挂起 + 每次重试重放副作用（正是 031
    // 封死的形态）。lint.rs 明文「retry_count/timeout 已在内联执行中生效」
    // = 活配置，上限语义必须与顶层一致。内联子节点闸对齐纪律同
    // BUG-20261219-010（transform 同族先例）。
    for n in &wf.nodes {
        if matches!(n.node_type.as_str(), "parallel" | "loop") {
            let config_value = serde_json::to_value(&n.config).unwrap_or(serde_json::Value::Null);
            validate_retry_count_composite_children(&n.id, &config_value)?;
        }
    }

    // Reject pausing nodes (human_review) inside composite blocks
    // (parallel/loop). Composite executors key success off
    // `state != Failed`, so a child stuck in Waiting would be swallowed as
    // a completed branch — the workflow would finish without the human
    // approval that must gate downstream nodes (the 缺陷 9 invariant:
    // downstream never runs before review resolves). Composite children
    // also have no per-child checkpointing, so propagating Waiting would
    // re-execute every child (side effects doubled) on resume — the honest
    // form is rejection here, before anything runs.
    for n in &wf.nodes {
        if matches!(n.node_type.as_str(), "parallel" | "loop") {
            let config_value = serde_json::to_value(&n.config).unwrap_or(serde_json::Value::Null);
            reject_pausing_composite_children(&wf.name, &n.id, &config_value)?;
        }
    }

    // Check for cycles using topological sort
    if let Err(e) = topological_sort(&wf.nodes, &wf.edges) {
        return Err(format!("workflow {:?}: {}", wf.name, e));
    }

    // Validate trigger configs
    for (i, t) in wf.triggers.iter().enumerate() {
        match t.trigger_type.as_str() {
            "cron" | "webhook" | "event" | "message" => {}
            other => {
                return Err(format!("trigger {} has unknown type {:?}", i, other));
            }
        }
        // BUG-20261214-018（047 同族补齐）：cron 触发器装载期校验。
        // 排程链的失败形态是 warn + skip（cron_specs_from_workflow 缺键臂 /
        // spawn_cron_task 解析臂）——workflow 注册成功、列表在显、**永不触
        // 火**且无任何用户可见错误（比 047 的「首跑即败」更糟）。两类
        // authoring 错误均上下文无关，装载期点名拒绝：
        // - schedule/expression 键全缺（键解析走 cron_schedule_from_config
        //   单一真相源，BUG-20261114-042 别名契约保持——legacy 文件照常
        //   排程，无键才拒）；
        // - 表达式不可解析（croner 与真实排程同源解析，严格度精确一致，
        //   零误拒）。
        if t.trigger_type == "cron" {
            let Some(schedule) = crate::triggers::cron_schedule_from_config(&t.config) else {
                return Err(format!(
                    "workflow {:?}: trigger {} (cron) missing 'schedule' field (legacy \
                     alias 'expression' also accepted) — a cron trigger without a \
                     schedule silently never fires",
                    wf.name, i
                ));
            };
            if let Err(e) = <croner::Cron as std::str::FromStr>::from_str(schedule) {
                return Err(format!(
                    "workflow {:?}: trigger {} (cron) has invalid schedule {:?}: {} — \
                     an unparseable expression is skipped at scheduling time and \
                     never fires",
                    wf.name, i, schedule, e
                ));
            }
        }
    }

    Ok(())
}

/// Walk a composite node's config for `human_review` children (recursive, so
/// nested parallel/loop blocks are covered) and reject the first one found.
/// Child shape mirrors `get_config_node_list`: `nodes` / `branches` arrays of
/// node objects with `node_type` (or legacy `type`).
fn reject_pausing_composite_children(
    workflow_name: &str,
    composite_id: &str,
    config: &serde_json::Value,
) -> Result<(), String> {
    for key in &["nodes", "branches"] {
        let Some(arr) = config.get(*key).and_then(|v| v.as_array()) else {
            continue;
        };
        for child in arr {
            let Some(obj) = child.as_object() else {
                continue;
            };
            let child_type = obj
                .get("node_type")
                .or_else(|| obj.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let child_id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("(无 id)");
            if child_type == "human_review" {
                return Err(format!(
                    "workflow {:?}: composite 节点 {:?} 的 {} 子节点 {:?} 是 human_review——\
                     审批暂停类节点不支持放在 parallel/loop 内（子节点 Waiting 会被当成功吞掉，\
                     审批永远不发生）。请把它移到顶层作为独立节点",
                    workflow_name, composite_id, key, child_id
                ));
            }
            if matches!(child_type, "parallel" | "loop") {
                let child_config = obj
                    .get("config")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                reject_pausing_composite_children(workflow_name, composite_id, &child_config)?;
            }
        }
    }
    Ok(())
}

/// BUG-20261219-010（承接 047/018）：单 transform 节点装载契约——缺键放行
/// （运行期缺省 identity），未知表达式 / 坏 regex_match pattern 点名拒绝。
fn validate_transform_contract(node_id: &str, config: &serde_json::Value) -> Result<(), String> {
    if let Some(expr) = config.get("expression").and_then(|v| v.as_str())
        && !crate::nodes::SUPPORTED_TRANSFORM_EXPRESSIONS.contains(&expr)
    {
        return Err(format!(
            "node {:?} unknown transform expression {:?} (supported: {})",
            node_id,
            expr,
            crate::nodes::SUPPORTED_TRANSFORM_EXPRESSIONS.join(", ")
        ));
    }
    if config.get("expression").and_then(|v| v.as_str()) == Some("regex_match")
        && let Some(pattern) = config.get("arg").and_then(|v| v.as_str())
        && !pattern.is_empty()
        && let Err(e) = regex::Regex::new(pattern)
    {
        return Err(format!(
            "node {:?} regex_match pattern {:?} does not compile: {} \
             (the node would fail on every run)",
            node_id, pattern, e
        ));
    }
    Ok(())
}

/// BUG-20261219-010：递归走 parallel/loop 内联复合子节点（nodes/branches，
/// node_type 或 legacy type），transform 子节点适用与顶层相同的装载契约；
/// 错误信息带 parent/child 路径标签。
fn validate_transform_composite_children(
    composite_id: &str,
    config: &serde_json::Value,
) -> Result<(), String> {
    for key in &["nodes", "branches"] {
        let Some(arr) = config.get(*key).and_then(|v| v.as_array()) else {
            continue;
        };
        for child in arr {
            let Some(obj) = child.as_object() else {
                continue;
            };
            let child_type = obj
                .get("node_type")
                .or_else(|| obj.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let child_id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("(无 id)");
            let child_label = format!("{composite_id}/{child_id}");
            if child_type == "transform" {
                let child_config = obj
                    .get("config")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                validate_transform_contract(&child_label, &child_config)?;
            }
            if matches!(child_type, "parallel" | "loop") {
                let child_config = obj
                    .get("config")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                validate_transform_composite_children(&child_label, &child_config)?;
            }
        }
    }
    Ok(())
}

/// BUG-20270101-002（承接 031）：retry_count 上限闸递归走 parallel/loop
/// 内联复合子节点（nodes/branches，node_type 或 legacy type），错误信息带
/// parent/child 全链路径标签。键读取形态与 get_config_node_list（nodes/
/// mod.rs）精确同源：`retry_count` 键 + `as_u64`，缺失/非数（负数等）
/// = 0 放行（消费侧 `unwrap_or(0)` 同语义）；上限锚模块级 MAX_RETRY_COUNT。
fn validate_retry_count_composite_children(
    composite_id: &str,
    config: &serde_json::Value,
) -> Result<(), String> {
    for key in &["nodes", "branches"] {
        let Some(arr) = config.get(*key).and_then(|v| v.as_array()) else {
            continue;
        };
        for child in arr {
            let Some(obj) = child.as_object() else {
                continue;
            };
            let child_type = obj
                .get("node_type")
                .or_else(|| obj.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let child_id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("(无 id)");
            let child_label = format!("{composite_id}/{child_id}");
            if let Some(rc) = obj.get("retry_count").and_then(|v| v.as_u64())
                && rc > MAX_RETRY_COUNT as u64
            {
                return Err(format!(
                    "node {child_label:?} retry_count {rc} exceeds max {MAX_RETRY_COUNT} \
                     (composite children are executed by the same scheduler path as \
                     top-level nodes; retries are for transient failures, sustained \
                     failures need human attention, not unbounded re-execution)"
                ));
            }
            if matches!(child_type, "parallel" | "loop") {
                let child_config = obj
                    .get("config")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                validate_retry_count_composite_children(&child_label, &child_config)?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
