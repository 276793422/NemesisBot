//! 本地档专家自动阶梯（专家自动阶梯与环节封存计划 批1）：纯函数匹配内核。
//!
//! 背景：本地档自动派发目标解析臂此前硬编码 `"self"`——`expert:<slug>` 只支持
//! 显式定向（旧拍板「专家是稀缺定向资源，不进自动池」被用户推翻：**专家自动
//! 优先 → 逐级降级 → self 兜底**）。本模块收敛归一 + 四级阶梯 + 失败明细投影，
//! core 零新依赖（不依赖 nemesisbot/nemesis-agent）：名册由装配侧投影为
//! [`LocalExpertCandidate`] 切片传入（web 桥 `auto_roster` 单一投影面）。
//!
//! 阶梯（严格 → 松）：
//! - **L1** profession 对应 + required_tags 词面交集非空（双匹配）
//! - **L2** profession 对应（tags 不齐也认）
//! - **L3** profession 无对应/缺席，required_tags 词面交集非空
//! - **L4** `"self"`（现状兜底——无可降级，由调用方落）
//!
//! 同级多候选：slug 字典序取第一（确定性——同单重派落同一专家）。

/// 本地档名册投影条目（装配侧唯一投影面：`ExpertsStore` 经 web 桥
/// `auto_roster` 投影；core 只认这三个字段，model 仅评论回显用——
/// 专家配型在 submit 面解析，不在匹配内核）。
#[derive(Debug, Clone)]
pub struct LocalExpertCandidate {
    pub slug: String,
    pub tags: Vec<String>,
    /// 模型别名覆盖（空 = 继承主模型；评论「model 覆盖」行回显）。
    pub model: String,
}

/// 阶梯评估产出：命中明细 + 名册比对行 + 补写建议（评论留痕直用）。
#[derive(Debug, Clone)]
pub struct ExpertLadderOutcome {
    /// 命中：`expert:<slug>` 派发目标；None = 全灭（调用方落 `"self"`）。
    pub target: Option<String>,
    /// 命中级（1..=3）；None = 全灭。
    pub level: Option<u8>,
    /// 命中专家模型别名覆盖（空 = 主模型；评论回显）。
    pub model: String,
    /// 命中 tags 词面交集明细（L1/L3 有值；L2 空）。
    pub matched_tags: Vec<String>,
    /// 名册规模（评论「名册比对（N 人）」行）。
    pub roster_size: usize,
    /// 名册比对明细行（逐专家含命中者，slug 字典序；评论留痕直用）。
    pub roster_lines: Vec<String>,
    /// tags 补写建议行（全灭时给——专家侧补什么词下次直达）。
    pub advice_lines: Vec<String>,
}

/// 词干覆盖对（双向）：`a ≈ b` 即互认。词表收敛在匹配函数内，不外溢成
/// 配置（计划 对策①）——新增对 = 改这里 + 补单测，不涨 config 面。
const STEM_PAIRS: &[(&str, &str)] = &[
    ("architect", "architecture"),
    ("testing", "test"),
    ("designer", "design"),
    ("reviewer", "review"),
    ("dev", "engineering"),
    ("dev", "code"),
];

/// 词干等价：精确相等或词表内互认（双向）。
fn stem_equivalent(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    STEM_PAIRS
        .iter()
        .any(|&(x, y)| (a == x && b == y) || (a == y && b == x))
}

/// token 归一：小写化 + 连字符/下划线/点归一为同分隔拆词
/// （`ui-design` ≡ `ui_design`）。
fn tokenize(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(['-', '_', '.'])
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect()
}

