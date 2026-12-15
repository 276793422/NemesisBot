//! 决策表穷举单测（全矩阵钉死；决策表是唯一裁决点，任何改动必须过这里）。

use super::*;

fn esc_fresh() -> EscalationState {
    EscalationState::default()
}

/// 全部 14 类缺口的默认处置（预算新鲜态）。
#[test]
fn decide_all_gap_kinds_fresh_budgets() {
    let e = esc_fresh();
    let cases: [(GapKind, Disposition); 14] = [
        (GapKind::TransientEnv, Disposition::Retry),
        (
            GapKind::CapabilityMissing,
            Disposition::Redispatch { switch_node: true },
        ),
        (
            GapKind::EnvAbsent,
            Disposition::SpawnOrder {
                kind: OrderKind::SpawnEnvironment,
            },
        ),
        (
            GapKind::EnvPhysical,
            Disposition::SpawnOrder {
                kind: OrderKind::AmendAcceptance,
            },
        ),
        (
            GapKind::SecurityWall,
            Disposition::Freeze {
                reason: FreezeReason::SecurityWall,
            },
        ),
        (
            GapKind::PlanDefect,
            Disposition::Replan {
                scope: ReplanScope::Restricted,
            },
        ),
        (
            GapKind::ImplDefect,
            Disposition::SpawnOrder {
                kind: OrderKind::SpawnImplementation,
            },
        ),
        (GapKind::EvidenceMissing, Disposition::ReReview),
        (
            GapKind::RequirementConflict,
            Disposition::SpawnOrder {
                kind: OrderKind::AmendAcceptance,
            },
        ),
        (
            GapKind::CriterionUndecidable,
            Disposition::SpawnOrder {
                kind: OrderKind::AmendAcceptance,
            },
        ),
        (
            GapKind::BudgetExhausted,
            Disposition::Freeze {
                reason: FreezeReason::BudgetExhausted,
            },
        ),
        (GapKind::InfraDown, Disposition::Suspend),
        (
            GapKind::ProcessDead,
            Disposition::Redispatch { switch_node: true },
        ),
        (
            GapKind::SideEffectUnknown,
            Disposition::Freeze {
                reason: FreezeReason::SideEffectUnknown,
            },
        ),
    ];
    for (gap, want) in cases {
        assert_eq!(
            decide_disposition(gap, &e),
            want,
            "GapKind::{} 默认处置漂移",
            gap.as_str()
        );
    }
}

/// 决议二升级阶梯逐级推进（CriterionUndecidable 专项）：
/// 修订烧尽 → 受限重规划 → 项目级推倒重来收人工闸（刀4）→ 烧尽冻结。
#[test]
fn criterion_undecidable_climbs_ladder_never_parks_for_human() {
    // 第 0 级：产品修订。
    let e0 = esc_fresh();
    assert_eq!(
        decide_disposition(GapKind::CriterionUndecidable, &e0),
        Disposition::SpawnOrder {
            kind: OrderKind::AmendAcceptance
        }
    );

    // 第 1 级：修订烧尽 → 架构受限重规划。
    let e1 = EscalationState {
        amendment_rounds_used: e0.max_amendment_rounds,
        ..esc_fresh()
    };
    assert_eq!(
        decide_disposition(GapKind::CriterionUndecidable, &e1),
        Disposition::Replan {
            scope: ReplanScope::Restricted
        }
    );

    // 第 2 级（刀4，2026-12-07）：受限重规划烧尽 → 项目级推倒重来
    // **收人工闸**——冻结 + 决策请求（ProjectReplanNeedsHuman），不再
    // 自动推倒。推倒重来摧毁全部已派发工作，NB-6 十一轮锚点战争实证
    // 它是「整树 cancelled + 项目假 completed」的终局推手；高破坏性
    // 主权决策与范围裁剪同语义，须人工授权标记放行。
    let e2 = EscalationState {
        amendment_rounds_used: e1.amendment_rounds_used,
        replan_rounds_used: e1.max_replan_rounds,
        ..esc_fresh()
    };
    assert_eq!(
        decide_disposition(GapKind::CriterionUndecidable, &e2),
        Disposition::Freeze {
            reason: FreezeReason::ProjectReplanNeedsHuman
        }
    );

    // 终态：project 预算也烧尽（授权执行过或置满）→ 冻结 + 通知（墙）。
    let e3 = EscalationState {
        amendment_rounds_used: e2.amendment_rounds_used,
        replan_rounds_used: e2.replan_rounds_used,
        project_replan_rounds_used: e2.max_project_replan_rounds,
        ..esc_fresh()
    };
    assert_eq!(
        decide_disposition(GapKind::CriterionUndecidable, &e3),
        Disposition::Freeze {
            reason: FreezeReason::EscalationExhausted
        }
    );
}

/// 物理边界：修订烧尽 → 冻结（物理事实不因重试消失）。
#[test]
fn env_physical_freezes_after_amendment_exhausted() {
    let fresh = esc_fresh();
    assert_eq!(
        decide_disposition(GapKind::EnvPhysical, &fresh),
        Disposition::SpawnOrder {
            kind: OrderKind::AmendAcceptance
        }
    );
    let burned = EscalationState {
        amendment_rounds_used: fresh.max_amendment_rounds,
        ..esc_fresh()
    };
    assert_eq!(
        decide_disposition(GapKind::EnvPhysical, &burned),
        Disposition::Freeze {
            reason: FreezeReason::PhysicalLimit
        }
    );
}

