//! Condition evaluation engine for workflow expressions.
//!
//! ⚠️ DEPRECATED / 非运行期求值器（R4116 决策 D5.b 用户拍板）：
//!
//! 本模块**不参与运行期**条件判定——workflow 的三个条件面（条件边
//! scheduler.rs / condition 节点 control.rs / loop 条件 loop_sub.rs）
//! 全部走 `eval_condition_with_falsifiability` 单一真相源，lint.rs 也不
//! 引用本模块；`conditions::evaluate` 全仓零生产消费。保留仅为 Go
//! `conditions.go` 镜像与语法参考。两套求值器**语义已劈叉**：本模块
//! 支持 and/or 组合 + contains/starts_with 词算子 + 括号嵌套，运行期
//! 求值器不支持（能力表承诺 AND 走多条入边）——**勿把本模块的语法面
//! 当作运行期条件表达式的能力承诺**，新代码禁止引用本模块。
//!
//! 历史能力注记（仅本模块内有效）：支持比较运算符（==, !=, >, <, >=,
//! <=）、字符串算子（contains, starts_with, ends_with, matches）、逻辑
//! 算子（and, or, not）。镜像 Go `conditions.go`。

use std::collections::HashMap;

/// 条件表达式递归求值的最大嵌套深度（括号/`not ` 层数合计）。
///
/// BUG-20261117-062：`eval_expression` ↔ `eval_comparison` 乒乓剥括号的
/// 递归下降此前无深度帽，而条件串在求值前先经 `{{var}}` 解析——**变量值
/// （节点输出，LLM 生成文本）可携带上万层 `(` 或 `not `**，tokio worker
/// 线程 2MB 栈下 ~5-10K 帧即打穿；Rust 栈溢出是 abort 非 unwind，
/// catch_unwind 救不了，整个 gateway 进程死亡。帽值对齐 serde_json
/// RECURSION_LIMIT（128）先例——合法条件表达式的嵌套远低于此。
/// 超限 = 诚实 Err（调用方 condition 节点已有 failed_node_result 落点）。
const MAX_EXPR_DEPTH: usize = 128;

/// Evaluate a condition expression against a set of variables.
///
/// ⚠️ DEPRECATED（R4116 决策 D5.b）：非运行期求值器，全仓零生产消费——
/// 运行期三条件面走 `eval_condition_with_falsifiability`，勿引用本函数；
/// 语法面与运行期求值器已劈叉（见模块头注记）。
///
/// Supported operators:
/// - Comparison: ==, !=, >, <, >=, <=
/// - String: contains, starts_with, ends_with, matches
/// - Logical: and, or, not
///
/// Variables in expressions are resolved via {{variable}} syntax.
#[deprecated(
    since = "0.1.0",
    note = "non-runtime evaluator; workflow conditions use eval_condition_with_falsifiability (see module docs)"
)]
pub fn evaluate(expr: &str, vars: &HashMap<String, String>) -> Result<bool, String> {
    let expr = expr.trim();
    if expr.is_empty() {
        return Err("empty expression".to_string());
    }

    // Resolve {{variable}} references
    let resolved = resolve_variables(expr, vars);

    eval_expression(&resolved, 0)
}

/// Resolve {{variable}} references in an expression.
fn resolve_variables(expr: &str, vars: &HashMap<String, String>) -> String {
    let mut result = expr.to_string();
    let mut start = 0;

    while let Some(open) = result[start..].find("{{") {
        let open_abs = start + open;
        if let Some(close) = result[open_abs + 2..].find("}}") {
            let close_abs = open_abs + 2 + close;
            let key = result[open_abs + 2..close_abs].trim();

            if let Some(val) = vars.get(key) {
                result.replace_range(open_abs..close_abs + 2, val);
                // BUG-20261122-037：start 必须**前进过插入值**（open_abs +
                // val.len()）——替换值不做二次解析（行为被
                // w4a_resolve_variables_value_templates_are_not_rescanned
                // 钉死）。旧注释写「Don't advance start … need resolving」
                // 与代码相反：不前进会让自引用/环引用值（变量来自节点输出
                // = LLM 生成文本，可携带 `{{a}}` 自指或 a↔b 互指）在同一
                // find 循环里反复命中同一 `{{` 无限挂死 gateway；前进语义
                // 即循环终结器，代价是链式引用（a→b）不解析——安全侧取舍。
                start = open_abs + val.len();
            } else {
                start = close_abs + 2;
            }
        } else {
            break;
        }
    }

    result
}

