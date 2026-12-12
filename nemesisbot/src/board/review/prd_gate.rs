//! PRD 定稿验收前置硬对账（标准有效性闸批 2 核心增量）。
//!
//! `product` 职能单（PRD 定稿）交付评审时，在 AI 语义评审之前跑确定性
//! 机器对账（锚点短路同款形态，零 LLM 成本）：
//! ① [`nemesis_board::host_env_feasibility_scan`]：定稿 PRD 正文 × 宿主
//!    事实 × 用户原始需求原文——用户未提出的超宿主硬实测 = 臆造违规；
//! ② [`nemesis_board::detect_filler_artifact_tree`]：形式主义 JSON 清单
//!    产物树（为每条验收标准建一文件的凑数树）；
//! ③ [`nemesis_board::detect_undeclared_output_paths`]：越 `[TOUCH]` 契约
//!    产物路径（要求下游产出的文件不在任何单据声明集合内）。
//! 命中即合成 FAIL 当场打回产品单——脏标准绝不流进后面的开发/测试单。
//!
//! **交付汇报不进扫描**（对计划文字「对定稿 prd.md 与交付汇报跑同源扫描」
//! 的刻意偏差，防返工死循环）：重派轮交付汇报描述「已删除 X 判据」时，
//! 被删判据原文（能力词 × 强制词共现）会在汇报行二次命中扫描——诚实修复
//! 反而永远过不了闸。PRD 正文读不到 = 闸诚实跳过（主交付物缺失由 AI
//! 语义评审按既有漏斗处置，不在此越权代判）。
//!
//! `allow_out_of_env_criteria == true` = 整闸放行（用户开关语义 =
//! 「这套机器对账整体不拦」：宿主可行性扫描与凑数树/越界检测一并跳过，
//! LLM 语义评审照常把关）。

use tracing::debug;

/// PRD 定稿机器对账单条命中。
#[derive(Debug)]
pub(crate) struct PrdGateFinding {
    /// 命中类别：`host_env`（超宿主硬实测）/ `filler_tree`（凑数产物树）/
    /// `undeclared_path`（越 [TOUCH] 契约产物）。
    pub kind: &'static str,
    /// 人读明细（FAIL reasons / criteria / gap 共用素材）。
    pub detail: String,
}

/// product 职能家族判定（`product` / `product:xxx`）：PRD 定稿单身份。
/// 专业参数化形态（`family:spec`）取家族段精确比较。
pub(crate) fn is_prd_issue(required_profession: Option<&str>) -> bool {
    required_profession.unwrap_or("").split(':').next() == Some("product")
}

