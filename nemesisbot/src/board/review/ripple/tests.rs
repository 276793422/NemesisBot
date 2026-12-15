//! 涟漪对账测试（挑战回路批 4）。全程无 LLM：纯函数矩阵（粗筛谓词 /
//! gap 词法 / 开单集决策 / 拓扑序）+ 集成保守臂全链（loop=None → 全量
//! 开单 + 幂等防乒乓 + 执行档继承 + 挑战族排除）+ 纯单据修订零涟漪 +
//! 预算豁免矩阵。语义预判 LLM 三态（PASS 收口 / FAIL 定向 / UNSURE
//! 全量）归批 8 UAT（真模型驱动）。

use nemesis_board::{NewIssue, ReviewOutput, ReviewVerdict};

use super::*;

// ---------------------------------------------------------------------------
// 纯函数：机械粗筛谓词
// ---------------------------------------------------------------------------

fn rels_one(rel: &str) -> Vec<(String, String)> {
    let (_, base) = split_rel(rel);
    vec![(rel.to_string(), base)]
}

#[test]
fn refs_hit_three_forms() {
    let rels = rels_one("docs/guide.md");
    // [READ] 行（trim 后精确）
    assert_eq!(
        ripple_refs_hit("[READ] docs/guide.md", &rels),
        vec!["docs/guide.md"]
    );
    // rel 路径字面
    assert_eq!(
        ripple_refs_hit("参见 docs/guide.md 第 3 节", &rels),
        vec!["docs/guide.md"]
    );
    // basename 字面
    assert_eq!(
        ripple_refs_hit("按 guide.md 执行", &rels),
        vec!["docs/guide.md"]
    );
    // 无命中
    assert!(ripple_refs_hit("无关文本，不含任何引用", &rels).is_empty());
    // 去重：多行命中同一 rel 只记一次
    assert_eq!(
        ripple_refs_hit("[READ] docs/guide.md\n再看 guide.md", &rels),
        vec!["docs/guide.md"]
    );
}

#[test]
fn refs_hit_read_line_trimmed_and_mixed() {
    let rels = rels_one("docs/spec.md");
    // [READ] 前后空白 trim 后精确命中
    assert_eq!(
        ripple_refs_hit("  [READ]   docs/spec.md  ", &rels),
        vec!["docs/spec.md"]
    );
    // 同一行混排：[READ] 指向别的路径 + rel 字面在场 → 仍命中（字面形态）
    assert_eq!(
        ripple_refs_hit("[READ] docs/other.md 另见 docs/spec.md", &rels),
        vec!["docs/spec.md"]
    );
}

#[test]
fn split_rel_handles_both_separators() {
    assert_eq!(split_rel("a/b/c.md"), ("a/b/c.md".into(), "c.md".into()));
    assert_eq!(split_rel("a\\b.md"), ("a\\b.md".into(), "b.md".into()));
    assert_eq!(split_rel("root.md"), ("root.md".into(), "root.md".into()));
}

// ---------------------------------------------------------------------------
// 纯函数：gap 词法
// ---------------------------------------------------------------------------

#[test]
fn gap_numbers_lex() {
    assert_eq!(parse_gap_numbers("NB-2、NB-10 失效"), vec!["NB-2", "NB-10"]);
    assert_eq!(parse_gap_numbers("NB-3 重复 NB-3"), vec!["NB-3"]);
    assert!(parse_gap_numbers("全部失效但没有单号").is_empty());
    assert!(parse_gap_numbers("NB- 末尾无号").is_empty());
    assert!(parse_gap_numbers("").is_empty());
}

// ---------------------------------------------------------------------------
// 纯函数：开单集决策
// ---------------------------------------------------------------------------

fn pre_output(verdict: ReviewVerdict, gap: &str) -> ReviewOutput {
    ReviewOutput {
        verdict,
        reasons: vec![],
        gap: gap.to_string(),
        gap_kind: None,
        experience: None,
        need_evidence: None,
        evidence_request: None,
        criteria: vec![],
        unknowns: vec![],
        gap_closure: vec![],
        intent_anchor_coarse: None,
        anchor_question: None,
        split_vote: false,
        scope_expansions: Vec::new(),
    }
}