/// Handle top-level expression parsing with logical operator precedence.
fn eval_expression(expr: &str, depth: usize) -> Result<bool, String> {
    // BUG-20261117-062：深度帽（见 MAX_EXPR_DEPTH 文档）。
    if depth > MAX_EXPR_DEPTH {
        return Err(format!(
            "条件表达式嵌套过深（> {MAX_EXPR_DEPTH} 层括号/not）——拒绝求值以防栈溢出"
        ));
    }
    let expr = expr.trim();

    // Handle parenthesized expressions
    if expr.starts_with('(') && find_matching_paren(expr, 0) == expr.len() - 1 {
        return eval_expression(&expr[1..expr.len() - 1], depth + 1);
    }

    // Handle "not" prefix
    if let Some(inner) = expr.strip_prefix("not ") {
        let result = eval_expression(inner, depth + 1)?;
        return Ok(!result);
    }

    // Split by "or" at the top level
    let parts = split_logical(expr, " or ");
    if parts.len() > 1 {
        for part in parts {
            if eval_expression(part, depth + 1)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }

    // Split by "and" at the top level
    let parts = split_logical(expr, " and ");
    if parts.len() > 1 {
        for part in parts {
            if !eval_expression(part, depth + 1)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }

    // Single comparison
    eval_comparison(expr.trim(), depth)
}

/// Split an expression by a logical operator, respecting parentheses.
///
/// 循环全程以 `char_indices` 的**字节偏移**为索引单位（`expr[a..b]` 直接
/// 可用）。：旧实现用 `chars().collect()` 的 char 下标
/// 按字节切片 `expr[current_start..i]`，多字节字符（CJK）在逻辑算子前时
/// 切点落在字符中间——`完成 == 完成 or 失败 == 失败` 即
/// `not a char boundary` panic；另有 mis-split 臂产出裸词 → Err。
/// 与 （find_operator 同族病）同文件，当时漏扫。
fn split_logical<'a>(expr: &'a str, op: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut current_start = 0usize; // 字节偏移
    let mut in_quote = false;
    let chars: Vec<(usize, char)> = expr.char_indices().collect();
    let op_chars: Vec<char> = op.chars().collect();

    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i].1;

        if ch == '"' {
            in_quote = !in_quote;
            i += 1;
            continue;
        }

        if in_quote {
            i += 1;
            continue;
        }

        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        } else if depth == 0 && i + op_chars.len() <= chars.len() {
            let slice: String = chars[i..i + op_chars.len()]
                .iter()
                .map(|(_, c)| *c)
                .collect();
            if slice == op {
                let op_start = chars[i].0;
                let op_end =
                    chars[i + op_chars.len() - 1].0 + chars[i + op_chars.len() - 1].1.len_utf8();
                parts.push(expr[current_start..op_start].trim());
                current_start = op_end;
                i += op_chars.len();
                continue;
            }
        }

        i += 1;
    }

    let remainder = expr[current_start..].trim();
    if !remainder.is_empty() {
        parts.push(remainder);
    }

    parts
}

/// Evaluate a single comparison expression.
fn eval_comparison(expr: &str, depth: usize) -> Result<bool, String> {
    let expr = expr.trim();

    // Handle parenthesized
    if expr.starts_with('(') && find_matching_paren(expr, 0) == expr.len() - 1 {
        return eval_expression(&expr[1..expr.len() - 1], depth + 1);
    }

    // Handle "not" prefix
    if expr.starts_with("not ") {
        return eval_expression(expr, depth + 1);
    }

    // Try operators in order of specificity (longest first)
    let operators: &[(&str, fn(&str, &str) -> Result<bool, String>)] = &[
        ("contains", eval_contains),
        ("starts_with", eval_starts_with),
        ("ends_with", eval_ends_with),
        ("matches", eval_matches),
        (">=", eval_gte),
        ("<=", eval_lte),
        ("!=", eval_neq),
        ("==", eval_eq),
        (">", eval_gt),
        ("<", eval_lt),
    ];

    for (op, eval_fn) in operators {
        if let Some(idx) = find_operator(expr, op) {
            let left = expr[..idx].trim();
            let right = expr[idx + op.len()..].trim();
            return eval_fn(left, right);
        }
    }

    // No operator found. Treat as a boolean value.
    match expr.to_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" | "" => Ok(false),
        _ => {
            // Check if it could be a variable reference
            if expr.contains("{{") {
                Ok(!expr.is_empty())
            } else {
                Err(format!("cannot evaluate expression {:?} as boolean", expr))
            }
        }
    }
}

