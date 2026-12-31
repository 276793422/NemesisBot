//! 草稿期语义 lint（2026-09-23 计划类 C：生成质量保障机制化）。
//!
//! 与 `engine::validate_workflow`（error 通道，管结构合法性）分离：lint 是
//! **warning 通道**，管「能跑但大概率不合意图」的语义陷阱。规则结论经
//! `DraftSummary.warnings` 透传到草稿面板 / wsapi / `workflow` 工具
//! （action=create）响应的 hints——生成器按工具描述的「有错修了重存」回路当轮自纠。
//!
//! 新 pitfall 的接入方式：加一条规则函数，无需动任何消费方。

use crate::nodes::{padded_placeholders, placeholder_refs};
use crate::types::Workflow;

/// 返回人类可读的 warning 列表（中文，面向生成器与用户）。
pub fn lint(wf: &Workflow) -> Vec<String> {
    let mut warnings = Vec::new();
    for node in &wf.nodes {
        match node.node_type.as_str() {
            "llm" => lint_llm(
                node.id.as_str(),
                node.config.get("max_tokens"),
                node.config.get("model"),
                &mut warnings,
            ),
            "http" => lint_http(node, &mut warnings),
            "loop" => lint_loop_mode(node, &mut warnings),
            _ => {}
        }
        lint_output_placeholder(node, &mut warnings);
        lint_node_timeout(node, &mut warnings);
        lint_composite_child_fields(node, &mut warnings);
    }
    if wf.triggers.is_empty() {
        warnings.push(
            "工作流没有配置任何触发器（triggers 为空）——只能通过 run_now 手动执行。\
             请确认这符合用户意图；若需要自动触发，添加 cron/event/message/webhook \
             触发器之一，并在回复中向用户说明启动方式"
                .to_string(),
        );
    }
    lint_edge_conditions(wf, &mut warnings);
    lint_node_condition_expressions(wf, &mut warnings);
    warnings
}

/// 推理模型的思维链会消耗输出预算——max_tokens 过小则只出思维链无文本
/// （glm-5.3-flash 实测 max_tokens=200 全军覆没，见 BUG 清账缺陷 2）。
/// model 填了档位名（如 "small"）——provider 400「模型不存在」
/// （E2E 实测，生成器把模型档位概念泄漏进 model 字段）。
fn lint_llm(
    node_id: &str,
    max_tokens: Option<&serde_json::Value>,
    model: Option<&serde_json::Value>,
    warnings: &mut Vec<String>,
) {
    if let Some(v) = max_tokens.and_then(|v| v.as_f64())
        && v < 500.0
    {
        warnings.push(format!(
            "节点 {node_id}（llm）max_tokens={v} 过小：推理模型的思维链会把它全部消耗，\
             导致无文本输出且节点失败——建议 ≥2000，或去掉该配置用 provider 默认值"
        ));
    }
    if let Some(m) = model.and_then(|v| v.as_str()) {
        let tier = m.trim().to_lowercase();
        if matches!(
            tier.as_str(),
            "auto"
                | "tiny"
                | "mini"
                | "small"
                | "normal"
                | "medium"
                | "big"
                | "large"
                | "huge"
                | "smart"
                | "fast"
                | "pro"
                | "max"
                | "ultra"
                | "lite"
                | "flash"
                | "turbo"
        ) {
            warnings.push(format!(
                "节点 {node_id}（llm）model=\"{m}\" 疑似档位名而不是模型名——\
                 provider 会报「模型不存在」且节点 Failed。model 应填具体模型名\
                 （vendor/model 格式，如 zhipu/glm-5.3-flash，`model list` 可查）；\
                 不确定就删掉 model 配置，用当前默认模型"
            ));
        }
    }
}

