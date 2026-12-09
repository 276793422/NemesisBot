//! yaml_depth 单测：度量件与深度闸（BUG-20261110-044）。

use super::*;

#[test]
fn depth_counts_flow_brackets() {
    assert_eq!(yaml_nesting_depth("[[[[]]]]"), 4);
    assert_eq!(yaml_nesting_depth("{a: [b, {c: 1}]}"), 3);
    assert_eq!(yaml_nesting_depth("plain: text"), 0);
}

#[test]
fn depth_counts_block_indent() {
    // 缩进宽度 / 2 计深：最深行 8 空格 → 深度 4。
    let fm = "root:\n  a:\n    b:\n      c:\n        d:\n";
    assert_eq!(yaml_nesting_depth(fm), 4);
}

#[test]
fn depth_counts_flow_brackets_after_same_line_phantom_apostrophe() {
    // 同行幻影引号变体：plain scalar 撇号（it's）在**同一行**内开启幻影
    // 引号后，本行后续 flow 括号全被当字符串字面量跳过——跨行已被
    // BUG-20261110-044 逐行重置堵住，同行仍漏。YAML 语义上 `it's ` 是
    // 合法 plain scalar（撇号在流上下文中部合法），随后 `[` 真实开启
    // 嵌套 flow，serde_yaml 递归下降真实可达——估计器报低深度 = 守卫
    // 绕过（失败方向=下界失守，违反「宁可多计不可漏计」契约）。
    let fm = format!("desc: it's {}", "[".repeat(100));
    assert!(
        yaml_nesting_depth(&fm) >= 100,
        "同行撇号幻影引号后的 flow 括号必须计深，实报 {}",
        yaml_nesting_depth(&fm)
    );
}

#[test]
fn check_gate_catches_same_line_phantom_bomb() {
    // 端到端攻击形态（同行变体）：flow map 内 plain scalar 撇号 + 深度
    // 超限 flow 炸弹 → 闸必须拒。
    let fm = format!("a: {{x: don't {}", "[".repeat(YAML_MAX_NESTING_DEPTH + 1));
    assert!(
        check_yaml_nesting_depth(&fm).is_err(),
        "同行幻影引号藏炸弹必须被闸拒绝"
    );
}

#[test]
fn depth_counts_brackets_even_inside_quotes_conservative() {
    // BUG-20261206-096 契约翻转（原钉死「闭合引号内不计=0」是漏计臂的
    // 根源）：词法无法区分真引号与 plain scalar 撇号（BUG-20261110-044
    // 同行变体绕过），引号猜测一旦介入「宁可多计不可漏计」必然失守——
    // 括号无条件计入。引号内不配对括号被多计 = 保守方向可接受；配对
    // 括号 net 归零不受影响（下一断言）。
    let fm = format!("description: \"{}\"", "[".repeat(100));
    assert_eq!(yaml_nesting_depth(&fm), 100);
    // 配对括号按瞬时峰值计（max 非 net）：单层 `[1]` 报 1 = 准确非误伤；
    // 误多计只发生在引号内深层嵌套内容（65+ 层才会误拒，保守方向）。
    assert_eq!(yaml_nesting_depth("desc: \"see [1] and {a}\""), 1);
    assert_eq!(yaml_nesting_depth("desc: \"plain text only\""), 0);
}

#[test]
fn depth_counts_flow_after_plain_scalar_apostrophe_line() {
    // BUG-20261110-044 回归锁（度量件直测）：plain scalar 内的撇号曾把
    // 幻影单引号跨行永久开启，下一行 flow 括号全被跳过计深（报 0）→
    // 守卫被绕过 → serde_yaml 栈溢出 abort。修复后必须计入。
    let fm = format!("desc: it's\ntests: {}", "[".repeat(100));
    assert!(
        yaml_nesting_depth(&fm) >= 100,
        "plain scalar 撇号后的下一行 flow 括号必须计深"
    );
}

#[test]
fn depth_multiline_quoted_content_counts_as_outer() {
    // 逐行重置的保守方向：跨行引号标量的内容行按外层计深（只会多计，
    // 上界估计器语义；真实深度 0 也报 ≥4 可接受——绝不漏计真实结构）。
    let fm = "desc: \"line1\n[[[[";
    assert!(yaml_nesting_depth(fm) >= 4);
}

#[test]
fn check_gate_rejects_over_max_and_allows_normal() {
    let bomb = "[".repeat(YAML_MAX_NESTING_DEPTH + 1);
    let err = check_yaml_nesting_depth(&bomb).unwrap_err();
    assert!(err.contains("nesting depth"), "{err}");
    check_yaml_nesting_depth("name: d\ntests:\n  - name: t\n").unwrap();
}

#[test]
fn check_gate_catches_bomb_hidden_behind_apostrophe() {
    // 端到端攻击形态：撇号行 + 深度超限 flow 炸弹 → 闸必须拒。
    let fm = format!(
        "desc: it's\ntests: {}",
        "[".repeat(YAML_MAX_NESTING_DEPTH + 1)
    );
    assert!(check_yaml_nesting_depth(&fm).is_err());
}
