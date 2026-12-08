//! 返工契约与测试结论 marker（技术总监机制计划批 1）。
//!
//! 数据流铁律：LLM 只产出结构化数据（marker 行），bot 负责解析、持久化、
//! 对齐与流转——不依赖 LLM 做数据对齐。本模块是 marker 的**单一真相源**：
//! B 端职能提示词下发（[`render_rework_assessment_contract`] /
//! [`render_test_verdict_contract`]）与 A 端评审解析（[`parse_rework_assessment`]
//! / [`parse_test_verdict`]）同源消费，漂移测试钉死值域。
//!
//! marker 形态沿用 `<CHALLENGE>` 先例：trim 后整行精确匹配，解析宽容空白
//! 不宽容值域（值未知 = Malformed，不静默滑过）。
//!
//! **结论主语语义模型**（BUG 2026-12-08 单一真相源，[`is_review_ticket`] /
//! [`test_verdict_downgrade_reason`]）：`<TEST_VERDICT>` 契约的定义是
//! 「对**被测对象**下的整体结论」——被测对象是谁由单据自己声明，不由记号
//! 猜测。**评审单**（`test-` 职能 + `[REVIEW]` 声明行）的结论对象 = 被评审
//! 文档，「文档不可用/不可测」是评审的正常产出而非本单交付失败；**测试单**
//! （其余 test-\* 单，缺标记 = fail-safe）的结论对象 = 被测实现，FAIL =
//! 被测实现未达标（质量闸语义）。

/// 评估段三值（返工交付契约的必答结构）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReworkAssessment {
    /// 能完成：按差距修改后重新验收。
    Feasible,
    /// 开发问题：工具/环境/能力/方法受阻（明细在交付正文）——路由换方法
    /// 重派或换人。
    DevBlocked,
    /// 设计问题：按当前设计无法达成（明细在交付正文）——路由协商。
    DesignFlawed,
}

impl ReworkAssessment {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReworkAssessment::Feasible => "feasible",
            ReworkAssessment::DevBlocked => "dev_blocked",
            ReworkAssessment::DesignFlawed => "design_flawed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "feasible" => Some(ReworkAssessment::Feasible),
            "dev_blocked" => Some(ReworkAssessment::DevBlocked),
            "design_flawed" => Some(ReworkAssessment::DesignFlawed),
            _ => None,
        }
    }
}

/// 评估段解析三态。
#[derive(Debug, Clone, PartialEq)]
pub enum ReworkIntake {
    /// 交付文本无评估段（首派正常；返工轮 = 交付不完整差距）。
    Absent,
    /// 解析成功。
    Present(ReworkAssessment),
    /// 有标记行但值非法（worker 输出错值——显式差距，不猜）。
    Malformed(String),
}

/// `<REWORK_ASSESSMENT>` 单行解析：`<REWORK_ASSESSMENT>feasible</REWORK_ASSESSMENT>`。
/// 定位 = trim 后整行精确匹配（与 `<CHALLENGE>` 同形态——行首标记，正文
/// 嵌写不误伤）。
pub fn parse_rework_assessment(delivery_text: &str) -> ReworkIntake {
    const OPEN: &str = "<REWORK_ASSESSMENT>";
    const CLOSE: &str = "</REWORK_ASSESSMENT>";
    for line in delivery_text.lines() {
        let t = line.trim();
        if !(t.starts_with(OPEN) && t.ends_with(CLOSE)) {
            continue;
        }
        let inner = t
            .strip_prefix(OPEN)
            .and_then(|s| s.strip_suffix(CLOSE))
            .unwrap_or("");
        return match ReworkAssessment::parse(inner) {
            Some(a) => ReworkIntake::Present(a),
            None => ReworkIntake::Malformed(format!(
                "评估段值域非法：{inner:?}（合法值 feasible | dev_blocked | design_flawed）"
            )),
        };
    }
    ReworkIntake::Absent
}

/// 测试结论解析三态（值域 PASS|FAIL）。
#[derive(Debug, Clone, PartialEq)]
pub enum TestVerdictIntake {
    Absent,
    Present(ParsedTestVerdict),
    Malformed(String),
}

/// 测试结论二值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestVerdict {
    Pass,
    Fail,
}

impl TestVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            TestVerdict::Pass => "PASS",
            TestVerdict::Fail => "FAIL",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "PASS" => Some(TestVerdict::Pass),
            "FAIL" => Some(TestVerdict::Fail),
            _ => None,
        }
    }
}

/// 测试结论解析：verdict 行 + FAIL 时的未通过 AC 清单行（可选）。
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedTestVerdict {
    pub verdict: TestVerdict,
    /// `<TEST_FAILED_AC>` 行的逗号分隔编号（FAIL 时约定附；缺席 = 空表）。
    pub failed_acs: Vec<String>,
}

