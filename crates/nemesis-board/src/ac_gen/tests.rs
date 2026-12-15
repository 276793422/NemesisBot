//! ac_gen 单测：文档/BUG/任务三形态判别 + 优先级 + 空输入诚实降级。

use super::*;

#[test]
fn doc_shaped_generates_document_criteria() {
    // 文档/方案类交付物：不以可运行结果为达成前提（NB-31 假 FAIL 根修）。
    let ac = generate_acceptance_criteria(
        "方案起草（第 1 轮）：多功能计算器",
        "起草技术方案，覆盖架构与模块拆分",
    )
    .expect("doc title should generate");
    assert!(ac.contains("（系统自动生成）"), "{ac}");
    assert!(ac.contains("文档/方案类成果"), "{ac}");
    assert!(ac.contains("不以可运行结果为达成前提"), "{ac}");
    assert!(!ac.contains("仅分析或给出方案不算完成"), "{ac}");
    assert!(!ac.contains("已被修复"), "{ac}");
}

#[test]
fn prd_title_now_routes_to_doc_template() {
    // PRD 是文档交付物（原断言落在任务形态模板——「仅分析或给出方案不算
    // 完成」对 PRD 类任务是错误口径，2026-12-15 随三模板分档修正）。
    let ac = generate_acceptance_criteria("编写登录页 PRD", "输出保守范围变体，含验收清单")
        .expect("doc title should generate");
    assert!(ac.contains("文档/方案类成果"), "{ac}");
    assert!(ac.contains("不以可运行结果为达成前提"), "{ac}");
}

#[test]
fn doc_signal_takes_precedence_over_bug_signal() {
    // 「制定内存泄漏修复方案」：交付物是方案文档而非修复本身——文档形态
    // 优先于 BUG 形态（模块级优先级取舍说明）。
    let ac =
        generate_acceptance_criteria("制定内存泄漏修复方案", "定位内存泄漏根因后给出修复方案文档")
            .expect("doc+bug title should generate");
    assert!(ac.contains("文档/方案类成果"), "{ac}");
    assert!(!ac.contains("已被修复并验证"), "{ac}");
}

#[test]
fn bug_shaped_title_generates_fix_and_evidence_criteria() {
    // 原单形态：标题陈述故障现象，无文档信号词。
    let ac = generate_acceptance_criteria(
        "项目代码无法正确启动，能看到初始界面无法看到游戏主界面",
        "项目代码无法正确启动。你自己打开游戏看看。",
    )
    .expect("bug title should generate");
    assert!(ac.contains("（系统自动生成）"));
    assert!(ac.contains("已被修复并验证"), "{ac}");
    assert!(ac.contains("原问题不再出现"), "{ac}");
    assert!(ac.contains("可重放的客观证据"), "{ac}");
    // 用户裁决核心：分析完不算验收。
    assert!(ac.contains("仅定位或分析问题不算完成"), "{ac}");
}

#[test]
fn task_shaped_generates_goal_criteria() {
    // 纯实现类标题：无文档信号、无 BUG 信号 → 任务形态（默认）。
    let ac = generate_acceptance_criteria("开发登录页组件", "按设计稿实现登录表单与校验")
        .expect("task title should generate");
    assert!(ac.contains("目标已达成并验证"), "{ac}");
    assert!(ac.contains("仅分析或给出方案不算完成"), "{ac}");
    assert!(!ac.contains("已被修复"), "{ac}");
    assert!(!ac.contains("文档/方案类成果"), "{ac}");
}

#[test]
fn bug_signal_matches_case_insensitive_and_desc_only() {
    // 信号在背景里、标题干净；英文大小写不敏感。
    let ac = generate_acceptance_criteria("会员中心", "用户反馈 Redeem 按钮点击后报 error 无响应")
        .expect("desc bug signal should generate");
    assert!(ac.contains("已被修复并验证"), "{ac}");
}

#[test]
fn doc_signal_matches_case_insensitive() {
    // PRD 小写（背景里）也命中文档信号。
    let ac =
        generate_acceptance_criteria("整理会员中心需求", "先写 prd 再进入开发，覆盖积分兑换流程")
            .expect("desc doc signal should generate");
    assert!(ac.contains("文档/方案类成果"), "{ac}");
}

#[test]
fn empty_title_and_description_degrade_to_none() {
    assert!(generate_acceptance_criteria("", "").is_none());
    assert!(generate_acceptance_criteria("   ", "\n\t ").is_none());
}
