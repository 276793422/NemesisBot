//! 总监结论契约测试（技术总监机制计划批 4）。

use super::*;

// ---- parse_director_verdict ----

#[test]
fn director_verdict_plain_parse() {
    let raw = r#"{"attribution": "architecture", "feasible": true, "remedy": "改用自定义 UIA provider", "directives": ["修订架构文档", "重规划 AC-01"], "evidence": "档案 NB-12：IAccPropServices 动态注解在真实 UIA 客户端不可见", "acceptance": "AC-01 按修订后判据复评通过"}"#;
    let v = parse_director_verdict(raw).unwrap();
    assert_eq!(v.attribution, "architecture");
    assert!(v.feasible);
    assert!(v.remedy.contains("UIA"));
    assert_eq!(v.directives.len(), 2);
    assert!(v.evidence.contains("NB-12"));
    assert_eq!(v.acceptance, "AC-01 按修订后判据复评通过");
}

#[test]
fn director_verdict_fenced_and_infeasible() {
    let raw = "```json\n{\"attribution\": \"product\", \"feasible\": false, \"remedy\": \"需求自相矛盾\", \"directives\": [], \"evidence\": \"AC-01 与非目标互斥\"}\n```";
    let v = parse_director_verdict(raw).unwrap();
    assert_eq!(v.attribution, "product");
    assert!(!v.feasible);
    assert!(v.directives.is_empty());
}

#[test]
fn director_verdict_value_domain_loud() {
    let raw = r#"{"attribution": "worker", "feasible": true, "remedy": "x", "directives": [], "evidence": ""}"#;
    assert!(parse_director_verdict(raw).is_err());
    let raw2 =
        r#"{"attribution": "plan", "remedy": "缺 feasible", "directives": [], "evidence": ""}"#;
    assert!(parse_director_verdict(raw2).is_err());
    let raw3 = r#"{"attribution": "plan", "feasible": true, "remedy": "  ", "directives": [], "evidence": ""}"#;
    assert!(parse_director_verdict(raw3).is_err());
}

#[test]
fn director_verdict_prose_wrapped() {
    let raw = "结论：{\"attribution\": \"review\", \"feasible\": true, \"remedy\": \"评审判据错误\", \"directives\": [\"修正 AC 判定\"], \"evidence\": \"差距与锚点结果矛盾\", \"acceptance\": \"按修正后判据复评 PASS\"}。";
    let v = parse_director_verdict(raw).unwrap();
    assert_eq!(v.attribution, "review");
    assert!(v.acceptance.contains("PASS"));
}

// ---- 三要素质量闸（停车出口接总监修复计划批 1）----

#[test]
fn director_verdict_three_element_gate() {
    // feasible 缺验收判据 → 拒收（不许模糊打回）。
    let no_acceptance = r#"{"attribution":"implementation","feasible":true,"remedy":"修前台交接","directives":["补优雅关闭"],"evidence":"停车档案显示前台丢失"}"#;
    assert!(
        parse_director_verdict(no_acceptance).is_err(),
        "feasible 裁决缺验收判据必须拒收"
    );
    // feasible 缺解决方案指令 → 拒收（「再试一次」式 = 退化成重派按钮）。
    let no_directives = r#"{"attribution":"implementation","feasible":true,"remedy":"再试一次","directives":[],"evidence":"档案","acceptance":"重跑 PASS"}"#;
    assert!(
        parse_director_verdict(no_directives).is_err(),
        "feasible 裁决缺指令必须拒收"
    );
    // 缺诊断证据 → 拒收（恒必填，含 feasible=false）。
    let no_evidence = r#"{"attribution":"plan","feasible":false,"remedy":"做不到","directives":[],"evidence":"   "}"#;
    assert!(
        parse_director_verdict(no_evidence).is_err(),
        "缺诊断证据必须拒收"
    );
    // 三要素齐 → 放行 + acceptance 解析。
    let full = r#"{"attribution":"implementation","feasible":true,"remedy":"修前台交接并换条件重跑","directives":["补优雅关闭","重跑取证"],"evidence":"NB-x 停车档案","acceptance":"重跑取证输出含 EXPECTED_TOKEN"}"#;
    let v = parse_director_verdict(full).unwrap();
    assert!(v.acceptance.contains("EXPECTED_TOKEN"));
    // 判不可达成：指令 / 验收判据豁免（无返工发生），证据仍必填。
    let infeasible = r#"{"attribution":"product","feasible":false,"remedy":"需求自相矛盾","directives":[],"evidence":"AC 与非目标互斥"}"#;
    assert!(parse_director_verdict(infeasible).is_ok());
}