/// 凭据引用必须整值（`env:`/`yaml:`/`vault:` 前缀开头）。内嵌在
/// `Bearer vault:x`、`?key=env:X` 这类值里不会被模板层识别，会当字面量
/// 静默发出——部署前拦住。
fn lint_http(node: &crate::types::NodeDef, warnings: &mut Vec<String>) {
    let mut scan = |field: &str, value: &str| {
        for prefix in ["env:", "yaml:", "vault:"] {
            if value.contains(prefix) && !value.trim_start().starts_with(prefix) {
                warnings.push(format!(
                    "节点 {}（http）{} 的值内嵌了 \"{}\" 但未以它开头——凭据引用必须\
                     是完整值才会在运行时解析，内嵌会被当字面量发出。把引用拆成\
                     独立 header/模板变量",
                    node.id, field, prefix
                ));
            }
        }
    };
    if let Some(u) = node.config.get("url").and_then(|v| v.as_str()) {
        scan("url", u);
    }
    if let Some(b) = node.config.get("body").and_then(|v| v.as_str()) {
        scan("body", b);
    }
    if let Some(headers) = node.config.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in headers {
            if let Some(s) = v.as_str() {
                scan(&format!("headers.{k}"), s);
            }
        }
    }
}

/// loop 节点 mode 词表检查（BUG-20261129-006 同族运行期面）：执行器只认
/// `counter`（缺省）/`foreach`（loop_sub.rs 精确匹配），validate 不校验
/// mode 值——非法值（如旧能力表承诺过的 "list"）静默按 counter 空转：
/// items 不解析、{{item}} 不绑定、跑满 max_iterations，零报错。另查
/// foreach 缺 items（resolve 得空列表 → 每次 0 轮「正常完成」的静默空转）。
fn lint_loop_mode(node: &crate::types::NodeDef, warnings: &mut Vec<String>) {
    let mode = node
        .config
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("counter");
    if mode != "counter" && mode != "foreach" {
        warnings.push(format!(
            "节点 {}（loop）mode=\"{mode}\" 不被识别——只认 counter（缺省，固定次数跑 \
             max_iterations）/ foreach（迭代 items 列表）；当前值会按 counter 空转，\
             配置的 items 不会生效。请改为 counter 或 foreach 并重存",
            node.id
        ));
    }
    if mode == "foreach" && !node.config.contains_key("items") {
        warnings.push(format!(
            "节点 {}（loop）mode=\"foreach\" 但缺少 items——列表解析为空，每次运行 \
             0 轮即「正常完成」的静默空转。items 填节点引用（如 {{{{上游节点id.字段}}}}）\
             或字面量数组",
            node.id
        ));
    }
}

/// 节点 `timeout` 字段解析失败预警（BUG-20261129-007，F4 消费缝面）：
/// parse_duration 是 Go 全量形态的**真子集**（复数 "1.5s"/复合 "2m30s"/
/// 毫秒 "500ms"/天 "30d" 均不接受，子集语义被 types 测试钉死），而
/// `NodeDef::timeout_duration()` 对解析失败静默落 None——节点**无限超时**
/// 运行，零报错。手写 YAML / Go 共享定义文件 / 生成器幻觉都可能带进
/// 不可解析形态，草稿期点名让作者当轮自纠。零时长（"0"/"0s"）是成功
/// 解析 + 刻意不限语义（types.rs 消费缝 doc），不预警。
fn lint_node_timeout(node: &crate::types::NodeDef, warnings: &mut Vec<String>) {
    if let Some(t) = node.timeout.as_deref()
        && crate::types::parse_duration(t).is_none()
    {
        warnings.push(format!(
            "节点 {}（{}）timeout=\"{t}\" 无法解析——超时会被静默忽略，节点不限时运行。\
             接受的形态：纯数字秒（\"90\"）或 \"30s\"/\"5m\"/\"1h\"；不支持小数 \
             （\"1.5s\"）、复合（\"2m30s\"）、毫秒（\"500ms\"）与天/周单位（\"30d\"）\
             ——亚秒/高精度需求用节点自身的时间配置（delay 的 seconds 支持小数）",
            node.id, node.node_type
        ));
    }
}