/// `<TEST_VERDICT>PASS|FAIL</TEST_VERDICT>` + 可选 `<TEST_FAILED_AC>` 单行解析。
pub fn parse_test_verdict(delivery_text: &str) -> TestVerdictIntake {
    const OPEN: &str = "<TEST_VERDICT>";
    const CLOSE: &str = "</TEST_VERDICT>";
    const AC_OPEN: &str = "<TEST_FAILED_AC>";
    const AC_CLOSE: &str = "</TEST_FAILED_AC>";
    let mut verdict: Option<TestVerdict> = None;
    let mut failed_acs: Vec<String> = Vec::new();
    for line in delivery_text.lines() {
        let t = line.trim();
        if t.starts_with(OPEN) && t.ends_with(CLOSE) {
            let inner = t
                .strip_prefix(OPEN)
                .and_then(|s| s.strip_suffix(CLOSE))
                .unwrap_or("");
            match TestVerdict::parse(inner) {
                Some(v) => verdict = Some(v),
                None => {
                    return TestVerdictIntake::Malformed(format!(
                        "测试结论值域非法：{inner:?}（合法值 PASS | FAIL）"
                    ));
                }
            }
        } else if t.starts_with(AC_OPEN) && t.ends_with(AC_CLOSE) {
            let inner = t
                .strip_prefix(AC_OPEN)
                .and_then(|s| s.strip_suffix(AC_CLOSE))
                .unwrap_or("");
            failed_acs.extend(
                inner
                    .split([',', '，', ';', ' '])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            );
        }
    }
    match verdict {
        Some(v) => TestVerdictIntake::Present(ParsedTestVerdict {
            verdict: v,
            failed_acs,
        }),
        None => TestVerdictIntake::Absent,
    }
}

/// 返工评估段契约渲染（B 端派发提示词段；返工轮由 bot 组装器附加）。
pub fn render_rework_assessment_contract(attempt: u32) -> String {
    format!(
        "\n## 返工评估（第 {attempt} 次派发必答）\n\
这是返工，不是从 0 重做：先阅读「上轮验收意见」与证据，判断按当前任务定义你能否完成。\n\
交付文本中必须包含**单独一行**评估结论（三选一，格式严格）：\n\
`<REWORK_ASSESSMENT>feasible</REWORK_ASSESSMENT>` —— 能完成：按差距修改后重新交付验收；\n\
`<REWORK_ASSESSMENT>dev_blocked</REWORK_ASSESSMENT>` —— 开发侧受阻（工具/环境/能力/方法）：在正文中写明卡在哪一点、换方法或换人是否可解；\n\
`<REWORK_ASSESSMENT>design_flawed</REWORK_ASSESSMENT>` —— 按当前任务定义/设计无法达成：在正文中写明哪一点不可行 + 客观依据（复现输出/技术论证）。此判定会进入与架构师的协商，务必给出可核验的依据，不要用「感觉做不到」搪塞。\n\
缺此行 = 交付不完整，验收按差距处理。\n"
    )
}

/// 测试结论契约渲染（B 端 test-whitebox/test-blackbox 职能提示词段）。
pub fn render_test_verdict_contract() -> String {
    "\n## 测试结论（必答）\n\
交付文本中必须包含**单独一行**整体结论（二选一，格式严格）：\n\
`<TEST_VERDICT>PASS</TEST_VERDICT>` —— 被测对象通过全部必做验收场景；\n\
`<TEST_VERDICT>FAIL</TEST_VERDICT>` —— 存在未通过的必做场景：另加一行未通过项清单（逗号分隔编号），如 `<TEST_FAILED_AC>AC-01,AC-20</TEST_FAILED_AC>`，并在正文逐项说明证据缺口。\n\
结论必须如实：报告是证据载体，被测对象是否达标由结论行表达，二者缺一不可。\n\
缺此行 = 交付不完整，验收按差距处理。\n".to_string()
}

/// 返工证据段渲染（批 1 返工契约）：锚点客观检查结果全量随单下发——
/// worker 同看到结果与证据（数据流铁律：证据是 bot 持有的客观数据，
/// bot 组装下发，不指望 LLM 转述）。无锚点单返回空串（prompt 字节不
/// 添空段）。
pub fn render_rework_evidence_section(results: &[crate::anchor::AnchorResult]) -> String {
    use crate::anchor::{render_anchor_failures, render_anchor_summary};
    if results.is_empty() {
        return String::new();
    }
    let mut s = format!(
        "\n## 客观检查证据（上轮系统实核结果，{} 项）\n{}\n",
        results.len(),
        render_anchor_summary(results)
    );
    let failures = render_anchor_failures(results);
    if !failures.trim().is_empty() {
        s.push_str("\n### 未通过项明细\n");
        s.push_str(&failures);
    }
    s
}

// ---------------------------------------------------------------------------
// 评审单声明与结论主语判定（BUG 2026-12-08）：分类、降级判定与扫描跳过
// 全部走本段函数——四处消费（派发契约注入 / 评审降级 / 项目收口扫描 /
// planner 校验）同源，不许任何消费点自己复判。
// ---------------------------------------------------------------------------

/// 评审单声明行前缀：验收标准中以此开头的行声明「本单结论对象 = 被评审
/// 文档」，行其余部分为被评审文档的工作区相对路径（如
/// `[REVIEW] code/docs/prd.md`）。与 `[TOUCH]`/`[READ]` 同族指令行。
pub const REVIEW_DIRECTIVE: &str = "[REVIEW]";