/// Find the index of an operator in an expression, respecting quoted strings
/// and parentheses.
///
/// 返回值是**字节下标**（调用方 `eval_comparison` 直接按字节切片）。
/// 修复两形态越界：
/// - 空 expr / 短于算子的 expr 无处可匹配——旧循环上界
///   `saturating_sub + 1` 恒 ≥1，空 expr 直接 `chars[0]` 索引越界 panic
///   （`a == 1 or or b == 2` 的空串 part 即触发）；
/// - 旧实现返回 char 下标而被调用方按字节下标切片，多字节字符在算子前时
///   切点落在字符中间（not a char boundary panic / 错误拆分）——现以
///   `char_indices` 的字节偏移作返回值，ASCII 形态字节=char 下标不变。
fn find_operator(expr: &str, op: &str) -> Option<usize> {
    let mut depth = 0;
    let mut in_quote = false;
    let chars: Vec<(usize, char)> = expr.char_indices().collect();
    let op_chars: Vec<char> = op.chars().collect();
    if op_chars.len() > chars.len() {
        return None;
    }

    for (ci, (bi, ch)) in chars.iter().enumerate() {
        let ch = *ch;
        if ch == '"' {
            in_quote = !in_quote;
            continue;
        }
        if in_quote {
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        } else if depth == 0 && ci + op_chars.len() <= chars.len() {
            let slice: String = chars[ci..ci + op_chars.len()]
                .iter()
                .map(|(_, c)| *c)
                .collect();
            if slice == op {
                // For symbolic operators, return immediately
                if is_symbolic_operator(op) {
                    return Some(*bi);
                }
                // For word operators, check word boundaries
                if ci > 0 && !chars[ci - 1].1.is_whitespace() {
                    continue;
                }
                if ci + op_chars.len() < chars.len()
                    && !chars[ci + op_chars.len()].1.is_whitespace()
                {
                    continue;
                }
                return Some(*bi);
            }
        }
    }

    None
}

fn is_symbolic_operator(op: &str) -> bool {
    matches!(op, "==" | "!=" | ">=" | "<=" | ">" | "<")
}

// ---------------------------------------------------------------------------
// Operator evaluation functions
// ---------------------------------------------------------------------------

fn eval_eq(left: &str, right: &str) -> Result<bool, String> {
    Ok(left == right)
}

fn eval_neq(left: &str, right: &str) -> Result<bool, String> {
    Ok(left != right)
}

fn eval_gt(left: &str, right: &str) -> Result<bool, String> {
    let lf = left.parse::<f64>();
    let rf = right.parse::<f64>();
    if let (Ok(l), Ok(r)) = (lf, rf) {
        Ok(l > r)
    } else {
        Ok(left > right)
    }
}

fn eval_lt(left: &str, right: &str) -> Result<bool, String> {
    let lf = left.parse::<f64>();
    let rf = right.parse::<f64>();
    if let (Ok(l), Ok(r)) = (lf, rf) {
        Ok(l < r)
    } else {
        Ok(left < right)
    }
}

fn eval_gte(left: &str, right: &str) -> Result<bool, String> {
    let lf = left.parse::<f64>();
    let rf = right.parse::<f64>();
    if let (Ok(l), Ok(r)) = (lf, rf) {
        Ok(l >= r)
    } else {
        Ok(left >= right)
    }
}

fn eval_lte(left: &str, right: &str) -> Result<bool, String> {
    let lf = left.parse::<f64>();
    let rf = right.parse::<f64>();
    if let (Ok(l), Ok(r)) = (lf, rf) {
        Ok(l <= r)
    } else {
        Ok(left <= right)
    }
}

fn eval_contains(left: &str, right: &str) -> Result<bool, String> {
    Ok(left.contains(right))
}

fn eval_starts_with(left: &str, right: &str) -> Result<bool, String> {
    Ok(left.starts_with(right))
}

fn eval_ends_with(left: &str, right: &str) -> Result<bool, String> {
    Ok(left.ends_with(right))
}

fn eval_matches(left: &str, right: &str) -> Result<bool, String> {
    regex::Regex::new(right)
        .map(|re| re.is_match(left))
        .map_err(|e| format!("invalid regex {:?}: {}", right, e))
}

/// Find the closing paren that matches the opening paren at position start.
/// 返回值是**字节偏移**（调用方与 `expr.len() - 1` 字节长度直接比较，
/// 命中位自身是 ')' 的起始字节，边界保证）。：旧实现
/// `chars().enumerate()` 返回 char 下标，含多字节字符的括号表达式与
/// 字节长度永不相等 → 括号解包永不生效（`(完成 == 完成)` 静默错判）。
/// 与 （find_operator 同族病）同文件，当时漏扫。
fn find_matching_paren(expr: &str, start: usize) -> usize {
    let mut depth = 0;
    for (i, ch) in expr[start..].char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth == 0 {
                return start + i;
            }
        }
    }
    usize::MAX // no matching paren
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