/// 复合节点（loop/parallel）内联子节点的死字段预警（BUG-20261129-008，
/// 死配置面；B62 2026-12-27 收缩）：解析器把 retry_count/timeout/
/// depends_on/is_terminal 装进子 NodeDef（形态被接受、validate 不拒）。
/// B62 后 retry_count/timeout 已在内联执行路径兑现（loop_sub 顺序迭代 /
/// parallel JoinSet 并发均走 scheduler 同源 execute_node_with_retry_timeout
/// 共用函数），不再是死配置——剩余死字段只有 depends_on（不影响执行
/// 顺序：loop 按数组顺序、parallel 并发）与 is_terminal（不产生输出
/// 合并）。容器语义对齐执行器：parallel 是 nodes 优先 branches 兜底，
/// loop 只认 nodes。BUG-20270101-002 同族追加：子节点 timeout 活配置
/// 的解析预警（BUG-20261129-007 的 lint_node_timeout 只走顶层，子节点
/// 面在本函数走查——与死字段共用同一容器语义与遍历）。BUG-20270101-005
/// 再补形态错型面：子节点 timeout 非字符串 / retry_count 非数字（顶层
/// typed 字段会 parse 报错、子节点 raw JSON 双静默）。
fn lint_composite_child_fields(node: &crate::types::NodeDef, warnings: &mut Vec<String>) {
    const DEAD_FIELDS: [&str; 2] = ["depends_on", "is_terminal"];
    if !matches!(node.node_type.as_str(), "loop" | "parallel") {
        return;
    }
    let children = if node.node_type == "loop" {
        node.config.get("nodes").and_then(|v| v.as_array())
    } else {
        node.config
            .get("nodes")
            .and_then(|v| v.as_array())
            .or_else(|| node.config.get("branches").and_then(|v| v.as_array()))
    };
    let Some(children) = children else {
        return;
    };
    let mut offenders: Vec<String> = Vec::new();
    let mut fields_hit: Vec<&str> = Vec::new();
    for child in children {
        let Some(obj) = child.as_object() else {
            continue;
        };
        let hit: Vec<&str> = DEAD_FIELDS
            .iter()
            .copied()
            .filter(|f| obj.contains_key(*f))
            .collect();
        if hit.is_empty() {
            continue;
        }
        offenders.push(
            obj.get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("(无id)")
                .to_string(),
        );
        for f in hit {
            if !fields_hit.contains(&f) {
                fields_hit.push(f);
            }
        }
    }
    if !offenders.is_empty() {
        warnings.push(format!(
            "节点 {}（{}）内联子节点 {} 设置了在内联执行中不生效的字段（{}）——\
             子节点在复合体内按声明顺序/并发直接执行：depends_on 不影响\
             执行顺序（loop 按数组顺序、parallel 并发），is_terminal 不产生输出合并。\
             retry_count/timeout 已在内联执行中生效（无需上移到复合节点）",
            node.id,
            node.node_type,
            offenders.join("、"),
            fields_hit.join("/")
        ));
    }
    // BUG-20270101-002 同族（承接 BUG-20261129-007）：B62 后子节点 timeout
    // 是活配置（B62 共用函数消费 timeout_duration），但 007 的 lint 只走
    // 顶层 wf.nodes——内联子节点不可解析 timeout（真子集形态：复数/复合/
    // 毫秒/天）静默落 None = 单次尝试无超时墙钟，零报错。与 007 同款点名
    // + 解析形态清单；零时长（"0"/"0s"）是成功解析 + 刻意不限语义，不预警。
    let mut timeout_offenders: Vec<String> = Vec::new();
    // BUG-20270101-005：非字符串/非数字形态面——顶层 NodeDef 字段是严格
    // typed（timeout: Option<String> / retry_count: usize），同形态在顶层
    // 是 parse 响亮报错；内联子节点是 raw JSON 无 schema，消费侧
    // get_config_node_list 只认 as_str / as_u64，其余形态静默落 None
    // （timeout = 不限时、retry_count = 0 重试），零信号。BUG-20270101-002
    // 补子节点 lint 时同样只查 as_str 形态，数字/字符串错型仍是双静默。
    let mut timeout_shape_offenders: Vec<String> = Vec::new();
    let mut retry_shape_offenders: Vec<String> = Vec::new();
    for child in children {
        let Some(obj) = child.as_object() else {
            continue;
        };
        let child_id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("(无id)");
        match obj.get("timeout") {
            None => {}
            Some(t) => match t.as_str() {
                Some(s) => {
                    if crate::types::parse_duration(s).is_none() {
                        timeout_offenders.push(format!("{}（timeout={s:?}）", child_id));
                    }
                }
                None => {
                    // null 例外：YAML `timeout:`（显式置空）在顶层 Option<String>
                    // 是合法 None、子节点同形态落 None 零行为分歧——不预警。
                    if !t.is_null() {
                        timeout_shape_offenders.push(format!("{}（timeout={t}）", child_id));
                    }
                }
            },
        }
        if let Some(rc) = obj.get("retry_count")
            && rc.as_u64().is_none()
            && !rc.is_null()
        {
            // null 同 timeout 例外：子节点行为 = 缺失默认 0，零分歧不预警。
            retry_shape_offenders.push(format!("{}（retry_count={rc}）", child_id));
        }
    }
    if !timeout_offenders.is_empty() {
        warnings.push(format!(
            "节点 {}（{}）内联子节点 {} 的 timeout 无法解析——超时会被静默忽略，\
             子节点不限时运行。接受的形态：纯数字秒（\"90\"）或 \"30s\"/\"5m\"/\"1h\"；\
             不支持小数（\"1.5s\"）、复合（\"2m30s\"）、毫秒（\"500ms\"）与天/周单位（\"30d\"）\
             ——亚秒/高精度需求用节点自身的时间配置（delay 的 seconds 支持小数）",
            node.id,
            node.node_type,
            timeout_offenders.join("、")
        ));
    }
    if !timeout_shape_offenders.is_empty() {
        warnings.push(format!(
            "节点 {}（{}）内联子节点 {} 的 timeout 是非字符串形态（数字/布尔等）——\
             消费侧只认字符串，该值被静默忽略、子节点不限时运行；顶层同形态会直接 \
             parse 报错，复合子节点无 schema 校验，请写成字符串形态（\"90\" 或 \
             \"30s\"/\"5m\"/\"1h\"）",
            node.id,
            node.node_type,
            timeout_shape_offenders.join("、")
        ));
    }
    if !retry_shape_offenders.is_empty() {
        warnings.push(format!(
            "节点 {}（{}）内联子节点 {} 的 retry_count 是非数字形态（字符串等）——\
             消费侧只认数字，该值被静默忽略、按 0 重试执行（首败即终）；顶层同形态会 \
             直接 parse 报错，复合子节点无 schema 校验，请写成数字形态（retry_count: 3）",
            node.id,
            node.node_type,
            retry_shape_offenders.join("、")
        ));
    }
}