/// 定位并读取定稿 PRD 正文：项目档案目录 `docs/prd.md` 优先（档案管线
/// 交付根 = 评审执行根），主工作区 `docs/prd.md` 兜底（本地档直落形态，
/// 锚点双根核验同款优先序）。读不到 / 空文件 = None（闸诚实跳过）。
pub(crate) fn read_final_prd(
    workspace_root: &std::path::Path,
    project_dir: Option<&std::path::Path>,
) -> Option<String> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(d) = project_dir {
        candidates.push(d.join("docs").join("prd.md"));
    }
    candidates.push(workspace_root.join("docs").join("prd.md"));
    for c in candidates {
        if let Ok(text) = std::fs::read_to_string(&c) {
            let t = text.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// 确定性对账本体（纯函数，单元测试直打）。
/// `declared_touch` = 本单 + 全部兄弟单 `[TOUCH]` 并集（PRD 要求下游产
/// 测试报告类合法诉求由测试单声明覆盖，不误报）。返回逐条命中；
/// 空 = 干净（或开关放行）。
pub(crate) fn run_prd_gate(
    env: &nemesis_board::HostEnvFacts,
    prd_text: &str,
    user_origin: Option<&str>,
    declared_touch: &[String],
) -> Vec<PrdGateFinding> {
    let mut hits = Vec::new();
    if env.allow_out_of_env_criteria {
        return hits;
    }
    // ① 宿主可行性扫描：AI 臆造违规拦；用户原话显式缺口**不拦**（不得
    // 删改用户需求——那是批 3 确认闸的裁决面，bot 无权代判）。
    let scan = nemesis_board::host_env_feasibility_scan(&[prd_text], env, user_origin);
    for v in &scan.violations {
        hits.push(PrdGateFinding {
            kind: "host_env",
            detail: format!("[{}] {}", v.pattern_id, v.evidence),
        });
    }
    // ② 形式主义凑数 JSON 清单树。
    if let Some(desc) = nemesis_board::detect_filler_artifact_tree(prd_text) {
        hits.push(PrdGateFinding {
            kind: "filler_tree",
            detail: desc,
        });
    }
    // ③ 越 [TOUCH] 契约产物路径。
    let declared: Vec<&str> = declared_touch.iter().map(String::as_str).collect();
    for p in nemesis_board::detect_undeclared_output_paths(prd_text, &declared) {
        hits.push(PrdGateFinding {
            kind: "undeclared_path",
            detail: format!("要求产出 `{p}`——不在本单与下游单据声明的 [TOUCH] 契约内（验收载体是真实交付物，不是为标准补造的产物树）"),
        });
    }
    hits
}

/// 用户原始需求原文推导（单一真相源，PRD 对账与标准确认闸共用）：
/// 父单描述 > 项目描述 > None（单据自身 description 刻意不入链——它是
/// planner 生成物，可能已冻结臆造判据，用它做豁免基准 = 脏标准自证
/// 清白）。空串归一 None。
pub(crate) fn user_origin_text(
    store: &nemesis_board::store::BoardStore,
    issue: &nemesis_board::Issue,
) -> Option<String> {
    let parent_desc = issue
        .parent_issue_id
        .and_then(|pid| store.get_issue(pid).ok())
        .map(|p| p.description);
    let project_desc = issue
        .project_id
        .and_then(|pid| store.get_project(pid).ok())
        .map(|p| p.description);
    parent_desc
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            project_desc
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
}

/// 评审路径编排入口（副作用面：store 读取 + PRD 落盘读取）。
/// 非 PRD 单 / 开关放行 / PRD 正文读不到 = 空集（诚实跳过）。
pub(crate) fn gather_prd_gate(
    deps: &super::BoardReviewDeps,
    issue: &nemesis_board::Issue,
    project_dir: Option<&std::path::Path>,
) -> Vec<PrdGateFinding> {
    if !is_prd_issue(issue.required_profession.as_deref()) {
        return Vec::new();
    }
    let env = crate::board::host_env::host_env_facts(Some(&deps.home));
    if env.allow_out_of_env_criteria {
        return Vec::new();
    }
    let Some(prd_text) = read_final_prd(&deps.workspace, project_dir) else {
        debug!(
            "[BoardReview] issue {} PRD 对账跳过：定稿 prd.md 未读到（主交付物缺失，交 AI 语义评审处置）",
            issue.id
        );
        return Vec::new();
    };
    let store = &deps.store;
    let user_origin = user_origin_text(store, issue);
    // [TOUCH] 声明并集：本单 + 同父兄弟单（父单缺席 = 仅本单声明）。
    let mut declared_touch =
        nemesis_board::parse_touch_paths(issue.acceptance_criteria.as_deref().unwrap_or(""));
    if let Some(pid) = issue.parent_issue_id
        && let Ok(children) = store.list_children(pid)
    {
        for c in children {
            if c.id == issue.id {
                continue;
            }
            for t in
                nemesis_board::parse_touch_paths(c.acceptance_criteria.as_deref().unwrap_or(""))
            {
                if !declared_touch.contains(&t) {
                    declared_touch.push(t);
                }
            }
        }
    }
    run_prd_gate(&env, &prd_text, user_origin.as_deref(), &declared_touch)
}

#[cfg(test)]
mod tests;