/// required_profession 取 family 段（职能框架 slug 语法 `family[:spec]`，
/// `dev:cpp` → `dev`；专业参数化不参与词面比对——专家名册按 family 归类）。
pub fn profession_family(profession: &str) -> String {
    profession
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

/// 候选词面 = slug 三段拆词 + tags 逐个拆词（不只看 tags 字段）。
fn candidate_tokens(c: &LocalExpertCandidate) -> Vec<String> {
    let mut v = tokenize(&c.slug);
    for t in &c.tags {
        v.extend(tokenize(t));
    }
    v
}

/// 词面对：返回 `need` 中被 `have` 覆盖的 token（去重保序）。
fn covered_tokens(need: &[String], have: &[String]) -> Vec<String> {
    let mut hits = Vec::new();
    for t in need {
        if have.iter().any(|u| stem_equivalent(t, u)) && !hits.contains(t) {
            hits.push(t.clone());
        }
    }
    hits
}

/// 四级阶梯（确定性纯函数）。
///
/// 空 required（profession 缺 + tags 空）= 无匹配素材，全灭落 self（诚实
/// 无建议——没有可补的词）。空名册同形（无明细可比对）。
pub fn match_expert_ladder(
    required_profession: Option<&str>,
    required_tags: &[String],
    roster: &[LocalExpertCandidate],
) -> ExpertLadderOutcome {
    let empty = ExpertLadderOutcome {
        target: None,
        level: None,
        model: String::new(),
        matched_tags: Vec::new(),
        roster_size: roster.len(),
        roster_lines: Vec::new(),
        advice_lines: Vec::new(),
    };
    if roster.is_empty() {
        return empty;
    }

    // 确定性：名册按 slug 字典序评估（同级多候选取字典序第一）。
    let mut ordered: Vec<&LocalExpertCandidate> = roster.iter().collect();
    ordered.sort_by(|a, b| a.slug.cmp(&b.slug));

    let prof_tokens: Vec<String> = required_profession
        .map(profession_family)
        .filter(|s| !s.is_empty())
        .map(|p| tokenize(&p))
        .unwrap_or_default();
    let req_tag_tokens: Vec<String> = required_tags.iter().flat_map(|t| tokenize(t)).collect();

    // 逐候选评估：prof_hit + tag 交集 → 四级。
    struct Assessed<'a> {
        c: &'a LocalExpertCandidate,
        prof_hit: bool,
        tag_hits: Vec<String>,
        level: Option<u8>,
    }
    let assessed: Vec<Assessed> = ordered
        .iter()
        .map(|c| {
            let toks = candidate_tokens(c);
            let prof_hit =
                !prof_tokens.is_empty() && !covered_tokens(&prof_tokens, &toks).is_empty();
            let tag_hits = covered_tokens(&req_tag_tokens, &toks);
            let level = match (prof_hit, !tag_hits.is_empty()) {
                (true, true) => Some(1),
                (true, false) => Some(2),
                (false, true) => Some(3),
                (false, false) => None,
            };
            Assessed {
                c,
                prof_hit,
                tag_hits,
                level,
            }
        })
        .collect();

    // 命中者按级取最小；同级并列取首个（评估序 = slug 字典序）。
    let winner = assessed
        .iter()
        .filter(|a| a.level.is_some())
        .min_by_key(|a| a.level.unwrap_or(0));

    let Some(w) = winner else {
        // 全灭：逐专家未命中明细 + tags 补写建议（计划 对策③模板）。
        let roster_lines = assessed
            .iter()
            .map(|a| {
                if a.prof_hit {
                    format!(
                        "{}：profession 对应但 required_tags 无交集（缺 tags 词面）",
                        a.c.slug
                    )
                } else {
                    format!("{}：profession 与 tags 词面均无交集", a.c.slug)
                }
            })
            .collect();
        let advice_lines = assessed
            .iter()
            .filter_map(|a| {
                let toks = candidate_tokens(a.c);
                let mut missing: Vec<String> = Vec::new();
                for t in &prof_tokens {
                    if !toks.iter().any(|u| stem_equivalent(t, u)) && !missing.contains(t) {
                        missing.push(t.clone());
                    }
                }
                for t in &req_tag_tokens {
                    if !toks.iter().any(|u| stem_equivalent(t, u)) && !missing.contains(t) {
                        missing.push(t.clone());
                    }
                }
                if missing.is_empty() {
                    None
                } else {
                    Some(format!(
                        "若 expert:{} 应承接此类任务，为其 EXPERT.md tags 补「{}」后下次直达",
                        a.c.slug,
                        missing.join("、")
                    ))
                }
            })
            .collect();
        return ExpertLadderOutcome {
            target: None,
            level: None,
            model: String::new(),
            matched_tags: Vec::new(),
            roster_size: roster.len(),
            roster_lines,
            advice_lines,
        };
    };

    // 名册比对明细：命中者行 + 其余按落选原因分形。
    let win_level = w.level.unwrap_or(0);
    let roster_lines = assessed
        .iter()
        .map(|a| {
            let same = a.c.slug == w.c.slug;
            let level = a.level.unwrap_or(0);
            if same {
                match a.level.unwrap_or(0) {
                    1 => format!(
                        "✓ {}：L1 双匹配（profession 对应 + tags 交集 [{}]）",
                        a.c.slug,
                        a.tag_hits.join(", ")
                    ),
                    2 => format!(
                        "✓ {}：L2（profession 对应；required_tags 无交集）",
                        a.c.slug
                    ),
                    _ => format!(
                        "✓ {}：L3（profession 无对应；tags 交集 [{}]）",
                        a.c.slug,
                        a.tag_hits.join(", ")
                    ),
                }
            } else if a.level == Some(win_level) {
                format!(
                    "{}：同达 L{level}，slug 字典序靠后让位 {}",
                    a.c.slug, w.c.slug
                )
            } else if a.level.is_some() {
                // 命中但落选：级必弱于胜者（胜者取最小级），即 L2/L3。
                match level {
                    2 => format!("{}：仅达 L2（profession 对应、tags 无交集）", a.c.slug),
                    _ => format!("{}：仅达 L3（tags 词面交集）", a.c.slug),
                }
            } else if a.prof_hit {
                format!(
                    "{}：profession 对应但 required_tags 无交集（缺 tags 词面）",
                    a.c.slug
                )
            } else {
                format!("{}：profession 与 tags 词面均无交集", a.c.slug)
            }
        })
        .collect();

    ExpertLadderOutcome {
        target: Some(format!("expert:{}", w.c.slug)),
        level: Some(win_level),
        model: w.c.model.clone(),
        matched_tags: w.tag_hits.clone(),
        roster_size: roster.len(),
        roster_lines,
        advice_lines: Vec::new(),
    }
}

