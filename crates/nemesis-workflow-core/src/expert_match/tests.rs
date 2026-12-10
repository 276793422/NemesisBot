//! 专家自动阶梯单测（计划 批1 验收 1）：四级命中/全灭/空名册/确定性/归一
//! 词表/评论模板逐字段。

use super::{LocalExpertCandidate, match_expert_ladder, profession_family};

fn cand(slug: &str, tags: &[&str]) -> LocalExpertCandidate {
    LocalExpertCandidate {
        slug: slug.to_string(),
        tags: tags.iter().map(|s| s.to_string()).collect(),
        model: String::new(),
    }
}

fn roster() -> Vec<LocalExpertCandidate> {
    // 计划背景的四专家（乱序给——评估必须按 slug 字典序，与输入序无关）。
    vec![
        cand("engineering-code-reviewer", &["code review", "quality"]),
        cand("design-ui-designer", &["figma", "interface"]),
        cand("engineering-software-architect", &["design", "module"]),
        cand("testing-reality-checker", &["verification", "regression"]),
    ]
}

#[test]
fn l1_profession_and_tags_double_match() {
    // ui-design 家族命中 design-ui-designer（ui/design 词面），required_tags
    // ui 与 slug 拆词交集非空 → L1 双匹配。
    let out = match_expert_ladder(Some("ui-design"), &["ui".to_string()], &roster());
    assert_eq!(out.target.as_deref(), Some("expert:design-ui-designer"));
    assert_eq!(out.level, Some(1));
    assert_eq!(out.matched_tags, vec!["ui".to_string()]);
    // model 空 = 主模型。
    assert!(out.model.is_empty());
}

#[test]
fn l2_profession_match_without_tags() {
    // architecture 命中 engineering-software-architect（词干对
    // architect≈architecture），required_tags 与其词面无交集 → L2。
    let out = match_expert_ladder(Some("architecture"), &["kubernetes".to_string()], &roster());
    assert_eq!(
        out.target.as_deref(),
        Some("expert:engineering-software-architect")
    );
    assert_eq!(out.level, Some(2));
    assert!(out.matched_tags.is_empty());
}

#[test]
fn l2_profession_family_segment() {
    // dev:cpp 取 family 段 dev，词干对 dev≈engineering 命中 code-reviewer。
    // required_tags 无交集 → L2。
    let out = match_expert_ladder(Some("dev:cpp"), &["cmake".to_string()], &roster());
    assert_eq!(
        out.target.as_deref(),
        Some("expert:engineering-code-reviewer")
    );
    assert_eq!(out.level, Some(2));
}

#[test]
fn l1_via_stem_and_tag_tokens() {
    // test 家族（testing≈test 词干）+ required_tags verification 与
    // testing-reality-checker tags 交集 → L1。
    let out = match_expert_ladder(Some("testing"), &["verification".to_string()], &roster());
    assert_eq!(
        out.target.as_deref(),
        Some("expert:testing-reality-checker")
    );
    assert_eq!(out.level, Some(1));
    assert_eq!(out.matched_tags, vec!["verification".to_string()]);
}

#[test]
fn l3_tags_only_without_profession() {
    // profession 缺席：required_tags figma 只与 design-ui-designer tags
    // 交集 → L3。
    let out = match_expert_ladder(None, &["figma".to_string()], &roster());
    assert_eq!(out.target.as_deref(), Some("expert:design-ui-designer"));
    assert_eq!(out.level, Some(3));
}

#[test]
fn l1_beats_l2_same_candidate_pool() {
    // design 家族双候选：ui-designer（L1：tags ui/design 交集）与
    // architect（仅 L2）→ L1 优先，字典序不抢级。
    let out = match_expert_ladder(Some("design"), &["ui".to_string()], &roster());
    assert_eq!(out.target.as_deref(), Some("expert:design-ui-designer"));
    assert_eq!(out.level, Some(1));
    // 名册明细含落选者「仅达 L2」行。
    assert!(
        out.roster_lines
            .iter()
            .any(|l| l.contains("engineering-software-architect：仅达 L2"))
    );
}

#[test]
fn determinism_same_level_lexicographic_first() {
    // 同级双命中：两个 mock 专家 tags 都含 api → 字典序 alpha-expert 胜。
    let r = vec![
        cand("zeta-expert", &["api"]),
        cand("alpha-expert", &["api"]),
    ];
    let out = match_expert_ladder(None, &["api".to_string()], &r);
    assert_eq!(out.target.as_deref(), Some("expert:alpha-expert"));
    // 让位明细行。
    assert!(
        out.roster_lines
            .iter()
            .any(|l| l.contains("zeta-expert：同达 L3") && l.contains("让位 alpha-expert"))
    );
}

