//! YAML 嵌套深度词法估计（BUG-20261110-044 单一真相源）。
//!
//! serde_yaml 0.9 反序列化器按嵌套深度递归下降，深嵌套 flow 集合
//! （`[[[[…]]]]`）或块式缩进炸弹会栈溢出，而栈溢出是 abort 不可捕获
//! （gateway 进程级 DoS）。不可信 YAML（远端安装的 SKILL.md frontmatter、
//! 模型生成的工作流草稿等）喂给 serde_yaml 之前必须过词法上界闸。
//!
//! 度量件语义（上界估计器，不求精确）：flow 集合按括号字符计；块式嵌套
//! 按缩进宽度计（2 字符一级，tab 按单字符保守计入）。取二者最大值。
//!
//! **引号不参与判定**（BUG-20261206-096）：引号状态机曾跳过「引号内」
//! 括号——但词法层面无法区分真引号字符串与 plain scalar 里的撇号
//! （`it's`/`don't`，真实 SKILL.md 描述里常见），猜错的失败方向是漏计：
//! BUG-20261110-044（幻影引号跨行存活吞掉后续行）修复为逐行重置后，
//! **同行**变体仍在（`desc: it's [[[[…` 整行 0 深放行，实测红证）——
//! YAML 语义上 `it's ` 是合法 plain scalar，随后 `[` 真实开启嵌套 flow，
//! serde_yaml 递归真实可达。引号猜测一旦介入，「宁可多计不可漏计」契约
//! 就必然存在漏计臂——唯一满足契约的实现 = 括号无条件计入（真上界）。
//! 代价：闭合引号串内**不配对**的括号会被多计（如引号内深 JSON 示例），
//! 超闸误拒是保守方向，可接受；配对括号 net 归零不受影响。

/// 嵌套深度上限（64）：真实 schema 深度 ≤ 10，64 已是荒谬余量
/// （与 pipeline.rs 的 serde_json 128 层递归闸同族语义）。
pub const YAML_MAX_NESTING_DEPTH: usize = 64;

/// 词法估计 YAML 文本的嵌套深度上界。
pub fn yaml_nesting_depth(s: &str) -> usize {
    let mut flow_cur = 0usize;
    let mut flow_max = 0usize;
    let mut indent_max = 0usize;
    for line in s.lines() {
        let indent = line.len() - line.trim_start().len();
        indent_max = indent_max.max(indent);
        for ch in line.chars() {
            match ch {
                '[' | '{' => {
                    flow_cur += 1;
                    flow_max = flow_max.max(flow_cur);
                }
                ']' | '}' => flow_cur = flow_cur.saturating_sub(1),
                _ => {}
            }
        }
    }
    flow_max.max(indent_max / 2)
}

/// 深度闸便捷判定：超 [`YAML_MAX_NESTING_DEPTH`] 返回 Err（诚实拒绝，
/// 喂 serde_yaml 之前调用）。
pub fn check_yaml_nesting_depth(s: &str) -> Result<(), String> {
    let depth = yaml_nesting_depth(s);
    if depth > YAML_MAX_NESTING_DEPTH {
        return Err(format!(
            "nesting depth {depth} > max {YAML_MAX_NESTING_DEPTH} (untrusted-content stack overflow guard)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