/// `{{节点id.output}}` 占位符——`output` 不是任何节点的输出字段名，
/// 模板不会替换、字面量原样发给下游（E2E 实测生成器高频臆造此形式，
/// 见 BUG 清账缺陷 6）。字段名按节点类型枚举：http 是 body/status_code，
/// llm 是 text；整个输出 JSON 用 `{{节点id}}`。
fn lint_output_placeholder(node: &crate::types::NodeDef, warnings: &mut Vec<String>) {
    let fields: &[&str] = match node.node_type.as_str() {
        "llm" => &["prompt", "system_prompt"],
        "agent" => &["prompt"],
        "http" => &["url", "body"],
        _ => return,
    };
    for field in fields {
        if let Some(s) = node.config.get(*field).and_then(|v| v.as_str())
            && (s.contains(".output}}") || s.contains(".output }}"))
        {
            warnings.push(format!(
                "节点 {}（{}）{} 里写了 {{{{….output}}}}——output 不是输出字段名，\
                 不会被替换，字面量会原样进入下游。http 节点字段用 \
                 {{{{节点id.body}}}}/{{{{节点id.status_code}}}}，llm 节点用 \
                 {{{{节点id.text}}}}，整个输出 JSON 用 {{{{节点id}}}}",
                node.id, node.node_type, field
            ));
        }
    }
}