#[test]
fn total_miss_falls_to_self_with_details_and_advice() {
    // 全灭：required 与名册无任何词面交集 → target None + 逐专家明细 +
    // 补写建议。
    let out = match_expert_ladder(Some("data-pipeline"), &["spark".to_string()], &roster());
    assert_eq!(out.target, None);
    assert_eq!(out.level, None);
    assert_eq!(out.roster_lines.len(), 4);
    // 建议行点名补什么词（spark + data/pipeline）。
    let advice = out.advice_lines.join("；");
    assert!(advice.contains("EXPERT.md tags 补"));
    assert!(advice.contains("spark"));
    // 评论模板 📐 形态。
    let c = out.render_comment(Some("data-pipeline"), &["spark".to_string()]);
    assert!(c.starts_with("📐 专家阶梯全未命中，落 self 兜底"));
    assert!(c.contains("required_profession=data-pipeline"));
    assert!(c.contains("required_tags=[spark]"));
}

#[test]
fn empty_roster_and_empty_requirements() {
    // 空名册：直跳 self、无明细无建议。
    let out = match_expert_ladder(Some("design"), &[], &[]);
    assert_eq!(out.target, None);
    assert!(out.roster_lines.is_empty());
    assert!(out.advice_lines.is_empty());
    // 空 required（profession 缺 + tags 空）：无匹配素材全灭。
    let out2 = match_expert_ladder(None, &[], &roster());
    assert_eq!(out2.target, None);
    // 无素材时无补写建议（没有可补的词）。
    assert!(out2.advice_lines.is_empty());
}

#[test]
fn normalization_separators_and_case() {
    // ui_design ≡ ui-design（分隔归一 + 小写化）：tags 用大写下划线形态
    // 也命中。
    let r = vec![cand("ui-designer", &["UI_DESIGN"])];
    let out = match_expert_ladder(Some("UI-Design"), &["ui".to_string()], &r);
    assert_eq!(out.level, Some(1));
}

#[test]
fn expert_auto_off_shape_untouched() {
    // 开关关 / 名册空的「回旧形态」在 dispatch 臂（批 2 回归锁）——本测
    // 只钉纯函数不受调用侧状态影响：同一输入恒同输出（引用透明）。
    let a = match_expert_ladder(Some("testing"), &[], &roster());
    let b = match_expert_ladder(Some("testing"), &[], &roster());
    assert_eq!(a.target, b.target);
    assert_eq!(a.level, b.level);
}

#[test]
fn comment_template_hit_fields() {
    let out = match_expert_ladder(Some("ui-design"), &["ui".to_string()], &roster());
    let c = out.render_comment(Some("ui-design"), &["ui".to_string()]);
    // 🎯 模板逐字段：阶梯级 / 命中目标 / 双原文 / 匹配依据 / 名册比对
    // （4 人）/ model 覆盖（空=主模型）。
    assert!(c.starts_with("🎯 专家定向（阶梯 L1）"));
    assert!(c.contains("命中 expert:design-ui-designer"));
    assert!(c.contains("required_profession=ui-design"));
    assert!(c.contains("required_tags=[ui]"));
    assert!(c.contains("名册比对（4 人）"));
    assert!(c.contains("model 覆盖：主模型（无覆盖）"));
}

#[test]
fn comment_template_hit_with_model_override() {
    let mut r = roster();
    r[1].model = "glm-5.3-flash".to_string();
    let out = match_expert_ladder(Some("design"), &["figma".to_string()], &r);
    assert_eq!(out.target.as_deref(), Some("expert:design-ui-designer"));
    assert_eq!(out.model, "glm-5.3-flash");
    let c = out.render_comment(Some("design"), &["figma".to_string()]);
    assert!(c.contains("model 覆盖：glm-5.3-flash"));
}

#[test]
fn profession_family_extracts_segment() {
    assert_eq!(profession_family("dev:cpp"), "dev");
    assert_eq!(profession_family("ui-design"), "ui-design");
    assert_eq!(profession_family("dev:"), "dev");
    assert_eq!(profession_family(""), "");
    assert_eq!(profession_family("Dev"), "dev");
}