#[test]
fn open_set_matrix() {
    let numbers = vec!["NB-1".to_string(), "NB-2".to_string(), "NB-3".to_string()];
    // None（loop 缺席/预判失败）= 保守全量
    assert_eq!(ripple_open_set(3, None, &numbers), vec![0, 1, 2]);
    // PASS = 空（全部收口注记）
    assert!(ripple_open_set(3, Some(&pre_output(ReviewVerdict::Pass, "")), &numbers).is_empty());
    // UNSURE = 保守全量
    assert_eq!(
        ripple_open_set(3, Some(&pre_output(ReviewVerdict::Unsure, "")), &numbers),
        vec![0, 1, 2]
    );
    // FAIL + gap 定向（部分交集）
    assert_eq!(
        ripple_open_set(
            3,
            Some(&pre_output(ReviewVerdict::Fail, "NB-1 与 NB-3 前提失效")),
            &numbers
        ),
        vec![0, 2]
    );
    // FAIL + gap 无可解析单号 = 保守全量（预判失明宁多勿漏）
    assert_eq!(
        ripple_open_set(
            3,
            Some(&pre_output(ReviewVerdict::Fail, "全部失效")),
            &numbers
        ),
        vec![0, 1, 2]
    );
    // FAIL + gap 单号与候选无交集（幻觉单号）= 保守全量
    assert_eq!(
        ripple_open_set(
            3,
            Some(&pre_output(ReviewVerdict::Fail, "NB-9 失效")),
            &numbers
        ),
        vec![0, 1, 2]
    );
}

// ---------------------------------------------------------------------------
// 纯函数：拓扑序
// ---------------------------------------------------------------------------

#[test]
fn topo_order_upstream_first() {
    // 12 依赖 11、11 依赖 10 → 上游（10）先
    let ids = vec![10, 11, 12];
    let deps_of = vec![vec![], vec![10], vec![11]];
    assert_eq!(topo_order(&ids, &deps_of), vec![0, 1, 2]);
}

#[test]
fn topo_order_reorders_downstream_hint() {
    // 输入序下游在前：21 依赖 20 → 重排为 [1, 0]
    let ids = vec![20, 21];
    let deps_of = vec![vec![21], vec![]];
    assert_eq!(topo_order(&ids, &deps_of), vec![1, 0]);
}

#[test]
fn topo_order_cycle_keeps_all() {
    // 环：互相依赖 → 全部保留（id 序确定性收尾，排序是优化不是闸）
    let ids = vec![5, 6];
    let deps_of = vec![vec![6], vec![5]];
    assert_eq!(topo_order(&ids, &deps_of), vec![0, 1]);
}

#[test]
fn topo_order_external_deps_ignored() {
    // 外部依赖（不在候选集）不进图
    let ids = vec![1, 2];
    let deps_of = vec![vec![99], vec![]];
    assert_eq!(topo_order(&ids, &deps_of), vec![0, 1]);
}

#[test]
fn topo_order_tie_break_by_id() {
    // 无依赖：tie-break 按 id 升序（3 < 7 → 下标 1 先）
    let ids = vec![7, 3];
    let deps_of = vec![vec![], vec![]];
    assert_eq!(topo_order(&ids, &deps_of), vec![1, 0]);
}

#[test]
fn topo_order_empty_and_single() {
    assert!(topo_order(&[], &[]).is_empty());
    assert_eq!(topo_order(&[42], &[vec![]]), vec![0]);
}