/// 瞬态退避预算烧尽 → 冻结（不是静默放弃）。
#[test]
fn transient_env_freezes_after_retry_exhausted() {
    let fresh = esc_fresh();
    assert_eq!(
        decide_disposition(GapKind::TransientEnv, &fresh),
        Disposition::Retry
    );
    let burned = EscalationState {
        transient_retries_used: fresh.max_transient_retries,
        ..esc_fresh()
    };
    assert_eq!(
        decide_disposition(GapKind::TransientEnv, &burned),
        Disposition::Freeze {
            reason: FreezeReason::RetryExhausted
        }
    );
}

/// fail_class 13 词全矩阵 → GapKind；未知词 = None（防伪造面）。
#[test]
fn classify_fail_class_full_matrix() {
    use GapKind::*;
    let cases: [(&str, Option<GapKind>); 15] = [
        ("llm_timeout", Some(TransientEnv)),
        ("llm_failure", Some(TransientEnv)),
        ("llm_rate_limit", Some(TransientEnv)),
        ("empty_result", Some(TransientEnv)),
        ("validation_budget", Some(CapabilityMissing)),
        ("escalation", Some(CapabilityMissing)),
        ("mandate_violation", Some(CapabilityMissing)),
        ("exec_failed", Some(CapabilityMissing)),
        ("environmental", Some(EnvAbsent)),
        ("resource_conflict", Some(EnvAbsent)),
        ("unknown_side_effect", Some(SideEffectUnknown)),
        ("security_denied", Some(SecurityWall)),
        ("token_budget", Some(BudgetExhausted)),
        // 未知/伪造/测试杜撰值不分类。
        ("totally_made_up", None),
        ("", None),
    ];
    for (fc, want) in cases {
        assert_eq!(classify_fail_class(fc), want, "fail_class {fc:?} 归一漂移");
    }
}

/// 评审信号分类：split_vote 优先；全 Unsure = 证据缺口；
/// unknown 清单 = 判据不可判定；正常 PASS/FAIL = None。
#[test]
fn classify_review_gap_priority_order() {
    use ReviewVerdict::{Fail, Pass, Unsure};
    let base = |verdict, split_vote: bool| ReviewOutput {
        verdict,
        reasons: vec![],
        gap: String::new(),
        gap_kind: None,
        experience: None,
        need_evidence: None,
        evidence_request: None,
        criteria: vec![],
        unknowns: vec![],
        gap_closure: vec![],
        intent_anchor_coarse: None,
        anchor_question: None,
        split_vote,
        scope_expansions: Vec::new(),
    };

    // 1-1-1 竞争分裂（split_vote，决议一/二核心场景）→ 判据不可判定。
    let mut split = base(Unsure, false);
    split.split_vote = true;
    assert_eq!(
        classify_review_gap(&split),
        Some(GapKind::CriterionUndecidable),
        "分裂票必须是判据不可判定信号，不是停车信号"
    );

    // 全 Unsure 无取证请求 → 证据缺口。
    assert_eq!(
        classify_review_gap(&base(Unsure, false)),
        Some(GapKind::EvidenceMissing)
    );

    // Unsure + 取证请求 → 证据缺口。
    let mut need = base(Unsure, false);
    need.need_evidence = Some(true);
    assert_eq!(classify_review_gap(&need), Some(GapKind::EvidenceMissing));

    // PASS/FAIL 带 unknown 清单 → 判据不可判定（unknown 是系统级申报）。
    let mut unknowns = base(Pass, false);
    unknowns.unknowns = vec!["G1 与 G3 的边界如何解释".into()];
    assert_eq!(
        classify_review_gap(&unknowns),
        Some(GapKind::CriterionUndecidable)
    );

    // 正常 FAIL（带 gap 文本）→ None（fail_class 通道负责）。
    let mut fail = base(Fail, false);
    fail.gap = "登录功能未实现".into();
    assert_eq!(classify_review_gap(&fail), None);

    // 正常 PASS → None。
    assert_eq!(classify_review_gap(&base(Pass, false)), None);
}

/// GapKind::as_str 稳定 slug 与变体一一对应（穷举）。
#[test]
fn as_str_covers_all_variants() {
    let all = [
        GapKind::TransientEnv,
        GapKind::CapabilityMissing,
        GapKind::EnvAbsent,
        GapKind::EnvPhysical,
        GapKind::SecurityWall,
        GapKind::PlanDefect,
        GapKind::ImplDefect,
        GapKind::EvidenceMissing,
        GapKind::RequirementConflict,
        GapKind::CriterionUndecidable,
        GapKind::BudgetExhausted,
        GapKind::InfraDown,
        GapKind::ProcessDead,
        GapKind::SideEffectUnknown,
    ];
    let mut slugs: Vec<&str> = all.iter().map(|g| g.as_str()).collect();
    let n = slugs.len();
    slugs.sort_unstable();
    slugs.dedup();
    assert_eq!(slugs.len(), n, "as_str slug 冲突");
}