/// 提取验收标准中的 `[REVIEW]` 目标路径：首个 trim 后以 [`REVIEW_DIRECTIVE`]
/// 开头的行，剥前缀后的路径 trim 形态。无声明行 = `None`；声明了但没写
/// 路径 = `Some("")`（校验臂回灌，分类不猜）。
pub fn parse_review_target(acceptance_criteria: &str) -> Option<String> {
    for line in acceptance_criteria.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(REVIEW_DIRECTIVE) {
            return Some(rest.trim().to_string());
        }
    }
    None
}

/// 评审单判定（单一真相源）：`test-` 职能 **且** 验收标准含 `[REVIEW]`
/// 声明行。缺任一 = 测试单（fail-safe：planner 忘写标记按测试单处理，
/// 收口数据面不漏）。
pub fn is_review_ticket(
    required_profession: Option<&str>,
    acceptance_criteria: Option<&str>,
) -> bool {
    let Some(prof) = required_profession.map(str::trim) else {
        return false;
    };
    if !prof.starts_with("test-") {
        return false;
    }
    acceptance_criteria.is_some_and(|ac| parse_review_target(ac).is_some())
}

/// 测试结论客观降级判定（单一真相源，评审端降级块消费）：返回
/// `Some(reason)` = bot 用客观数据把评审 PASS 覆盖为 FAIL；`None` = 不
/// 降级（按评审 verdict 走）。判定顺序：
/// 1. 评审本身判 FAIL → 不降级（评审已否，无需再覆盖）；
/// 2. 评审单 → 不降级（结论对象 = 被评审文档，FAIL 是评审的正常产出，
///    不是本单交付失败——BUG 2026-12-08 前无主语判定，评审单被确定性
///    死锁熔断：NB-6 实录）；
/// 3. 测试单 + 结论 FAIL → 降级（测试单验收「报告合格」不等于被测对象
///    达标——评审判据错位 = 绿灯悖论根因）；
/// 4. 其余（无结论 / 结论值坏 / 结论 PASS）→ 不降级。
pub fn test_verdict_downgrade_reason(
    review_verdict_pass: bool,
    review_ticket: bool,
    intake: &TestVerdictIntake,
) -> Option<String> {
    if !review_verdict_pass || review_ticket {
        return None;
    }
    let TestVerdictIntake::Present(tv) = intake else {
        return None;
    };
    if tv.verdict != TestVerdict::Fail {
        return None;
    }
    Some(format!(
        "测试结论为 FAIL（被测对象未通过必做验收场景）：未通过项 {}——\
         报告合格不等于被测对象达标；修复后重测。",
        if tv.failed_acs.is_empty() {
            "（未列清单——按报告正文逐项处理）".to_string()
        } else {
            tv.failed_acs.join("、")
        }
    ))
}

// ---------------------------------------------------------------------------
// 测试结论扫描器（技术总监机制计划批 5）：bot 数据面消费——资格闸
// （带病收口不可能）与 FAIL 降级共用单点。评论流是真相源，解析器是
// 单点（契约在本模块）；取**最新**含 marker 的评论 = 最新结论
//（复测 PASS 天然覆盖旧 FAIL——矛盾消解由「取最新」语义承担）。
// ---------------------------------------------------------------------------

/// 单单测试结论扫描：该单评论流中最新一条含 `<TEST_VERDICT>` 的评论
/// （worker 交付契约产出）。无 marker = `None`（非测试单/旧单）。
pub fn scan_issue_test_verdict(
    store: &crate::store::BoardStore,
    issue_id: i64,
) -> Option<(String, ParsedTestVerdict)> {
    let comments = store.list_comments(issue_id).ok()?;
    for c in comments.iter().rev() {
        if let TestVerdictIntake::Present(p) = parse_test_verdict(&c.content) {
            return Some((c.author.id.clone(), p));
        }
    }
    None
}

/// 项目实单测试结论汇总（资格闸输入）：`(issue_number, verdict, failed_acs)`。
/// 跳过无测试结论的单（非测试单不挡收口）；跳过评审单（[REVIEW] 声明，
/// 结论对象是被评审文档，不挡收口——见本模块头语义模型）。
pub fn scan_project_test_verdicts(
    store: &crate::store::BoardStore,
    project_id: i64,
) -> Vec<(String, TestVerdict, Vec<String>)> {
    let Ok(issues) = store.list_issues(&crate::models::IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in &issues {
        // 评审单跳过（BUG 2026-12-08）：结论对象 = 被评审文档，FAIL 是
        // 评审正常产出，不进项目收口测试结论数据面——否则评审单 done 后
        // 项目永久收不了口（评审单不会被重跑，最新结论恒 FAIL）。
        if is_review_ticket(
            i.required_profession.as_deref(),
            i.acceptance_criteria.as_deref(),
        ) {
            continue;
        }
        if let Some((_, p)) = scan_issue_test_verdict(store, i.id) {
            out.push((i.number.clone(), p.verdict, p.failed_acs));
        }
    }
    out
}

#[cfg(test)]
mod tests;