// ---------------------------------------------------------------------------
// 集成：保守臂全链（loop=None）+ 幂等防乒乓 + 执行档继承 + 挑战族排除
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ripple_conservative_arm_opens_orders_and_is_idempotent() {
    let (deps, _ws) = crate::board::review::tests::review_deps("rp-conservative");
    let store = deps.store.as_ref();
    let actor = nemesis_board::Actor::agent("node-a");

    // 被对账 DONE 单：[READ] 形态引用被修订工件
    let done = store
        .create_issue(NewIssue {
            title: "引用方任务".into(),
            description: "按 [READ] docs/guide.md 的规范执行".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(done.id, Some(nemesis_board::ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .transition_issue(done.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(done.id, IssueStatus::InReview, &actor)
        .unwrap();
    store
        .transition_issue(done.id, IssueStatus::Done, &actor)
        .unwrap();

    // 干扰项 1：无引用的 DONE 单（不候选）
    let quiet = store
        .create_issue(NewIssue {
            title: "无引用任务".into(),
            description: "与被修订工件无关".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(quiet.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(quiet.id, IssueStatus::InReview, &actor)
        .unwrap();
    store
        .transition_issue(quiet.id, IssueStatus::Done, &actor)
        .unwrap();

    // 干扰项 2：引用但未完成的单（任务文本自愈零动作，不开对账单）
    let wip = store
        .create_issue(NewIssue {
            title: "在途引用任务".into(),
            description: "[READ] docs/guide.md".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(wip.id, IssueStatus::InProgress, &actor)
        .unwrap();

    // 干扰项 3：已完成的历史修订单（挑战族不自我对账——防乒乓的真实形态）
    let old_order = store
        .create_issue(NewIssue {
            title: "历史修订单".into(),
            description: "[READ] docs/guide.md".into(),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: nemesis_board::AMENDMENT_ORIGIN_TYPE.into(),
                origin_id: "NB-0".into(),
                origin_meta: Default::default(),
            }),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(old_order.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(old_order.id, IssueStatus::InReview, &actor)
        .unwrap();
    store
        .transition_issue(old_order.id, IssueStatus::Done, &actor)
        .unwrap();

    // 挑战源单 + 修订单（start_ripple 只取身份字段，不前置校验状态——
    // 真实链里源单 Blocked / 修订单 InReview）
    let source = store
        .create_issue(NewIssue {
            title: "被挑战单".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    let order = store
        .create_issue(NewIssue {
            title: "修订：被挑战单（R1）".into(),
            parent_issue_id: Some(source.id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: nemesis_board::AMENDMENT_ORIGIN_TYPE.into(),
                origin_id: source.number.clone(),
                origin_meta: Default::default(),
            }),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();

    let block = nemesis_board::AmendmentBlock {
        files: vec![nemesis_board::AmendmentFile {
            target: "file:docs/guide.md".into(),
            staged: "guide.md".into(),
        }],
        issues: vec![],
        impact: vec!["验收标志字段改名".into()],
    };

    // loop=None → 语义预判保守臂：全量开单
    let started = start_ripple_reconciliation(&deps, store, &source, &order, 1, &block, None)
        .await
        .unwrap();
    assert!(!started.already);
    assert_eq!(started.candidates, 1, "只有引用命中且 DONE 的单进候选");
    assert_eq!(started.opened.len(), 1);
    assert!(started.deferred.is_empty());
    assert_eq!(started.amendment_ref, format!("{}-R1", source.number));

    // 对账单：origin/parent/档继承/任务文本/命中投影
    let children = store.list_children(done.id).unwrap();
    assert_eq!(children.len(), 1);
    let ro = &children[0];
    let origin = ro.origin.as_ref().expect("对账单必须带 origin");
    assert_eq!(origin.origin_type, nemesis_board::RIPPLE_ORIGIN_TYPE);
    assert_eq!(origin.origin_id, started.amendment_ref);
    assert_eq!(
        origin.origin_meta.get("issue").map(String::as_str),
        Some(done.number.as_str())
    );
    assert_eq!(
        origin.origin_meta.get("hits").map(String::as_str),
        Some("docs/guide.md")
    );
    assert_eq!(ro.parent_issue_id, Some(done.id));
    assert_eq!(
        ro.title,
        format!("对账：{} @ {}", done.number, started.amendment_ref)
    );
    assert_eq!(
        ro.execution,
        Some(nemesis_board::ExecutionTier::Cluster),
        "执行档继承（被对账单 → 对账单）"
    );
    assert!(
        ro.description.contains("REDO_REQUIRED"),
        "三态裁决指令必须在任务文本"
    );
    assert!(
        ro.acceptance_criteria
            .as_deref()
            .is_some_and(|a| a.contains("REDO_REQUIRED"))
    );

    // 幂等（防乒乓）：同一修订 id 只波一轮涟漪
    let again = start_ripple_reconciliation(&deps, store, &source, &order, 1, &block, None)
        .await
        .unwrap();
    assert!(again.already);
    assert!(again.opened.is_empty());
    assert_eq!(
        store.list_children(done.id).unwrap().len(),
        1,
        "幂等短路不建新单"
    );
}

#[tokio::test]
async fn ripple_skips_issue_only_amendment() {
    let (deps, _ws) = crate::board::review::tests::review_deps("rp-issue-only");
    let store = deps.store.as_ref();
    let actor = nemesis_board::Actor::agent("node-a");
    let source = store
        .create_issue(NewIssue {
            title: "被挑战单".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    let order = store
        .create_issue(NewIssue {
            title: "修订：被挑战单（R1）".into(),
            parent_issue_id: Some(source.id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: nemesis_board::AMENDMENT_ORIGIN_TYPE.into(),
                origin_id: source.number.clone(),
                origin_meta: Default::default(),
            }),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    // 纯单据修订（无工件 diff）= 无涟漪面
    let block = nemesis_board::AmendmentBlock::default();
    let started = start_ripple_reconciliation(&deps, store, &source, &order, 1, &block, None)
        .await
        .unwrap();
    assert!(!started.already);
    assert_eq!(started.candidates, 0);
    assert!(started.opened.is_empty());
}

#[tokio::test]
async fn ripple_summary_covers_all_shapes() {
    let already = RippleStarted {
        amendment_ref: "NB-1-R2".into(),
        already: true,
        candidates: 0,
        opened: vec![],
        deferred: vec![],
    };
    assert!(already.summary().contains("防乒乓"));
    let normal = RippleStarted {
        amendment_ref: "NB-1-R1".into(),
        already: false,
        candidates: 3,
        opened: vec!["NB-5".into(), "NB-6".into()],
        deferred: vec!["NB-7".into()],
    };
    let s = normal.summary();
    assert!(s.contains("候选 3 单"));
    assert!(s.contains("NB-5、NB-6"));
    assert!(s.contains("NB-7"));
}

// ---------------------------------------------------------------------------
// 预算豁免矩阵：挑战族子单不计入 planner 拆解预算
// ---------------------------------------------------------------------------

#[test]
fn budget_exempts_challenge_family_children() {
    let (deps, _ws) = crate::board::review::tests::review_deps("rp-budget");
    let store = deps.store.as_ref();
    let actor = nemesis_board::Actor::agent("node-a");
    let parent = store
        .create_issue(NewIssue {
            title: "父单".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    let plain = |title: &str| {
        store
            .create_issue(NewIssue {
                title: title.into(),
                parent_issue_id: Some(parent.id),
                creator: actor.clone(),
                ..Default::default()
            })
            .unwrap()
    };
    let family = |title: &str, origin_type: &str| {
        store
            .create_issue(NewIssue {
                title: title.into(),
                parent_issue_id: Some(parent.id),
                origin: Some(nemesis_board::TaskOrigin {
                    origin_type: origin_type.into(),
                    origin_id: "NB-1".into(),
                    origin_meta: Default::default(),
                }),
                creator: actor.clone(),
                ..Default::default()
            })
            .unwrap()
    };

    let mut cfg = nemesis_config::BoardFlagConfig::default();
    cfg.budget.max_subissues_per_parent = 1;

    // 1 普通子单 + 挑战族两件（AMENDMENT/RIPPLE）→ 不 breach（counted=1）
    let _p1 = plain("普通子单一");
    let _a1 = family("修订单", nemesis_board::AMENDMENT_ORIGIN_TYPE);
    let _r1 = family("对账单", nemesis_board::RIPPLE_ORIGIN_TYPE);
    assert!(
        budget_breach(&deps, &parent, &cfg).is_none(),
        "挑战族子单不计入 planner 预算（配额旁路）"
    );

    // 再加一件普通子单（counted=2 > 1）→ breach
    let _p2 = plain("普通子单二");
    let breach = budget_breach(&deps, &parent, &cfg);
    assert!(breach.is_some(), "普通子单超限仍要熔断：{breach:?}");
}