/// 条件边引用了不存在的节点 id，或引用 condition 节点时字段名不是
/// `condition_result`（E 级复核实测：生成器把 condition 输出字段幻觉成
/// `passed`，`{{check.passed}}` 运行期解析不到、落「非空即真」兜底，路由
/// 与数据脱钩）。草稿期点名字段让生成器当轮自纠；运行期调度器把未解析
/// 条件升级为 Failed（缺陷 15，双保险）。首段不是任何节点 id 的引用
/// （变量/触发器入参，如 `{{payload.value}}`）静态不可判，交运行期把关。
fn lint_edge_conditions(wf: &Workflow, warnings: &mut Vec<String>) {
    let node_types: std::collections::HashMap<&str, &str> = wf
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.node_type.as_str()))
        .collect();
    for edge in &wf.edges {
        let Some(cond) = edge.condition.as_deref() else {
            continue;
        };
        lint_condition_field_hallucination(
            &format!("条件边 {}→{} ", edge.from_node, edge.to_node),
            cond,
            &node_types,
            warnings,
        );
        lint_condition_padded_placeholders(
            &format!("条件边 {}→{} ", edge.from_node, edge.to_node),
            cond,
            warnings,
        );
    }
}

/// condition / loop 节点自身的 `condition` 表达式走同一规则（缺陷 15
/// 同类清账：能力表 condition 节点示例本身就是 `!{{check.passed}}` 形态，
/// 草稿期与条件边同等预警，双保险才完整）。loop 表达式引用 body 内联
/// 子节点不在 wf.nodes 里，静态不可判（首段查不到节点 id 自然跳过），
/// 交运行期守卫。
fn lint_node_condition_expressions(wf: &Workflow, warnings: &mut Vec<String>) {
    let node_types: std::collections::HashMap<&str, &str> = wf
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.node_type.as_str()))
        .collect();
    for node in &wf.nodes {
        if !matches!(node.node_type.as_str(), "condition" | "loop") {
            continue;
        }
        let Some(cond) = node.config.get("condition").and_then(|v| v.as_str()) else {
            continue;
        };
        lint_condition_field_hallucination(
            &format!("节点 {}（{}）的 condition 表达式 ", node.id, node.node_type),
            cond,
            &node_types,
            warnings,
        );
        lint_condition_padded_placeholders(
            &format!("节点 {}（{}）的 condition 表达式 ", node.id, node.node_type),
            cond,
            warnings,
        );
    }
}

/// 占位符内首尾空白预警（缺陷 15 同族诊断面）：替换语义是裁决过的
/// exact-match（不 trim，`resolve_prompt_template` 契约钉），`{{ flag }}`
/// 与 `{{flag}}` 是**不同键**——带空白的占位符运行期必然解析不到（缺失
/// 键保留原文 → 条件残留 → 可证伪性分流）。`{{ flag }}` 拼写来自
/// Go template / Jinja 习惯，作者无从知晓这里不 trim——草稿期点名原文，
/// 生成器当轮自纠。
fn lint_condition_padded_placeholders(site: &str, cond: &str, warnings: &mut Vec<String>) {
    for padded in padded_placeholders(cond) {
        warnings.push(format!(
            "{site}占位符 {padded} 内含首尾空白——占位符键按原文 exact-match \
             匹配（不做 trim），运行期解析不到。去掉占位符内空白\
             （如 {{{{flag}}}}）"
        ));
    }
}

/// 字段幻觉检查的单一规则（lint_edge_conditions 与
/// lint_node_condition_expressions 共用）：占位符首段是本 workflow 的
/// condition 节点且字段名不是 condition_result → 预警。
fn lint_condition_field_hallucination(
    site: &str,
    cond: &str,
    node_types: &std::collections::HashMap<&str, &str>,
    warnings: &mut Vec<String>,
) {
    for (head, field) in placeholder_refs(cond) {
        let Some(node_type) = node_types.get(head.as_str()) else {
            // 引用的首段不是节点 id：变量/触发器入参，运行期把关。
            continue;
        };
        let Some(field) = field else {
            // `{{节点id}}` 整体输出，合法。
            continue;
        };
        if node_type == &"condition" && field != "condition_result" {
            // 占位符原文用独立 format 构造，避免 format! 花括号转义错数。
            let bad = format!("{{{{{}.{}}}}}", head, field);
            let good = format!("{{{{{}.condition_result}}}}", head);
            warnings.push(format!(
                "{site}引用了 {bad}——condition 节点的输出字段是 \
                 condition_result，不存在字段 {field:?}，运行期会因解析不到直接 \
                 Failed。改用 {good}"
            ));
        }
    }
}

#[cfg(test)]
mod tests;