// ---- 方案去重 hash ----

#[test]
fn remedy_hash_distinguishes_remedies() {
    let a = nemesis_board::fnv1a64_of("改架构");
    let b = nemesis_board::fnv1a64_of("改 PRD");
    assert_ne!(a, b);
    assert_eq!(
        nemesis_board::fnv1a64_of("改架构"),
        nemesis_board::fnv1a64_of("改架构")
    );
}

// ---- 预算常量（方案批 4 拍板冻结）----

#[test]
fn director_max_rounds_frozen() {
    assert_eq!(DIRECTOR_MAX_ROUNDS, 2);
}

// ---- 判据编写链执行根适配（BUG 2026-12-07 批次三）----

/// 项目单总监档案注入项目目录与执行根事实段——总监裁决的前提坐标系
/// （此前档案无执行根事实，总监对判据/交付错位纠纷裁决方向判反）。
#[test]
fn workchain_dossier_injects_exec_root_note_for_project_issue() {
    let (deps, ws) = crate::board::review::tests::review_deps("director-exec-root");
    let creator = nemesis_board::Actor::system("board");
    let project = deps
        .store
        .create_project(
            "执行根项目",
            "测试",
            None,
            "🏗️",
            "",
            Some(r"C:\proj\总监档案"),
            Some(false),
            "project-dev",
        )
        .expect("create project");
    let issue = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "根单".to_string(),
            description: "总监档案测试".to_string(),
            priority: 2,
            creator: creator.clone(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let dossier = build_workchain_dossier(&deps, &issue, "连续 FAIL", &ws);
    assert!(
        dossier.contains("# 项目目录与执行根"),
        "项目单总监档案必须含执行根段"
    );
    assert!(
        dossier.contains(r"C:\proj\总监档案"),
        "项目目录路径必须在场"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

/// 非项目单总监档案零注入（不出现执行根段）。
#[test]
fn workchain_dossier_no_exec_root_note_for_non_project_issue() {
    let (deps, ws) = crate::board::review::tests::review_deps("director-exec-root-none");
    let creator = nemesis_board::Actor::system("board");
    let issue = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "根单".to_string(),
            description: "总监档案测试".to_string(),
            priority: 2,
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let dossier = build_workchain_dossier(&deps, &issue, "连续 FAIL", &ws);
    assert!(!dossier.contains("执行根"), "非项目单不得出现执行根段");
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

// ---- test/review 臂复评触发如实注记（BUG-20261217-009）----

#[test]
fn director_test_review_arm_reports_failed_retrigger_honestly() {
    // 载体单非 in_review（父单/项目收口裁决臂可达形态）→ retrigger 前置闸
    // Err——旧形态 `let _ =` 吞错 + 注记谎称「已触发复评」（复评实际没
    // 发生）；修复后注记如实含「未生效」，澄清评论仍落板。
    let (deps, ws) = crate::board::review::tests::review_deps("director-retrigger-honest");
    let issue = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "载体单（非 in_review）".to_string(),
            description: "总监 test/review 臂复评触发面回归".to_string(),
            priority: 2,
            creator: nemesis_board::Actor::system("board"),
            ..Default::default()
        })
        .unwrap();
    // create_issue 缺省态非 in_review（backlog 族）——先确认前提成立。
    assert_ne!(
        issue.status,
        nemesis_board::models::IssueStatus::InReview,
        "夹具前提：载体单非 in_review"
    );
    let verdict = DirectorVerdict {
        attribution: "test".to_string(),
        feasible: true,
        remedy: "修正测试口径后复评".to_string(),
        directives: vec!["按澄清修订 AC".to_string()],
        evidence: "档案 NB-x：评审判据与锚点结果矛盾".to_string(),
        acceptance: "按修订判据复评 PASS".to_string(),
    };
    let reviewer = nemesis_board::Actor::system("board-review");
    let route = dispatch_director_remedy(&deps, &issue, &verdict, &reviewer).unwrap();
    assert!(
        route.contains("未生效"),
        "复评触发失败注记必须如实：{route}"
    );
    assert!(!route.contains("已触发复评"), "不得谎称已触发复评：{route}");
    // 澄清评论已落板（落地动作本身不受影响）。
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("总监指令") && c.content.contains("修正测试口径")),
        "澄清评论在场：{:?}",
        comments
            .iter()
            .map(|c| c.content.as_str())
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}
