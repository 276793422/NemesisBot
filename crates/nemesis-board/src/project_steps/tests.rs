use super::*;
#[cfg(feature = "requirement-dev")]
use crate::assignment::Actor;
#[cfg(feature = "requirement-dev")]
use crate::models::{NewComment, NewIssue, ProjectPhase, TaskOrigin};
#[cfg(feature = "requirement-dev")]
use crate::store::BoardStore;

// temp_store 与下方 store 型用例同寿命（纯函数用例不建库）。
#[cfg(feature = "requirement-dev")]
fn temp_store(tag: &str) -> (BoardStore, std::path::PathBuf) {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "nb-project-steps-{tag}-{}-{n}-{ts}",
        std::process::id(),
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let store = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    (store, dir)
}

#[test]
fn step_table_is_exact_eight_contiguous_and_matches_decided_names_verbatim() {
    // 回归锁：拍板八步表必须恰好 8 步、编号 1..=8 连续、环节名逐字对齐原计划 §二。
    let decided = [
        (1u8, "需求识别", ProjectPhase::Identifying, true),
        (2, "方案设计+方案确认", ProjectPhase::Drafting, false),
        (3, "验收设计", ProjectPhase::AcceptanceDesigning, true),
        (4, "规格冻结", ProjectPhase::Planning, false),
        (5, "迭代实现", ProjectPhase::Implementing, false),
        (6, "验证构建", ProjectPhase::Packaging, false),
        (7, "集成验证", ProjectPhase::Integrating, false),
        (8, "验收交付+报告回写", ProjectPhase::Delivering, false),
    ];
    assert_eq!(REQDEV_STEPS.len(), 8);
    assert_eq!(REQDEV_STEP_COUNT, 8);
    for (idx, (no, name, phase, instant)) in decided.iter().enumerate() {
        let spec = &REQDEV_STEPS[idx];
        assert_eq!(spec.no, *no);
        assert_eq!(spec.name, *name);
        assert_eq!(spec.entry_phase, *phase);
        assert_eq!(spec.instant, *instant);
        assert_eq!(phase.step_no(), Some(*no));
        assert_eq!(step_name(*no), Some(*name));
    }
    assert!(step_spec(0).is_none());
    assert!(step_spec(9).is_none());
}

#[test]
fn phase_step_no_covers_all_step_phases_and_excludes_non_step_markers() {
    // 所有枚举值都要有明确的 step_no 归属：None/Completed 不是步骤；其余 9 个
    // 值落入 1..=8（其中 Drafting 与 PendingConfirm 同属步骤 2）。
    let mut covered = std::collections::BTreeSet::new();
    for raw in ProjectPhase::ALL_PHASE_VALUES {
        let p = ProjectPhase::parse(raw).expect("已知 phase 必须可解析");
        match p {
            ProjectPhase::None | ProjectPhase::Completed => {
                assert_eq!(p.step_no(), None, "{raw} 不是步骤，不应有步骤号");
            }
            _ => {
                let no = p.step_no().unwrap_or_else(|| panic!("{raw} 必须有步骤号"));
                assert!((1..=8).contains(&no));
                covered.insert(no);
                assert!(
                    p.display_zh().contains(&format!("步骤 {no}/8")),
                    "display_zh 必须带步骤编号：{} -> {}",
                    raw,
                    p.display_zh()
                );
            }
        }
    }
    assert_eq!(
        covered,
        (1u8..=8).collect(),
        "ProjectPhase 必须完整覆盖步骤 1..=8，不得缺步"
    );
    assert_eq!(ProjectPhase::Drafting.step_no(), Some(2));
    assert_eq!(ProjectPhase::PendingConfirm.step_no(), Some(2));
}