impl ExpertLadderOutcome {
    /// 派发留痕评论（计划 对策③模板）：命中 🎯 / 全灭 📐。单行形态
    /// （与 ⚠/⏸/⛔ 系统评论同款）；`required_profession`/`required_tags`
    /// 传**原文**（评论回显用，归一过程在匹配内核）。
    pub fn render_comment(
        &self,
        required_profession: Option<&str>,
        required_tags: &[String],
    ) -> String {
        let prof = required_profession
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("（无）");
        let tags = if required_tags.is_empty() {
            "（无）".to_string()
        } else {
            format!("[{}]", required_tags.join(", "))
        };
        if let (Some(target), Some(level)) = (&self.target, self.level) {
            let basis = match level {
                1 => format!(
                    "profession 词面对应 + tags 交集 [{}]",
                    self.matched_tags.join(", ")
                ),
                2 => "profession 词面对应（required_tags 无交集）".to_string(),
                _ => format!(
                    "profession 无对应，tags 词面交集 [{}]",
                    self.matched_tags.join(", ")
                ),
            };
            let model_note = if self.model.is_empty() {
                "主模型（无覆盖）".to_string()
            } else {
                self.model.clone()
            };
            format!(
                "🎯 专家定向（阶梯 L{level}）：required_profession={prof} 命中 {target}（required_tags={tags}；匹配依据：{basis}）。名册比对（{} 人）：{}。model 覆盖：{model_note}",
                self.roster_size,
                self.roster_lines.join("；")
            )
        } else {
            let mut body = format!(
                "📐 专家阶梯全未命中，落 self 兜底：required_profession={prof} required_tags={tags}"
            );
            if !self.roster_lines.is_empty() {
                body.push_str(&format!("。名册比对明细：{}", self.roster_lines.join("；")));
            }
            for a in &self.advice_lines {
                body.push_str(&format!("。建议：{a}"));
            }
            body
        }
    }
}

#[cfg(test)]
mod tests;
