//! optimize 算子单测：四算子 + 预算 + 无变化 + 确定性。

use super::*;

const BODY: &str =
    "任务开头说明。\n\n## 步骤\n\n第一步做事。\n\n## 注意\n\n- 不要越权\n\n## 输出\n\n输出结果。\n";

#[test]
fn reorder_moves_constraints_first() {
    let c = apply(
        Operator::ReorderConstraints,
        BODY,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    let cons_pos = c.content.find("## 注意").unwrap();
    let steps_pos = c.content.find("## 步骤").unwrap();
    assert!(cons_pos < steps_pos);
    assert!(c.content.contains("不要越权"));
}

#[test]
fn reorder_keeps_intro_before_constraint_section() {
    // 引导文本必须在「## 约束」段之前——插到约束段之后且无标题分隔会被
    // 渲染并进该节（文档结构损坏，二轮复查根修回归锁）。
    let c = apply(
        Operator::ReorderConstraints,
        BODY,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    let intro_pos = c.content.find("任务开头说明").unwrap();
    let cons_pos = c.content.find("## 注意").unwrap();
    assert!(
        intro_pos < cons_pos,
        "引导文本必须先于约束段：{}",
        c.content
    );
    // 引导文本与约束标题之间保持段落分隔（空行），不被并进节正文。
    let between = &c.content[intro_pos..cons_pos];
    assert!(between.contains("\n\n"), "intro 与约束标题间应有空行");
}

#[test]
fn reorder_without_constraints_is_err() {
    let body = "## 步骤\n\n做事。\n";
    assert!(
        apply(
            Operator::ReorderConstraints,
            body,
            None,
            OPTIMIZE_BUDGET_TOKENS
        )
        .is_err()
    );
}

#[test]
fn add_example_appends_section() {
    let c = apply(
        Operator::AddExample,
        BODY,
        Some("输入：重构登录 → 输出：方案"),
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(c.content.contains("## 示例"));
    assert!(c.content.contains("重构登录"));
}

#[test]
fn add_example_requires_param() {
    assert!(apply(Operator::AddExample, BODY, None, OPTIMIZE_BUDGET_TOKENS).is_err());
}

#[test]
fn clarify_collects_inline_constraints() {
    let body = "说明。\n- 不要直接改生产库\n- 必须先跑测试\n\n## 输出\n\n结果。\n";
    let c = apply(
        Operator::ClarifyConstraints,
        body,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(c.content.contains("## 约束"));
    assert!(c.content.contains("不要直接改生产库"));
    assert!(c.content.contains("必须先跑测试"));
    assert_eq!(c.summary, "收拢 2 条散点约束为显式段");
}

#[test]
fn clarify_without_markers_is_err() {
    assert!(
        apply(
            Operator::ClarifyConstraints,
            "## 输出\n\n结果。\n",
            None,
            OPTIMIZE_BUDGET_TOKENS
        )
        .is_err()
    );
}

#[test]
fn inject_failure_case_appends() {
    let c = apply(
        Operator::InjectFailureCase,
        BODY,
        Some("曾直接删库导致数据丢失"),
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(c.content.contains("## 已知失败案例"));
    assert!(c.content.contains("删库"));
}

#[test]
fn budget_overflow_is_err() {
    // 量纲（BUG-20261229-008）：预算闸按共享估算器（ASCII 4 chars/token）
    // ——超预算夹具 = 4N+1 字符（旧 ×2 形态的 2N+1 在真估算下 1001 tokens
    // < 2000 预算，会假通过）。
    let big = "x".repeat(OPTIMIZE_BUDGET_TOKENS as usize * 4 + 1);
    let r = apply(
        Operator::AddExample,
        &big,
        Some("示例"),
        OPTIMIZE_BUDGET_TOKENS,
    );
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("exceeds budget"));
}

#[test]
fn cjk_budget_uses_one_token_per_char() {
    // 量纲回归锁（BUG-20261229-008）：常见 CJK 1.0 token/字——2100 字中文
    // 超过 2000 token 预算必须拒绝（旧 ×2 形态按 0.5 token/字折算，4000 字
    // 才拦，中文候选预算松 2 倍放行）。
    let big = "中".repeat(2100);
    let r = apply(
        Operator::AddExample,
        &big,
        Some("例"),
        OPTIMIZE_BUDGET_TOKENS,
    );
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("exceeds budget"));
}

#[test]
fn ascii_content_within_token_budget_is_accepted() {
    // 量纲回归锁（BUG-20261229-008）反方向：6000 ASCII 字符真估算
    // ~1500 tokens < 2000 预算必须放行（旧 ×2 形态按 4000 字符线误拒
    // ——ASCII 候选收紧 2 倍假拒绝）。
    let big = "a".repeat(6000);
    let c = apply(
        Operator::AddExample,
        &big,
        Some("示例"),
        OPTIMIZE_BUDGET_TOKENS,
    )
    .expect("6000 ASCII chars ≈ 1500 tokens 应在 2000 预算内");
    assert!(c.content.contains("## 示例"));
}

#[test]
fn custom_budget_is_respected() {
    // config 可调预算生效：小预算拦正常长度候选。
    let r = apply(Operator::AddExample, BODY, Some("示例"), 8);
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("exceeds budget"));
}

#[test]
fn zero_budget_disables_gate() {
    // 0=关（BUG-20261117-051）：预算哨兵与 board.budget.* /
    // max_tool_iterations 家族同惯例——0 关闭预算闸，不是「预算为零全
    // 拒绝」（旧形态配置 0 会把 apply 整体砖死，一切非空候选恒 Err
    // 「exceeds budget 0」，forge optimize 特性不可用）。
    let c =
        apply(Operator::AddExample, BODY, Some("示例"), 0).expect("budget_tokens=0 必须关闭预算闸");
    assert!(c.content.contains("## 示例"));
}

#[test]
fn single_section_reorder_is_err() {
    let body = "## 示例\n\n已有示例。\n";
    assert!(
        apply(
            Operator::ReorderConstraints,
            body,
            None,
            OPTIMIZE_BUDGET_TOKENS
        )
        .is_err()
    );
}

#[test]
fn deterministic_output() {
    let a = apply(
        Operator::ReorderConstraints,
        BODY,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    let b = apply(
        Operator::ReorderConstraints,
        BODY,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert_eq!(a.content, b.content);
}

#[test]
fn frontmatter_preserved() {
    let content =
        "---\nname: demo\ndescription: d\n---\n## 步骤\n\n做事。\n\n## 注意\n\n- 不要越权\n";
    let c = apply(
        Operator::ReorderConstraints,
        content,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(c.content.starts_with("---\nname: demo"));
    assert!(c.content.contains("description: d"));
}

#[test]
fn frontmatter_preserved_with_crlf() {
    // Windows 编辑器 CRLF 形态：frontmatter 识别失败 = 候选丢元数据
    // （数据丢失，二轮复查根修回归锁）。
    let content = "---\r\nname: demo\r\ndescription: d\r\n---\r\n## 步骤\r\n\r\n做事。\r\n\r\n## 注意\r\n\r\n- 不要越权\r\n";
    let c = apply(
        Operator::ReorderConstraints,
        content,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(c.content.starts_with("---\nname: demo"), "{}", c.content);
    assert!(c.content.contains("description: d"), "{}", c.content);
    assert!(c.content.contains("## 注意"), "{}", c.content);
}

#[test]
fn no_frontmatter_no_leading_blank() {
    // 无 frontmatter 的候选不得带前导空行——fm 为空串时旧实现
    // format!("{fm}\n…") 注入 "\n"，人工应用后逐轮累积（根修回归锁）。
    let body = "## 步骤\n\n做事。\n\n## 注意\n\n- 不要越权\n";
    let c = apply(
        Operator::ReorderConstraints,
        body,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(
        !c.content.starts_with('\n'),
        "候选头部不得有空行: {:?}",
        c.content
    );
    assert!(c.content.starts_with("## "));
}

#[test]
fn empty_frontmatter_no_leading_blank() {
    // 空 fence（\n）按无 frontmatter 处理（C- 语义，fence 行作为
    // 引导文本原样保留在头部）——候选同样不得带前导空行。
    let content = "---\n---\n## 步骤\n\n做事。\n\n## 注意\n\n- 不要越权\n";
    let c = apply(
        Operator::ReorderConstraints,
        content,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(
        !c.content.starts_with('\n'),
        "候选头部不得有空行: {:?}",
        c.content
    );
    assert!(c.content.starts_with("---"), "{}", c.content);
}

#[test]
fn clarify_skips_code_block_marker_lines() {
    // 代码块内的「必须」是代码/注释内容不是 skill 约束——抽走会挖洞
    // 代码块并产出语境错乱的假约束。仅代码块内有标记行 = 诚实拒绝。
    // （样本用非 `#` 前缀代码行——`#` 注释撞既有 starts_with('#') 排除，
    // 打不中缺陷路径。）
    let body = "说明。\n\n```text\n输出前必须先校验参数\nrun.sh\n```\n\n## 输出\n\n结果。\n";
    let r = apply(
        Operator::ClarifyConstraints,
        body,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    );
    assert!(
        r.is_err(),
        "代码块内标记行不得被收拢: {:?}",
        r.map(|c| c.content)
    );
}

#[test]
fn clarify_keeps_code_block_intact_with_mixed_markers() {
    // 正文真实约束 + 代码块标记行并存：只收正文行，代码块原样保留。
    let body =
        "说明。\n- 不要越权\n\n```text\n输出前必须先校验参数\nrun.sh\n```\n\n## 输出\n\n结果。\n";
    let c = apply(
        Operator::ClarifyConstraints,
        body,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert_eq!(c.summary, "收拢 1 条散点约束为显式段", "{}", c.content);
    assert!(
        c.content.contains("输出前必须先校验参数"),
        "代码块行不得被抽走: {}",
        c.content
    );
    assert!(c.content.contains("run.sh"));
}

#[test]
fn clarify_does_not_remove_identical_line_inside_code_block() {
    // 代码块内存在与正文约束**字节相同**的行：移除相按值相等过滤会把
    // fence 内同文行一并挖走（拾取相 fence 感知、移除相不感知 = 不对称），
    // 产出代码块挖洞的损坏候选——违反本算子注释宣示的「代码块内行不参与」
    // 不变量。修复语义：按行序号移除，只动拾取时确认过的 fence 外行。
    let body = "说明。\n\n避免使用根权限执行\n\n```text\n避免使用根权限执行\n后续步骤\n```\n\n## 输出\n\n结果。\n";
    let c = apply(
        Operator::ClarifyConstraints,
        body,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(
        c.content
            .contains("```text\n避免使用根权限执行\n后续步骤\n```"),
        "代码块内同文行不得被挖走: {}",
        c.content
    );
    // 正文约束照常收拢（拾取语义不变）。
    assert!(c.content.contains("## 约束"), "{}", c.content);
    assert_eq!(c.summary, "收拢 1 条散点约束为显式段");
}

#[test]
fn reorder_does_not_anchor_on_code_block_pseudo_heading() {
    // 代码块内的 `## 注意` 是示例文本——当约束锚点会把代码块中部拆散
    // 前置。fence 感知下无真实约束段 = 诚实拒绝。
    let body = "intro\n\n## 步骤\n\n示例：\n\n```markdown\n## 注意\n示例文本\n```\n\n后续说明。\n";
    let r = apply(
        Operator::ReorderConstraints,
        body,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    );
    assert!(
        r.is_err(),
        "代码块内伪标题不得当约束锚: {:?}",
        r.map(|c| c.content)
    );
}

#[test]
fn reorder_preserves_intro_with_code_block() {
    // intro 段含代码块（内有 `## ` 行）：代码块属于 intro 整体保留在最前，
    // 不得在伪标题处截断丢失后半（数据丢失面）。附真实其他节使重排合法。
    // （无其他节时 fence 感知下约束是唯一节 = 诚实 Err「nothing to
    // reorder」——旧码靠伪节才能「成功」重排出损坏文档。）
    let body = "说明。\n\n```text\n## 标题示例\n正文示例\n```\n\n## 注意\n\n- 不要越权\n\n## 输出\n\n结果。\n";
    let c = apply(
        Operator::ReorderConstraints,
        body,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    )
    .unwrap();
    assert!(
        c.content.contains("```text\n## 标题示例\n正文示例\n```"),
        "intro 代码块必须完整保留: {}",
        c.content
    );
    let intro_pos = c.content.find("```text").unwrap();
    let cons_pos = c.content.find("## 注意").unwrap();
    assert!(intro_pos < cons_pos);
}

#[test]
fn reorder_single_real_section_is_err_even_with_code_block() {
    // fence 感知后约束是唯一真实节（代码块伪节不算 others）= 诚实拒绝，
    // 不再借伪节产出损坏排序。
    let body = "说明。\n\n```text\n## 标题示例\n正文示例\n```\n\n## 注意\n\n- 不要越权\n";
    let r = apply(
        Operator::ReorderConstraints,
        body,
        None,
        OPTIMIZE_BUDGET_TOKENS,
    );
    assert!(
        r.unwrap_err().contains("nothing to reorder"),
        "唯一真实节应诚实拒绝重排"
    );
}

#[test]
fn operator_parse_roundtrip() {
    for op in [
        Operator::ReorderConstraints,
        Operator::AddExample,
        Operator::ClarifyConstraints,
        Operator::InjectFailureCase,
    ] {
        assert_eq!(Operator::parse(op.as_str()), Some(op));
    }
    assert!(Operator::parse("nope").is_none());
}