#[test]
fn format_and_parse_step_line_roundtrip() {
    for no in 1..=REQDEV_STEP_COUNT {
        for action in [StepAction::Enter, StepAction::Complete, StepAction::Back] {
            let line = format_step_line(no, action, "详情说明");
            let parsed = parse_step_line(&line).expect("自己格式化的行必须可解析");
            assert_eq!(parsed.step_no, no);
            assert_eq!(parsed.action, action);
            assert_eq!(parsed.detail, "详情说明");

            let bare = format_step_line(no, action, "");
            let parsed_bare = parse_step_line(&bare).expect("无 detail 的行必须可解析");
            assert_eq!(parsed_bare.step_no, no);
            assert_eq!(parsed_bare.action, action);
            assert_eq!(parsed_bare.detail, "");

            let tl = format_step_timeline_summary(no, action, "时间线摘要");
            let parsed_tl = parse_step_line(&tl).expect("时间线摘要必须可解析");
            assert_eq!(parsed_tl.step_no, no);
            assert_eq!(parsed_tl.action, action);
            assert_eq!(parsed_tl.detail, "时间线摘要");
        }
    }
    assert!(parse_step_line("普通评论，不是步骤").is_none());
    assert!(parse_step_line("🚩 步骤 0/8 需求识别：进入").is_none());
    assert!(parse_step_line("🚩 步骤 9/8 需求识别：进入").is_none());
    assert!(parse_step_line("🚩 步骤 1/8 需求识别：未知动作").is_none());
}

// 以下两个 store 型用例经 `create_project` 写路径校验（PROJECT_TYPES 随
// requirement-dev feature 收放），feature 关 = 建单拒绝——随 feature 收放，
// 与 nemesis-web cfg(all(test, feature=…)) 同款纪律；纯函数用例两种形态都跑。
#[cfg(feature = "requirement-dev")]
#[test]
fn collect_and_render_step_records_aggregates_umbrella_comments() {
    let (store, dir) = temp_store("collect-render");
    let proj = store
        .create_project(
            "八步记录测试",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let sys = Actor::system("board");
    let umbrella = store
        .create_issue(NewIssue {
            title: "项目伞单".into(),
            description: String::new(),
            priority: 1,
            creator: sys.clone(),
            project_id: Some(proj.id),
            origin: Some(TaskOrigin {
                origin_type: "project".into(),
                origin_id: proj.id.to_string(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();

    // 合成多行评论（步骤 1 完成 + 步骤 2 进入）+ 回流 + 后续完成。
    store
        .add_comment(NewComment {
            issue_id: umbrella.id,
            author: sys.clone(),
            content: format!(
                "{}\n{}",
                format_step_line(1, StepAction::Complete, "瞬时识别"),
                format_step_line(2, StepAction::Enter, "发起起草")
            ),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();
    store
        .add_comment(NewComment {
            issue_id: umbrella.id,
            author: sys.clone(),
            content: format_step_line(6, StepAction::Back, "出包失败回流"),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();
    store
        .add_comment(NewComment {
            issue_id: umbrella.id,
            author: sys.clone(),
            content: format_step_line(6, StepAction::Complete, "出包通过"),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();

    let rows = collect_step_records(&store, proj.id);
    assert_eq!(rows.len(), 8);
    assert!(rows[0].entered_at.is_some());
    assert!(rows[0].completed_at.is_some());
    assert_eq!(rows[0].note, "瞬时识别");
    assert!(rows[1].entered_at.is_some());
    assert!(rows[1].completed_at.is_none());
    assert_eq!(rows[1].note, "发起起草");
    assert!(rows[2].entered_at.is_none());
    assert_eq!(rows[5].back_count, 1);
    assert_eq!(rows[5].note, "出包通过");

    // 正常未完成态：缺留痕步骤标「（无留痕）」。
    let md_active = render_step_records_markdown(&rows, "packaging", "active");
    assert!(md_active.contains("| 步骤 1/8 | 需求识别 |"));
    assert!(md_active.contains("| 步骤 8/8 | 验收交付+报告回写 |"));
    assert!(md_active.contains("出包通过（回流 1 次）"));
    assert!(md_active.contains("（无留痕）"));

    // 人工中途收口：停在步骤 2 时，步骤 3..=8 无留痕标「（人工收口跳过）」。
    let md_cut = render_step_records_markdown(&rows, "drafting", "completed");
    assert!(md_cut.contains("（人工收口跳过）"));

    let _ = std::fs::remove_dir_all(&dir);
}
