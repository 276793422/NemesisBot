//! `BoardStore` CRUD / 编号 / 状态机 / 审计测试。

use super::*;
use crate::assignment::{Actor, AssignmentType};
use crate::challenge::REQ_STEP_ORIGIN_TYPE;
use crate::models::{
    ChallengeNudge, CommentType, ExecutionTier, IssueFilter, IssuePatch, IssueStatus, NewComment,
    NewIssue, NewRelayRound, RelayForm, RelayRound, RelayRoundState, priority,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_store(name: &str) -> (BoardStore, PathBuf) {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-storetest-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    (store, dir)
}

fn admin() -> Actor {
    Actor::admin("admin")
}

fn new_issue(title: &str) -> NewIssue {
    NewIssue {
        title: title.to_string(),
        ..NewIssue::default()
    }
}

fn cleanup(dir: &PathBuf) {
    let _ = std::fs::remove_dir_all(dir);
}

// ---------------------------------------------------------------------------
// AC 自动生成（根修，用户裁决：验收标准就应该自动生成）
// ---------------------------------------------------------------------------

#[test]
fn create_issue_generates_bug_form_ac_when_missing() {
    let (store, dir) = temp_store("acgen-bug");
    let issue = store
        .create_issue(NewIssue {
            title: "项目代码无法正确启动，无法看到游戏主界面".to_string(),
            description: "打开就是白屏。你自己试试。".to_string(),
            ..new_issue("x")
        })
        .unwrap();
    let ac = issue
        .acceptance_criteria
        .as_deref()
        .expect("BUG 形态必须自动生成 AC");
    assert!(ac.starts_with("（系统自动生成）"), "{ac}");
    assert!(ac.contains("已被修复并验证"), "{ac}");
    assert!(ac.contains("可重放的客观证据"), "{ac}");
    assert!(ac.contains("仅定位或分析问题不算完成"), "{ac}");
    cleanup(&dir);
}

#[test]
fn create_issue_generates_task_form_ac_when_missing() {
    let (store, dir) = temp_store("acgen-task");
    let issue = store.create_issue(new_issue("上线部署新版网关")).unwrap();
    let ac = issue
        .acceptance_criteria
        .as_deref()
        .expect("任务形态也必须有推导 AC");
    assert!(ac.starts_with("（系统自动生成）"), "{ac}");
    assert!(ac.contains("目标已达成并验证"), "{ac}");
    assert!(ac.contains("仅分析或给出方案不算完成"), "{ac}");
    cleanup(&dir);
}

#[test]
fn create_issue_preserves_explicit_ac() {
    let (store, dir) = temp_store("acgen-explicit");
    let issue = store
        .create_issue(NewIssue {
            title: "实现登录".to_string(),
            acceptance_criteria: Some("必须包含回归测试与 branch 名".to_string()),
            ..new_issue("x")
        })
        .unwrap();
    assert_eq!(
        issue.acceptance_criteria.as_deref(),
        Some("必须包含回归测试与 branch 名"),
        "用户显式 AC 是最大意志，不得被覆盖"
    );
    cleanup(&dir);
}

#[test]
fn create_issue_treats_blank_ac_as_missing() {
    let (store, dir) = temp_store("acgen-blank");
    let issue = store
        .create_issue(NewIssue {
            title: "修复崩溃".to_string(),
            acceptance_criteria: Some("   ".to_string()),
            ..new_issue("x")
        })
        .unwrap();
    let ac = issue
        .acceptance_criteria
        .as_deref()
        .expect("空白 AC 视同缺失");
    assert!(ac.starts_with("（系统自动生成）"), "{ac}");
    cleanup(&dir);
}

#[test]
fn create_issue_skips_ac_gen_for_auxiliary_step_issue() {
    // NB-31 假 FAIL 源头根修（回归钉）：步骤单建单时**不做** ac_gen 自动
    // 推导——「步骤 2/8 方案设计+方案确认」含文档信号词，若自动推导曾套
    // 旧任务模板（「目标已达成并验证」），实现轮尺子就此烧进数据库（NB-23
    // 实锤：误发车评审按它连判假 FAIL）。辅助单是工序挂件，AC 恒 None；
    // 评审侧兜底豁免在渲染层（is_auxiliary 参数）。
    let (store, dir) = temp_store("acgen-aux-step");
    let issue = store
        .create_issue(NewIssue {
            title: "步骤 2/8 方案设计+方案确认".to_string(),
            description: "需求开发流程步骤 2 的进度单（非执行任务）".to_string(),
            origin: Some(crate::models::TaskOrigin {
                origin_type: REQ_STEP_ORIGIN_TYPE.into(),
                origin_id: "project:5:step:2".into(),
                origin_meta: Default::default(),
            }),
            ..new_issue("x")
        })
        .unwrap();
    assert_eq!(
        issue.acceptance_criteria, None,
        "辅助步骤单不得自动生成 AC：{:?}",
        issue.acceptance_criteria
    );
    cleanup(&dir);
}

#[test]
fn create_issue_skips_ac_gen_for_rework_title_issue() {
    // 返工单（无 origin，标题前缀「返工：」识别）同款豁免：返工单的验收
    // 是父单收口差距闭合清单（创建方显式给 AC），自动推导同样不适用。
    let (store, dir) = temp_store("acgen-aux-rework");
    let blank = store
        .create_issue(NewIssue {
            title: "返工：步骤 2/8 方案设计+方案确认（第 1/2 轮）".to_string(),
            ..new_issue("x")
        })
        .unwrap();
    assert_eq!(blank.acceptance_criteria, None, "返工单不得自动生成 AC");
    // 显式 AC（差距闭合清单）不受豁免影响，照常保留。
    let explicit = store
        .create_issue(NewIssue {
            title: "返工：步骤 3/8 验收设计（第 2/2 轮）".to_string(),
            acceptance_criteria: Some("逐条闭合差距并附验证证据".to_string()),
            ..new_issue("x")
        })
        .unwrap();
    assert_eq!(
        explicit.acceptance_criteria.as_deref(),
        Some("逐条闭合差距并附验证证据"),
        "返工单显式 AC 是最大意志"
    );
    cleanup(&dir);
}

#[test]
fn create_issue_skips_ac_gen_for_umbrella_issue() {
    // 伞单（origin_type=project 容器单）同款豁免：伞单无工作语义，它自己
    // 的「验收」= 项目收口聚合评审——带 autoAC 会被 join_project_review_ac
    // 拼进收口标准污染评审（顶层单全集含伞单）。autopilot 等执行单
    // （origin_type 非 project）不在此臂，行为不变。
    let (store, dir) = temp_store("acgen-umbrella");
    let umbrella = store
        .create_issue(NewIssue {
            title: "多功能计算器".to_string(),
            description: "项目容器单".to_string(),
            origin: Some(crate::models::TaskOrigin {
                origin_type: "project".into(),
                origin_id: "project:5".into(),
                origin_meta: Default::default(),
            }),
            ..new_issue("x")
        })
        .unwrap();
    assert_eq!(
        umbrella.acceptance_criteria, None,
        "伞单不得自动生成 AC：{:?}",
        umbrella.acceptance_criteria
    );
    // 普通执行单（无辅助 origin）照常自动生成——豁免面不得扩大化。
    let normal = store
        .create_issue(NewIssue {
            title: "上线部署新版网关".to_string(),
            origin: Some(crate::models::TaskOrigin {
                origin_type: "autopilot".into(),
                origin_id: "ap-1".into(),
                origin_meta: Default::default(),
            }),
            ..new_issue("x")
        })
        .unwrap();
    let ac = normal
        .acceptance_criteria
        .as_deref()
        .expect("执行单仍须自动生成 AC");
    assert!(ac.contains("目标已达成并验证"), "{ac}");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 交付证据契约：AC 含 file: 类锚点 → requires_evidence
// 建单自动置位（谓词 = has_file_anchor 单一权威定义；评审门消费面在
// board_review）。content-regex/exec 锚点与无锚点不置位（re: 锚点核的是
// 交付文本非文件产物，exec: 由锚点执行闸自行保证）。
// checkpoint-git 关（纯 cfg 旗标，nemesisbot 穿透）时自动置位跳过——
// 置位断言测试随门编译（crate 单测不带 feature = 跳过；workspace 全量
// feature 统一后照常跑到）。
// ---------------------------------------------------------------------------

#[cfg(feature = "checkpoint-git")]
#[test]
fn create_issue_file_anchor_ac_auto_sets_requires_evidence() {
    let (store, dir) = temp_store("evidence-file-anchor");
    // 三种 file: 形态各自置位。
    for (tag, ac) in [
        ("exists", "[CHECK] file:src/main.rs exists"),
        ("re", "[CHECK] file:src/main.rs re:fn main"),
        ("contains", "[CHECK] file:README.md contains:安装"),
    ] {
        let issue = store
            .create_issue(NewIssue {
                title: format!("带文件锚点的单 {tag}"),
                acceptance_criteria: Some(ac.to_string()),
                ..new_issue("x")
            })
            .unwrap();
        assert!(
            issue.requires_evidence,
            "file:{tag} 锚点必须自动置位 requires_evidence"
        );
    }
    cleanup(&dir);
}

#[test]
fn create_issue_non_file_anchor_ac_keeps_requires_evidence_false() {
    let (store, dir) = temp_store("evidence-non-file");
    for (tag, ac) in [
        ("plain", "构建通过且测试全绿"),
        ("content-regex", "正常交付\n[CHECK] re:DELIVERY_MARK_42"),
        ("exec", "命令自证\n[CHECK] exec:cargo test"),
    ] {
        let issue = store
            .create_issue(NewIssue {
                title: format!("非文件锚点的单 {tag}"),
                acceptance_criteria: Some(ac.to_string()),
                ..new_issue("x")
            })
            .unwrap();
        assert!(
            !issue.requires_evidence,
            "{tag} 形态不得置位 requires_evidence"
        );
    }
    // 自动生成 AC（无锚点）同样不置位。
    let issue = store
        .create_issue(new_issue("项目代码无法正确启动，无法看到游戏主界面"))
        .unwrap();
    assert!(!issue.requires_evidence, "自动生成 AC 无文件锚点 = 不置位");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 编号 + 创建
// ---------------------------------------------------------------------------

#[test]
fn test_create_assigns_sequential_numbers() {
    let (store, dir) = temp_store("numbering");
    let a = store.create_issue(new_issue("任务一")).unwrap();
    let b = store.create_issue(new_issue("任务二")).unwrap();
    assert_eq!(a.number, "NB-1");
    assert_eq!(b.number, "NB-2");
    assert_eq!(a.status, IssueStatus::Backlog);
    assert_eq!(a.creator, admin());
    // 位置默认按创建序，先建在前。
    assert!(a.position < b.position);
    cleanup(&dir);
}

#[test]
fn test_create_rejects_empty_title() {
    let (store, dir) = temp_store("empty-title");
    assert!(store.create_issue(new_issue("   ")).is_err());
    cleanup(&dir);
}

#[test]
fn test_create_with_assignee_requires_assignee_id() {
    let (store, dir) = temp_store("assignee-id-required");
    let mut ni = new_issue("缺 id");
    ni.assignee = Some(AssignmentType::Worker);
    ni.assignee_id = None;
    assert!(store.create_issue(ni).is_err());
    cleanup(&dir);
}

#[test]
fn test_create_subscribes_creator_and_assignee() {
    let (store, dir) = temp_store("create-subscribers");
    let mut ni = new_issue("带指派");
    ni.assignee = Some(AssignmentType::ManagerSelf);
    ni.assignee_id = Some("node-a".into());
    let issue = store.create_issue(ni).unwrap();
    let subs = store.list_subscribers(issue.id).unwrap();
    assert!(
        subs.iter()
            .any(|s| s.subscriber == admin() && s.reason == "creator")
    );
    assert!(subs
        .iter()
        .any(|s| s.subscriber == Actor::new("manager_self", "node-a")
            && s.reason == "assignee"));
    // 创建活动 + 指派活动。
    let acts = store.list_activity(issue.id).unwrap();
    assert!(acts.iter().any(|a| a.action == "created"));
    assert!(acts.iter().any(|a| a.action == "assigned"));
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 读取 / 过滤
// ---------------------------------------------------------------------------

#[test]
fn test_get_by_id_and_number_and_missing() {
    let (store, dir) = temp_store("get");
    let a = store.create_issue(new_issue("查询")).unwrap();
    assert_eq!(store.get_issue(a.id).unwrap().title, "查询");
    assert_eq!(store.get_issue_by_number("NB-1").unwrap().id, a.id);
    assert!(store.get_issue(9999).is_err());
    assert!(store.get_issue_by_number("NB-999").is_err());
    cleanup(&dir);
}

#[test]
fn test_list_filters() {
    let (store, dir) = temp_store("filters");
    let proj = store
        .create_project(
            "P",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    let mut assigned = new_issue("被指派的");
    assigned.assignee = Some(AssignmentType::Worker);
    assigned.assignee_id = Some("w1".into());
    assigned.priority = priority::URGENT;
    assigned.project_id = Some(proj.id);
    let a = store.create_issue(assigned).unwrap();

    let mut other = new_issue("搜索关键词长颈鹿");
    other.project_id = Some(proj.id);
    let b = store.create_issue(other).unwrap();
    let c = store.create_issue(new_issue("无项目")).unwrap();

    // status 过滤。
    let all = store.list_issues(&IssueFilter::default()).unwrap();
    assert_eq!(all.len(), 3);
    let backlog = store
        .list_issues(&IssueFilter {
            status: Some(IssueStatus::Backlog),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(backlog.len(), 3);

    // assignee 过滤。
    let by_assignee = store
        .list_issues(&IssueFilter {
            assignee: Some((AssignmentType::Worker, "w1".into())),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_assignee.len(), 1);
    assert_eq!(by_assignee[0].id, a.id);

    // project 过滤。
    let by_proj = store
        .list_issues(&IssueFilter {
            project_id: Some(proj.id),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_proj.len(), 2);

    // priority 过滤。
    let by_pri = store
        .list_issues(&IssueFilter {
            priority: Some(priority::URGENT),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_pri.len(), 1);

    // query 子串：标题 + 编号（大小写不敏感走 LIKE，%q%）。
    let by_title = store
        .list_issues(&IssueFilter {
            query: Some("长颈鹿".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_title.len(), 1);
    assert_eq!(by_title[0].id, b.id);
    let by_number = store
        .list_issues(&IssueFilter {
            query: Some("nb-3".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_number.len(), 1);
    assert_eq!(by_number[0].id, c.id);
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 更新 patch
// ---------------------------------------------------------------------------

#[test]
fn test_update_issue_records_changed_fields() {
    let (store, dir) = temp_store("update");
    let a = store.create_issue(new_issue("原题")).unwrap();

    // 无字段变化 → 不写 updated 活动。
    let patch = IssuePatch {
        title: Some("原题".into()),
        ..Default::default()
    };
    store.update_issue(a.id, &patch, &admin()).unwrap();
    let acts0 = store.list_activity(a.id).unwrap();
    assert!(!acts0.iter().any(|x| x.action == "updated"));

    let patch = IssuePatch {
        title: Some("新题".into()),
        priority: Some(priority::HIGH),
        ..Default::default()
    };
    let updated = store.update_issue(a.id, &patch, &admin()).unwrap();
    assert_eq!(updated.title, "新题");
    assert_eq!(updated.priority, priority::HIGH);
    let acts = store.list_activity(a.id).unwrap();
    let upd = acts
        .iter()
        .find(|x| x.action == "updated")
        .expect("updated activity missing");
    let details = upd.details.as_deref().unwrap();
    assert!(details.contains("title"), "{details}");
    assert!(details.contains("priority"), "{details}");
    cleanup(&dir);
}

#[test]
fn test_update_missing_issue_errors() {
    let (store, dir) = temp_store("update-missing");
    assert!(
        store
            .update_issue(123, &IssuePatch::default(), &admin())
            .is_err()
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 状态机转移
// ---------------------------------------------------------------------------

#[test]
fn test_transition_legal_and_audited() {
    let (store, dir) = temp_store("transition");
    let a = store.create_issue(new_issue("流转")).unwrap();
    let moved = store
        .transition_issue(a.id, IssueStatus::InProgress, &admin())
        .unwrap();
    assert_eq!(moved.status, IssueStatus::InProgress);

    // status_change 评论 + activity。
    let comments = store.list_comments(a.id).unwrap();
    let sc = comments
        .iter()
        .find(|c| c.ctype == CommentType::StatusChange)
        .expect("status_change comment missing");
    assert!(sc.content.contains("backlog"));
    assert!(sc.content.contains("in_progress"));
    let acts = store.list_activity(a.id).unwrap();
    assert!(acts.iter().any(|x| x.action == "status_changed"));
    cleanup(&dir);
}

#[test]
fn test_transition_illegal_rejected_and_state_unchanged() {
    let (store, dir) = temp_store("transition-illegal");
    let a = store.create_issue(new_issue("跳级")).unwrap();
    // backlog → in_review 非法。
    let err = store
        .transition_issue(a.id, IssueStatus::InReview, &admin())
        .unwrap_err();
    assert!(err.contains("非法状态转移"), "{err}");
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Backlog);
    cleanup(&dir);
}

#[test]
fn test_terminal_state_cannot_leave() {
    let (store, dir) = temp_store("terminal");
    let a = store.create_issue(new_issue("终态")).unwrap();
    store
        .transition_issue(a.id, IssueStatus::Done, &admin())
        .unwrap();
    let err = store
        .transition_issue(a.id, IssueStatus::InProgress, &admin())
        .unwrap_err();
    assert!(err.contains("非法状态转移"), "{err}");
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Done);
    cleanup(&dir);
}

#[test]
fn test_self_transition_rejected() {
    let (store, dir) = temp_store("self-transition");
    let a = store.create_issue(new_issue("原地")).unwrap();
    let err = store
        .transition_issue(a.id, IssueStatus::Backlog, &admin())
        .unwrap_err();
    assert!(err.contains("已处于"), "{err}");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// reopen（发现④）：cancelled 唯一终态出口
// ---------------------------------------------------------------------------

#[test]
fn test_reopen_happy_path_audited() {
    let (store, dir) = temp_store("reopen-happy");
    let a = store.create_issue(new_issue("中断恢复")).unwrap();
    store
        .transition_issue(a.id, IssueStatus::Todo, &admin())
        .unwrap();
    store
        .transition_issue(a.id, IssueStatus::Cancelled, &admin())
        .unwrap();

    let reopened = store.reopen_issue(a.id, &admin()).unwrap();
    assert_eq!(reopened.status, IssueStatus::Backlog);

    // 状态机自带 status_change 评论（cancelled → backlog）+ 审计系统评论
    //（谁 + reopen）。
    let comments = store.list_comments(a.id).unwrap();
    assert!(comments.iter().any(|c| {
        c.ctype == CommentType::StatusChange
            && c.content.contains("cancelled")
            && c.content.contains("backlog")
    }));
    let audit = comments
        .iter()
        .find(|c| c.ctype == CommentType::System && c.content.contains("reopen"))
        .expect("reopen 审计评论缺失");
    assert!(audit.content.contains("admin/admin"), "{audit:?}",);

    // reopen 后可正常重新流转（重派闸 has_active_dispatch 在 web 层，此处
    // 验证状态机不再卡死）。
    let t = store
        .transition_issue(a.id, IssueStatus::Todo, &admin())
        .unwrap();
    assert_eq!(t.status, IssueStatus::Todo);
    cleanup(&dir);
}

#[test]
fn test_reopen_rejects_non_cancelled_source() {
    let (store, dir) = temp_store("reopen-reject");
    let a = store.create_issue(new_issue("非取消单")).unwrap();
    let err = store.reopen_issue(a.id, &admin()).unwrap_err();
    assert!(err.contains("只有已取消"), "{err}");
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Backlog);

    // done 也不可走 reopen（另一语义，本轮不做）。
    store
        .transition_issue(a.id, IssueStatus::Cancelled, &admin())
        .unwrap();
    store.reopen_issue(a.id, &admin()).unwrap();
    store
        .transition_issue(a.id, IssueStatus::Done, &admin())
        .unwrap();
    let err = store.reopen_issue(a.id, &admin()).unwrap_err();
    assert!(err.contains("只有已取消"), "{err}");
    cleanup(&dir);
}

#[test]
fn test_reopen_clears_hidden_flag() {
    let (store, dir) = temp_store("reopen-hidden");
    let a = store.create_issue(new_issue("被清理的取消单")).unwrap();
    store
        .transition_issue(a.id, IssueStatus::Cancelled, &admin())
        .unwrap();
    let hidden = store.bulk_archive_cancelled(&[a.id], &admin()).unwrap();
    assert!(hidden[0].hidden);

    let reopened = store.reopen_issue(a.id, &admin()).unwrap();
    assert_eq!(reopened.status, IssueStatus::Backlog);
    assert!(
        !reopened.hidden,
        "reopen 必须解除 hidden（单子已复活必须可见）"
    );
    cleanup(&dir);
}

#[test]
fn test_reopen_missing_issue_errors() {
    let (store, dir) = temp_store("reopen-missing");
    let err = store.reopen_issue(999_999, &admin()).unwrap_err();
    assert!(err.contains("not found"), "{err}");
    cleanup(&dir);
}

// 派发送达失败状态回退（rollback_dispatch_failure）。
#[test]
fn test_rollback_dispatch_failure_restores_prev_state() {
    let (store, dir) = temp_store("rollback-dispatch");
    let a = store.create_issue(new_issue("送达失败回退")).unwrap();
    // 模拟派发推进：Backlog → InProgress + 指派回填。
    store
        .transition_issue(a.id, IssueStatus::InProgress, &admin())
        .unwrap();
    store
        .assign_issue(
            a.id,
            Some(AssignmentType::Worker),
            Some("node-x".into()),
            &admin(),
        )
        .unwrap();

    // 正常回退：当前 InProgress 且派发前是 Backlog → 状态/指派恢复 + 审计。
    let rolled = store
        .rollback_dispatch_failure(a.id, IssueStatus::Backlog, None, None, &admin())
        .unwrap();
    assert!(rolled, "守卫应放行正常回退");
    let after = store.get_issue(a.id).unwrap();
    assert_eq!(after.status, IssueStatus::Backlog);
    assert_eq!(after.assignee, None);
    assert_eq!(after.assignee_id, None);
    let act = store.list_activity(a.id).unwrap();
    let rb = act
        .iter()
        .find(|x| x.action == "dispatch_rolled_back")
        .expect("回退审计缺失");
    assert!(rb.details.as_deref().unwrap_or("").contains("in_progress"));

    // 指派恢复带值：prev 指派非空时原样恢复。
    store
        .transition_issue(a.id, IssueStatus::InProgress, &admin())
        .unwrap();
    let rolled2 = store
        .rollback_dispatch_failure(
            a.id,
            IssueStatus::Todo,
            Some(AssignmentType::Worker),
            Some("node-old".into()),
            &admin(),
        )
        .unwrap();
    assert!(rolled2);
    let after2 = store.get_issue(a.id).unwrap();
    assert_eq!(after2.status, IssueStatus::Todo);
    assert_eq!(after2.assignee_id.as_deref(), Some("node-old"));
    cleanup(&dir);
}

#[test]
fn test_rollback_dispatch_failure_guard_yields() {
    let (store, dir) = temp_store("rollback-guard");
    let a = store.create_issue(new_issue("回退守卫")).unwrap();

    // 守卫①：当前不是 in_progress（从未推进/已被人工挪走）→ 让位。
    let r1 = store
        .rollback_dispatch_failure(a.id, IssueStatus::Backlog, None, None, &admin())
        .unwrap();
    assert!(!r1, "非 in_progress 不得回退");
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Backlog);

    // 守卫②：派发前已是 in_progress（重派/二次派发场景）→ 不回退。
    store
        .transition_issue(a.id, IssueStatus::InProgress, &admin())
        .unwrap();
    let r2 = store
        .rollback_dispatch_failure(a.id, IssueStatus::InProgress, None, None, &admin())
        .unwrap();
    assert!(!r2, "派发前即 in_progress 不得回退");
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::InProgress
    );

    // 守卫③（让位竞态）：回退与人工转移竞速——人工先取消后，守卫看到
    // 非 in_progress → Ok(false)，人工取消不被覆盖（回退绝不复活取消单）。
    store
        .transition_issue(a.id, IssueStatus::Cancelled, &admin())
        .unwrap();
    let r3 = store
        .rollback_dispatch_failure(a.id, IssueStatus::Backlog, None, None, &admin())
        .unwrap();
    assert!(!r3);
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::Cancelled
    );

    // 不存在的单：诚实报错（与 reopen 同形态）。
    let err = store
        .rollback_dispatch_failure(999_999, IssueStatus::Backlog, None, None, &admin())
        .unwrap_err();
    assert!(err.contains("not found"), "{err}");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 指派
// ---------------------------------------------------------------------------

#[test]
fn test_assign_and_unassign() {
    let (store, dir) = temp_store("assign");
    let a = store.create_issue(new_issue("派活")).unwrap();
    assert!(a.assignee.is_none());

    let b = store
        .assign_issue(
            a.id,
            Some(AssignmentType::Worker),
            Some("node-b".into()),
            &admin(),
        )
        .unwrap();
    assert_eq!(b.assignee, Some(AssignmentType::Worker));
    assert_eq!(b.assignee_id.as_deref(), Some("node-b"));
    assert!(
        store
            .list_subscribers(a.id)
            .unwrap()
            .iter()
            .any(|s| s.subscriber == Actor::new("worker", "node-b"))
    );

    // 清空：两侧都必须是 None。
    let c = store.assign_issue(a.id, None, None, &admin()).unwrap();
    assert!(c.assignee.is_none());
    cleanup(&dir);
}

#[test]
fn test_assign_validation_errors() {
    let (store, dir) = temp_store("assign-invalid");
    let a = store.create_issue(new_issue("校验")).unwrap();
    // 有 type 无 id。
    assert!(
        store
            .assign_issue(a.id, Some(AssignmentType::Worker), None, &admin())
            .is_err()
    );
    // 空串 id。
    assert!(
        store
            .assign_issue(
                a.id,
                Some(AssignmentType::Worker),
                Some("  ".into()),
                &admin()
            )
            .is_err()
    );
    // 只给 id 不给 type。
    assert!(
        store
            .assign_issue(a.id, None, Some("w".into()), &admin())
            .is_err()
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 评论
// ---------------------------------------------------------------------------

#[test]
fn test_comments_thread_and_subscribe() {
    let (store, dir) = temp_store("comments");
    let a = store.create_issue(new_issue("讨论")).unwrap();
    let c1 = store
        .add_comment(NewComment {
            issue_id: a.id,
            author: Actor::admin("alice"),
            content: "第一层".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    let c2 = store
        .add_comment(NewComment {
            issue_id: a.id,
            author: Actor::agent("mgr"),
            content: "回复".into(),
            parent_id: Some(c1.id),
            ctype: CommentType::Comment,
        })
        .unwrap();

    let list = store.list_comments(a.id).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, c1.id);
    assert_eq!(list[1].id, c2.id);
    assert_eq!(list[1].parent_id, Some(c1.id));
    assert_eq!(list[1].ctype, CommentType::Comment);

    // 作者自动订阅。
    let subs = store.list_subscribers(a.id).unwrap();
    assert!(subs.iter().any(|s| s.subscriber == Actor::admin("alice")));
    assert!(subs.iter().any(|s| s.subscriber == Actor::agent("mgr")));

    // 空内容 / 不存在 issue 拒绝。
    assert!(
        store
            .add_comment(NewComment {
                issue_id: a.id,
                author: admin(),
                content: "  ".into(),
                parent_id: None,
                ctype: CommentType::Comment,
            })
            .is_err()
    );
    assert!(
        store
            .add_comment(NewComment {
                issue_id: 9999,
                author: admin(),
                content: "x".into(),
                parent_id: None,
                ctype: CommentType::Comment,
            })
            .is_err()
    );
    cleanup(&dir);
}

#[test]
fn test_comment_parent_endpoint_validated() {
    let (store, dir) = temp_store("comment_parent_gate");
    let a = store.create_issue(new_issue("甲单")).unwrap();
    let b = store.create_issue(new_issue("乙单")).unwrap();
    let root = store
        .add_comment(NewComment {
            issue_id: a.id,
            author: admin(),
            content: "根评论".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    // 同单合法父：OK（一层线程既有语义）。
    let reply = store
        .add_comment(NewComment {
            issue_id: a.id,
            author: Actor::agent("mgr"),
            content: "合法回复".into(),
            parent_id: Some(root.id),
            ctype: CommentType::Comment,
        })
        .unwrap();
    assert_eq!(reply.parent_id, Some(root.id));

    // 悬空父（不存在的评论 id）：拒绝（此前静默入库 → 前端 repliesOf
    // 按本单列表过滤后回复不可见）。
    let err = store
        .add_comment(NewComment {
            issue_id: a.id,
            author: admin(),
            content: "悬空回复".into(),
            parent_id: Some(999_999),
            ctype: CommentType::Comment,
        })
        .unwrap_err();
    assert!(
        err.contains("parent comment 999999 not found"),
        "got: {err}"
    );

    // 跨单父（乙单引用甲单的评论）：拒绝。
    let err = store
        .add_comment(NewComment {
            issue_id: b.id,
            author: admin(),
            content: "跨单回复".into(),
            parent_id: Some(root.id),
            ctype: CommentType::Comment,
        })
        .unwrap_err();
    assert!(err.contains("belongs to issue"), "got: {err}");

    // 系统回复链（feedback 终判 ack 形态）不受影响：同单 Some 父照常入库。
    let sys_reply = store
        .add_comment(NewComment {
            issue_id: a.id,
            author: Actor::system("final-verdict"),
            content: "终判 ack".into(),
            parent_id: Some(reply.id),
            ctype: CommentType::System,
        })
        .unwrap();
    assert_eq!(sys_reply.parent_id, Some(reply.id));
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 订阅
// ---------------------------------------------------------------------------

#[test]
fn test_subscribe_idempotent_unsubscribe_silent() {
    let (store, dir) = temp_store("subscribe");
    let a = store.create_issue(new_issue("订阅")).unwrap();
    let who = Actor::admin("bob");
    store.subscribe(a.id, &who, "manual").unwrap();
    store.subscribe(a.id, &who, "manual-again").unwrap(); // 幂等覆盖
    let subs = store.list_subscribers(a.id).unwrap();
    assert_eq!(subs.iter().filter(|s| s.subscriber == who).count(), 1);
    // 创建者（admin/admin）也在订阅列表且按 subscriber_id 排序在前，
    // 按 who 精确取行断言 reason 覆盖（不能索引 [0]）。
    let bob_row = subs
        .iter()
        .find(|s| s.subscriber == who)
        .expect("bob subscribed");
    assert_eq!(bob_row.reason, "manual-again");

    store.unsubscribe(a.id, &who).unwrap();
    store.unsubscribe(a.id, &who).unwrap(); // 重复退订静默成功
    // 退订只移除 bob 自己；create_issue 自动加的创建者订阅不受影响。
    let subs = store.list_subscribers(a.id).unwrap();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].subscriber, admin());
    assert_eq!(subs[0].reason, "creator");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 项目 / 附件 / 统计
// ---------------------------------------------------------------------------

#[test]
fn test_projects_crud() {
    let (store, dir) = temp_store("projects");
    assert!(store.list_projects().unwrap().is_empty());
    let p = store
        .create_project(
            "主项目",
            "描述",
            Some(&admin()),
            "🚀",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(p.name, "主项目");
    assert_eq!(p.lead, Some(admin()));
    // 重名拒绝。
    assert!(
        store
            .create_project(
                "主项目",
                "",
                None,
                "",
                "",
                None,
                None,
                crate::PROJECT_TYPE_PROJECT_DEV
            )
            .is_err()
    );
    // 空名拒绝。
    assert!(
        store
            .create_project(
                "  ",
                "",
                None,
                "",
                "",
                None,
                None,
                crate::PROJECT_TYPE_PROJECT_DEV
            )
            .is_err()
    );
    assert_eq!(store.get_project(p.id).unwrap().icon, "🚀");
    assert_eq!(store.list_projects().unwrap().len(), 1);
    assert!(store.get_project(999).is_err());
    cleanup(&dir);
}

#[test]
fn test_attachments() {
    let (store, dir) = temp_store("attachments");
    let a = store.create_issue(new_issue("带附件")).unwrap();
    let att = store
        .add_attachment(a.id, "log.txt", "/tmp/logs/log.txt", 42)
        .unwrap();
    assert_eq!(att.filename, "log.txt");
    let list = store.list_attachments(a.id).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].storage_path, "/tmp/logs/log.txt");
    cleanup(&dir);
}

#[test]
fn test_count_by_status() {
    let (store, dir) = temp_store("count");
    let a = store.create_issue(new_issue("一")).unwrap();
    store.create_issue(new_issue("二")).unwrap();
    store
        .transition_issue(a.id, IssueStatus::Done, &admin())
        .unwrap();
    let counts = store.count_by_status().unwrap();
    assert!(counts.contains(&(IssueStatus::Backlog, 1)));
    assert!(counts.contains(&(IssueStatus::Done, 1)));
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 持久化（重开同库数据还在）
// ---------------------------------------------------------------------------

#[test]
fn test_reopen_preserves_data() {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-storetest-{}-reopen-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let db = dir.join("board.db");
    let a = {
        let store = BoardStore::open(&db, "NB").unwrap();
        let a = store.create_issue(new_issue("跨会话")).unwrap();
        store
            .transition_issue(a.id, IssueStatus::InProgress, &admin())
            .unwrap();
        a
    };
    // 重开：编号 counter 延续（下一个是），状态保留。
    let store2 = BoardStore::open(&db, "NB").unwrap();
    assert_eq!(
        store2.get_issue(a.id).unwrap().status,
        IssueStatus::InProgress
    );
    let b = store2.create_issue(new_issue("续")).unwrap();
    assert_eq!(b.number, "NB-2");
    let _ = std::fs::remove_dir_all(&dir);
}

// -- 派发（issue_dispatch 表 CRUD + 幂等终结）--

use crate::models::dispatch_state;

#[test]
fn test_dispatch_crud_lifecycle() {
    let (store, dir) = temp_store("dispatch-crud");
    let issue = store.create_issue(new_issue("派发链路")).unwrap();

    // 未派发时无 active。
    assert!(!store.has_active_dispatch(issue.id).unwrap());
    assert!(store.get_dispatch("no-such-task").unwrap().is_none());
    assert!(store.list_dispatches(issue.id).unwrap().is_empty());

    // 登记 → active + 记录可查 + 派发活动写入。
    store
        .insert_dispatch("task-1", issue.id, "node-b", &admin())
        .unwrap();
    assert!(store.has_active_dispatch(issue.id).unwrap());
    let rec = store.get_dispatch("task-1").unwrap().expect("record");
    assert_eq!(rec.issue_id, issue.id);
    assert_eq!(rec.worker_id, "node-b");
    assert_eq!(rec.state, dispatch_state::DISPATCHED);
    assert!(rec.completed_at.is_none());
    let acts = store.list_activity(issue.id).unwrap();
    assert!(
        acts.iter()
            .any(|a| a.action == "dispatched"
                && a.details.as_deref().unwrap_or("").contains("task-1"))
    );

    // 历史列表。
    store
        .insert_dispatch("task-2", issue.id, "node-c", &admin())
        .unwrap();
    let history = store.list_dispatches(issue.id).unwrap();
    assert_eq!(history.len(), 2);

    // 终结 task-1（done）→ 幂等语义：首次 true，重复 false。
    assert!(
        store
            .finish_dispatch("task-1", dispatch_state::DONE)
            .unwrap()
    );
    assert!(
        !store
            .finish_dispatch("task-1", dispatch_state::DONE)
            .unwrap()
    );
    let rec = store.get_dispatch("task-1").unwrap().unwrap();
    assert_eq!(rec.state, dispatch_state::DONE);
    assert!(rec.completed_at.is_some());

    // 终结 task-2（failed）→ 无 active（task-1 已终态不计）。
    assert!(
        store
            .finish_dispatch("task-2", dispatch_state::FAILED)
            .unwrap()
    );
    assert!(!store.has_active_dispatch(issue.id).unwrap());

    // 非法终态拒绝。
    assert!(store.finish_dispatch("task-1", "cancelled").is_err());

    // 原子占用闸（BUG-2）：同 issue 已有在途派发 → 二次 claim 返回
    // Ok(None)（不写行、不报错）——多触发源并发派发的统一拒绝语义。
    // （上一节已把 task-1/task-2 都终结，这里先重新 seed 一行 active。）
    store
        .insert_dispatch("task-1c", issue.id, "node-b", &admin())
        .unwrap();
    assert!(
        store
            .try_claim_dispatch("task-1b", issue.id, "node-d", &admin())
            .unwrap()
            .is_none()
    );
    assert!(store.get_dispatch("task-1b").unwrap().is_none());
    // 无在途 → claim 放行（a：代际号 = 既有行数；本 issue 此前
    // task-1/task-2/task-1c 三行 → 本次为第 4 行，generation = 3）。
    store
        .finish_dispatch("task-1c", dispatch_state::FAILED)
        .unwrap();
    assert_eq!(
        store
            .try_claim_dispatch("task-1d", issue.id, "node-d", &admin())
            .unwrap(),
        Some(3)
    );
    let rec = store.get_dispatch("task-1d").unwrap().unwrap();
    assert_eq!(rec.generation, 3);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_dispatch_outcome_columns_coalesce_and_roundtrip() {
    // 批4-1 结构化落列（v31）：fail_class / gap_kind / gaps_json 三列
    // 独立写入——COALESCE None=不动该列（worker 写回面只管 fail_class、
    // 评审面只管 gap_kind/gaps_json，两写入面分列互不覆盖）+ round-trip
    //（SELECT 读取还原 Option 字段 + 重开库持久化）。
    let (store, dir) = temp_store("dispatch-outcome-cols");
    let issue = store.create_issue(new_issue("结构化列")).unwrap();
    store
        .insert_dispatch("task-o1", issue.id, "node-b", &admin())
        .unwrap();

    // 全 None = 三列不动（保持 NULL）。
    store
        .set_dispatch_outcome("task-o1", None, None, None)
        .unwrap();
    let rec = store.get_dispatch("task-o1").unwrap().unwrap();
    assert!(
        rec.fail_class.is_none() && rec.gap_kind.is_none() && rec.gaps_json.is_none(),
        "全 None 写入不动任何列"
    );

    // worker 写回面：只落 fail_class，另两列不动。
    store
        .set_dispatch_outcome("task-o1", Some("llm_timeout"), None, None)
        .unwrap();
    let rec = store.get_dispatch("task-o1").unwrap().unwrap();
    assert_eq!(rec.fail_class.as_deref(), Some("llm_timeout"));
    assert!(rec.gap_kind.is_none() && rec.gaps_json.is_none());

    // 评审面：只落 gap_kind/gaps_json——fail_class 保留不被 NULL 覆盖。
    store
        .set_dispatch_outcome(
            "task-o1",
            None,
            Some("evidence_missing"),
            Some(r#"[{"id":"G1","text":"缺验收证据"}]"#),
        )
        .unwrap();
    let rec = store.get_dispatch("task-o1").unwrap().unwrap();
    assert_eq!(
        rec.fail_class.as_deref(),
        Some("llm_timeout"),
        "列分权：评审面 NULL 不覆盖 worker 列"
    );
    assert_eq!(rec.gap_kind.as_deref(), Some("evidence_missing"));
    let items: Vec<crate::LedgerItem> =
        serde_json::from_str(rec.gaps_json.as_deref().unwrap()).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "G1");
    assert_eq!(items[0].text, "缺验收证据");

    // 重开库 round-trip（持久化面）。
    drop(store);
    let store2 = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let rec = store2.get_dispatch("task-o1").unwrap().unwrap();
    assert_eq!(rec.fail_class.as_deref(), Some("llm_timeout"));
    assert_eq!(rec.gap_kind.as_deref(), Some("evidence_missing"));
    assert!(rec.gaps_json.is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

/// 批4-4 挑战入口关闭记录入表（v32 评论去 IPC 化）：close（set-or-keep
/// 首关锚）/ 读 / 清 / 清后重开 + 重开库持久化。关闭锚以**首次**关闭
/// 为准——重复收口不改锚（锚漂移会让「intent 变化重开」判据失真）。
#[test]
fn test_challenge_gate_close_is_set_or_keep_read_clear_and_persist() {
    let (store, dir) = temp_store("challenge-gate");
    let issue = store.create_issue(new_issue("入口关闭记录")).unwrap();

    // 无记录 = 入口开放。
    assert!(store.challenge_gate_of(issue.id).unwrap().is_none());

    // 首次关闭：just_closed=true，字段 round-trip。
    let (gate, just_closed) = store.close_challenge_gate(issue.id, "intent-a", 2).unwrap();
    assert!(just_closed, "首次关闭");
    assert_eq!(gate.issue_id, issue.id);
    assert_eq!(gate.intent_hash, "intent-a");
    assert_eq!(gate.chains, 2);
    assert!(gate.closed_at > 0);

    // 重复关闭（不同 intent / 链数）= 不动，锚保持首次值。
    let (again, just_closed) = store.close_challenge_gate(issue.id, "intent-b", 3).unwrap();
    assert!(!just_closed, "重复收口不是首关");
    assert_eq!(again, gate, "set-or-keep：锚/链数/关闭时刻全部不改");

    // 读取面返回同一记录。
    assert_eq!(store.challenge_gate_of(issue.id).unwrap(), Some(gate));

    // 清账 = 重开；再清幂等（无记录 = false）。
    assert!(store.clear_challenge_gate(issue.id).unwrap());
    assert!(store.challenge_gate_of(issue.id).unwrap().is_none());
    assert!(!store.clear_challenge_gate(issue.id).unwrap());

    // 清后重开 = 新锚（intent 变化后再次达上限是新的一轮关闭）。
    let (reopened, just_closed) = store.close_challenge_gate(issue.id, "intent-b", 3).unwrap();
    assert!(just_closed);
    assert_eq!(reopened.intent_hash, "intent-b");
    assert_eq!(reopened.chains, 3);

    // 重开库 round-trip（持久化面）。
    drop(store);
    let store2 = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    assert_eq!(store2.challenge_gate_of(issue.id).unwrap(), Some(reopened));

    let _ = std::fs::remove_dir_all(&dir);
}

/// 系统评论夹具（接力 / 诱导镜像评论同款作者与类型）。
fn system_comment(issue_id: i64, content: &str) -> NewComment {
    NewComment {
        issue_id,
        author: Actor::system("board-review"),
        content: content.to_string(),
        parent_id: None,
        ctype: CommentType::System,
    }
}

fn relay_round(issue_id: i64, form: RelayForm, self_round: u32) -> NewRelayRound {
    NewRelayRound {
        issue_id,
        form,
        upstream: "node-b".to_string(),
        target: if form == RelayForm::SelfRelay {
            "node-b".to_string()
        } else {
            "node-c".to_string()
        },
        self_round,
    }
}

/// 批4-5 接力轮次入表（v33 评论去 IPC 化）：开轮（行 + 镜像评论同一事务、
/// 开轮时点 = 评论时点）/ 列举（id 升序 = 开轮时序）/ 闭合（只收终态、
/// `WHERE state='open'` 原子占轮、重复闭合返 None 且不落评论）/ 重开库
/// 持久化。
#[test]
fn test_relay_round_open_list_close_and_persist() {
    let (store, dir) = temp_store("relay-round");
    let issue = store.create_issue(new_issue("接力确认")).unwrap();

    // 无轮次。
    assert!(store.list_relay_rounds(issue.id).unwrap().is_empty());

    // 空镜像评论拒绝（与 add_comment 同款校验）。
    assert!(
        store
            .open_relay_round(
                &relay_round(issue.id, RelayForm::Handoff, 0),
                system_comment(issue.id, "  ")
            )
            .is_err()
    );
    assert!(store.list_relay_rounds(issue.id).unwrap().is_empty());

    let (r1, c1) = store
        .open_relay_round(
            &relay_round(issue.id, RelayForm::SelfRelay, 1),
            system_comment(issue.id, "🔀 自继续"),
        )
        .unwrap();
    assert_eq!(r1.state, RelayRoundState::Open);
    assert_eq!(r1.form, RelayForm::SelfRelay);
    assert_eq!(
        (r1.upstream.as_str(), r1.target.as_str()),
        ("node-b", "node-b")
    );
    assert_eq!(r1.self_round, 1);
    assert_eq!(r1.anchor_comment_id, c1.id, "锚 = 镜像评论 id");
    assert_eq!(r1.created_at, c1.created_at, "开轮时点 = 镜像评论时点");
    assert!(r1.closed_at.is_none());

    let (r2, _) = store
        .open_relay_round(
            &relay_round(issue.id, RelayForm::Handoff, 0),
            system_comment(issue.id, "🔀 换人接力"),
        )
        .unwrap();
    assert_eq!(
        store.list_relay_rounds(issue.id).unwrap(),
        vec![r1.clone(), r2.clone()],
        "id 升序 = 开轮时序"
    );

    // 闭合只收终态。
    assert!(
        store
            .close_relay_round(r2.id, RelayRoundState::Open, system_comment(issue.id, "x"))
            .is_err()
    );

    // 首次闭合：行转终态 + 镜像评论落库。
    let comments_before = store.list_comments(issue.id).unwrap().len();
    let closed = store
        .close_relay_round(
            r2.id,
            RelayRoundState::Rejected,
            system_comment(issue.id, "↩️ reject 退回"),
        )
        .unwrap()
        .expect("首次闭合");
    assert_eq!(closed.state, RelayRoundState::Rejected);
    assert!(closed.closed_at.is_some());
    let comments = store.list_comments(issue.id).unwrap();
    assert_eq!(comments.len(), comments_before + 1);
    assert_eq!(comments.last().unwrap().content, "↩️ reject 退回");

    // 重复闭合 = None、不落评论、状态不被改写。
    assert!(
        store
            .close_relay_round(
                r2.id,
                RelayRoundState::Confirmed,
                system_comment(issue.id, "✅ 闭合")
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(store.list_comments(issue.id).unwrap().len(), comments.len());
    assert_eq!(
        store.list_relay_rounds(issue.id).unwrap()[1].state,
        RelayRoundState::Rejected
    );

    // 不存在的轮 = None。
    assert!(
        store
            .close_relay_round(
                99999,
                RelayRoundState::Confirmed,
                system_comment(issue.id, "✅")
            )
            .unwrap()
            .is_none()
    );

    // 重开库持久化。
    drop(store);
    let store2 = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let reopened = store2.list_relay_rounds(issue.id).unwrap();
    assert_eq!(reopened.len(), 2);
    assert_eq!(reopened[0].state, RelayRoundState::Open);
    assert_eq!(reopened[1], closed);

    let _ = std::fs::remove_dir_all(&dir);
}

/// 批4-5 镜像评论与轮次必须同单：跨单 = 拒绝且**事务回滚**（镜像评论、
/// 状态转移都不落）——行与镜像同生同灭的不变量靠事务保住。
#[test]
fn test_relay_round_cross_issue_mirror_comment_rolls_back() {
    let (store, dir) = temp_store("relay-round-xissue");
    let a = store.create_issue(new_issue("甲")).unwrap();
    let b = store.create_issue(new_issue("乙")).unwrap();

    // 开轮：评论属于乙、轮次属于甲。
    let err = store
        .open_relay_round(
            &relay_round(a.id, RelayForm::Handoff, 0),
            system_comment(b.id, "🔀"),
        )
        .unwrap_err();
    assert!(err.contains("不符"), "{err}");
    assert!(store.list_relay_rounds(a.id).unwrap().is_empty());
    assert!(
        store.list_comments(b.id).unwrap().is_empty(),
        "镜像评论随事务回滚"
    );

    // 闭合：用乙的评论闭合甲的轮。
    let (round, _) = store
        .open_relay_round(
            &relay_round(a.id, RelayForm::Handoff, 0),
            system_comment(a.id, "🔀"),
        )
        .unwrap();
    assert!(
        store
            .close_relay_round(
                round.id,
                RelayRoundState::Confirmed,
                system_comment(b.id, "✅")
            )
            .is_err()
    );
    assert_eq!(
        store.list_relay_rounds(a.id).unwrap()[0].state,
        RelayRoundState::Open,
        "状态转移随事务回滚"
    );
    assert!(store.list_comments(b.id).unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

/// 批4-5 迁移迁入面：单据不存在跳过（foreign_keys 恒开不硬写）/ 已有轮次
/// 行的单据整单跳过 / 历史时点原样保留 / 旗标同事务落库。
#[test]
fn test_relay_round_import_skips_missing_and_kept_issues() {
    let (store, dir) = temp_store("relay-round-import");
    let a = store.create_issue(new_issue("迁入载体")).unwrap();
    let b = store.create_issue(new_issue("已有轮次")).unwrap();
    let (_, _) = store
        .open_relay_round(
            &relay_round(b.id, RelayForm::Handoff, 0),
            system_comment(b.id, "🔀"),
        )
        .unwrap();
    let legacy = |issue_id: i64, state: RelayRoundState| RelayRound {
        id: 0,
        issue_id,
        form: RelayForm::Handoff,
        upstream: "node-old".to_string(),
        target: "node-new".to_string(),
        self_round: 0,
        state,
        anchor_comment_id: 1,
        created_at: 5,
        closed_at: None,
    };
    let imported = store
        .import_relay_rounds(
            &[
                legacy(a.id, RelayRoundState::Open),
                legacy(a.id, RelayRoundState::Rejected),
                legacy(b.id, RelayRoundState::Confirmed),
                legacy(99999, RelayRoundState::Open),
            ],
            "relay_import_test_flag",
        )
        .unwrap();
    assert_eq!(imported, 2, "甲两轮迁入；乙整单跳过；单据不存在跳过");
    let a_rounds = store.list_relay_rounds(a.id).unwrap();
    assert_eq!(a_rounds.len(), 2);
    assert_eq!(a_rounds[0].state, RelayRoundState::Open);
    assert_eq!(a_rounds[1].state, RelayRoundState::Rejected);
    assert_eq!(
        (a_rounds[1].created_at, a_rounds[1].closed_at),
        (5, None),
        "历史时点原样保留"
    );
    assert_eq!(a_rounds[1].upstream, "node-old");
    assert_eq!(
        store.list_relay_rounds(b.id).unwrap().len(),
        1,
        "已有行不翻倍"
    );
    assert_eq!(
        store.get_meta("relay_import_test_flag").unwrap().as_deref(),
        Some("1")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 批4-5 挑战诱导段入表（v33 评论去 IPC 化）：非诱导评论拒绝进表（评论
/// 不落库）/ 写入 = 覆盖为最新（每单至多一条，镜像评论逐条保留）/ 迁入
/// OR IGNORE + 旗标同事务。
#[test]
fn test_challenge_nudge_requires_marker_and_keeps_latest() {
    let (store, dir) = temp_store("challenge-nudge");
    let issue = store.create_issue(new_issue("挑战诱导")).unwrap();
    assert!(store.challenge_nudge_of(issue.id).unwrap().is_none());

    // 非诱导评论拒绝进表，评论也不落库。
    assert!(
        store
            .add_challenge_nudge(system_comment(issue.id, "普通系统评论"))
            .is_err()
    );
    assert!(store.challenge_nudge_of(issue.id).unwrap().is_none());
    assert!(store.list_comments(issue.id).unwrap().is_empty());

    let older = crate::challenge::render_nudge_comment(2, None);
    let newer = crate::challenge::render_nudge_comment(3, Some("REDISPATCH_LOOP: 卡点"));
    let first = store
        .add_challenge_nudge(system_comment(issue.id, &older))
        .unwrap();
    let row = store
        .challenge_nudge_of(issue.id)
        .unwrap()
        .expect("诱导段落库");
    assert_eq!(row.issue_id, issue.id);
    assert_eq!(row.content, older.trim(), "载荷 = 正文 trim");
    assert_eq!(row.created_at, first.created_at);

    // 再落 = 覆盖为最新；镜像评论逐条保留（人读历史不丢）。
    let second = store
        .add_challenge_nudge(system_comment(issue.id, &newer))
        .unwrap();
    let row = store.challenge_nudge_of(issue.id).unwrap().unwrap();
    assert_eq!(row.content, newer.trim());
    assert_eq!(row.created_at, second.created_at);
    assert_eq!(store.list_comments(issue.id).unwrap().len(), 2);

    // 迁入：已有载荷行的单据跳过、单据不存在跳过、旗标同事务。
    let other = store.create_issue(new_issue("另一单")).unwrap();
    let imported = store
        .import_challenge_nudges(
            &[
                ChallengeNudge {
                    issue_id: issue.id,
                    content: "stale".to_string(),
                    created_at: 1,
                },
                ChallengeNudge {
                    issue_id: other.id,
                    content: "payload".to_string(),
                    created_at: 2,
                },
                ChallengeNudge {
                    issue_id: 99999,
                    content: "ghost".to_string(),
                    created_at: 3,
                },
            ],
            "nudge_import_test_flag",
        )
        .unwrap();
    assert_eq!(imported, 1);
    assert_eq!(
        store.challenge_nudge_of(issue.id).unwrap().unwrap().content,
        newer.trim(),
        "已有行不被迁入覆盖"
    );
    assert_eq!(
        store.challenge_nudge_of(other.id).unwrap().unwrap().content,
        "payload"
    );
    assert!(store.get_meta("nudge_import_test_flag").unwrap().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

/// 批4-5 决策审计探针：`count_auto_decide` 按 details JSON 的 decision 词
/// 精确计数——details 缺席 / 非 JSON / 无该字段 / 非字符串不计；其他
/// action 不计；与 `latest_auto_decide` 同一解析。
#[test]
fn test_count_auto_decide_by_decision_word() {
    let (store, dir) = temp_store("auto-decide-count");
    let issue = store.create_issue(new_issue("决策审计")).unwrap();
    let agent = Actor::agent("node-a");
    let decide =
        |decision: &str| serde_json::json!({ "decision": decision, "verdict": "fail" }).to_string();
    // 同一决策词下按 reason 分型（challenge_exit_never_usable 的格式弹回史
    // = challenge_rejected 行里 reason == malformed）。
    let reject = |reason: &str| {
        serde_json::json!({ "decision": "challenge_rejected", "verdict": "reject", "reason": reason })
            .to_string()
    };
    store
        .add_activity(issue.id, &agent, "auto_decide", Some(&reject("证据缺失")))
        .unwrap();
    store
        .add_activity(issue.id, &agent, "auto_decide", Some(&reject("malformed")))
        .unwrap();
    let rejected = store
        .auto_decide_details(issue.id, "challenge_rejected")
        .unwrap();
    assert_eq!(rejected.len(), 2, "同词两行都返回");
    assert_eq!(
        rejected[0].get("reason").and_then(|r| r.as_str()),
        Some("证据缺失"),
        "按行 id 升序"
    );
    assert_eq!(
        rejected[1].get("reason").and_then(|r| r.as_str()),
        Some("malformed")
    );
    assert!(
        rejected
            .iter()
            .any(|d| d.get("reason").and_then(|r| r.as_str()) == Some("malformed")),
        "调用方在 Rust 侧按 reason 二次筛"
    );
    assert!(
        store
            .auto_decide_details(issue.id, "challenge_accept")
            .unwrap()
            .is_empty()
    );
    for _ in 0..2 {
        store
            .add_activity(
                issue.id,
                &agent,
                "auto_decide",
                Some(&decide("challenge_rejected")),
            )
            .unwrap();
    }
    store
        .add_activity(
            issue.id,
            &agent,
            "auto_decide",
            Some(&decide("challenge_lastcall")),
        )
        .unwrap();
    // 其他 action 携带同形 details 不计。
    store
        .add_activity(
            issue.id,
            &agent,
            "commented",
            Some(&decide("challenge_rejected")),
        )
        .unwrap();
    assert_eq!(
        store
            .count_auto_decide(issue.id, "challenge_rejected")
            .unwrap(),
        4,
        "两条夹具行 + 两条 reason 分型行"
    );
    assert_eq!(
        store
            .count_auto_decide(issue.id, "challenge_lastcall")
            .unwrap(),
        1
    );
    assert!(
        store
            .has_auto_decide(issue.id, "challenge_lastcall")
            .unwrap()
    );
    assert!(
        !store
            .has_auto_decide(issue.id, "challenge_accepted")
            .unwrap()
    );
    assert_eq!(
        store
            .count_auto_decide(issue.id, "challenge_reject")
            .unwrap(),
        0,
        "精确匹配不前缀匹配"
    );

    // 非法 details 行不计；latest_auto_decide 与之同一解析（最新行非法 → 空串）。
    for bad in [
        None,
        Some("not json"),
        Some(r#"{"verdict":"fail"}"#),
        Some(r#"{"decision":42}"#),
    ] {
        store
            .add_activity(issue.id, &agent, "auto_decide", bad)
            .unwrap();
    }
    assert_eq!(
        store
            .count_auto_decide(issue.id, "challenge_rejected")
            .unwrap(),
        4
    );
    assert_eq!(
        store
            .auto_decide_details(issue.id, "challenge_rejected")
            .unwrap()
            .len(),
        4,
        "非法行不进 details 结果"
    );
    assert_eq!(store.latest_auto_decide(issue.id).unwrap().unwrap().1, "");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 批4-5 迁移扫描面：评论文本含任一针串的单据 id（去重升序）；空针串 /
/// 无命中 = 空。
#[test]
fn test_issue_ids_with_comment_containing_distinct_sorted() {
    let (store, dir) = temp_store("comment-needle");
    let first = store.create_issue(new_issue("先建")).unwrap();
    let second = store.create_issue(new_issue("后建")).unwrap();
    store
        .add_comment(system_comment(second.id, "含 needle-one 的评论"))
        .unwrap();
    store
        .add_comment(system_comment(second.id, "另一条也含 needle-one"))
        .unwrap();
    store
        .add_comment(system_comment(second.id, "含 needle-two"))
        .unwrap();
    store
        .add_comment(system_comment(first.id, "只有 needle-two"))
        .unwrap();
    assert_eq!(
        store
            .issue_ids_with_comment_containing(&["needle-one", "needle-two"])
            .unwrap(),
        vec![first.id, second.id],
        "去重 + 按 issue_id 升序"
    );
    assert_eq!(
        store
            .issue_ids_with_comment_containing(&["needle-one"])
            .unwrap(),
        vec![second.id]
    );
    assert!(
        store
            .issue_ids_with_comment_containing(&[])
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .issue_ids_with_comment_containing(&["no-such-needle"])
            .unwrap()
            .is_empty()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_dispatch_generation_v22_legacy_db_upgrades_existing_rows_to_zero() {
    // v23 迁移回归（a ④）：真实 v23 库手工降级成 v22 形态
    // （issue_dispatch 去 generation 列 + user_version 回拨 22）→ 重开
    // 触发 ALTER... ADD COLUMN generation DEFAULT 0 → 存量行代际读 0
    // （首派语义，旧行为兼容）；此后新派发照常按行数计数（存量行占一代）。
    let dir =
        std::env::temp_dir().join(format!("nb-board-v23-gen-migration-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("board.db");
    {
        let store = BoardStore::open(&db_path, "NB").unwrap();
        let issue = store.create_issue(new_issue("存量单")).unwrap();
        store
            .insert_dispatch("legacy-task", issue.id, "node-b", &admin())
            .unwrap();
    }
    {
        // 手工降级：去列 + 回拨 user_version（模拟 v22 存量库——降级必须
        // 完备，schema 要真还原成 v22 形态：后续迁移追加的列/表（v25 mode、
        // v26 触点系、v27 milestone、v28 playtest、v29 执行团队档、v30 项目
        // 类型）一并摘除，否则「库体新 schema + 版本号 22」混合态重开时
        // ALTER...ADD COLUMN 撞 duplicate column。后续每加一列/表这里同步补）。
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "ALTER TABLE issue_dispatch DROP COLUMN generation;
             ALTER TABLE issue_dispatch DROP COLUMN fail_class;
             ALTER TABLE issue_dispatch DROP COLUMN gap_kind;
             ALTER TABLE issue_dispatch DROP COLUMN gaps_json;
             ALTER TABLE autopilot DROP COLUMN mode;
             ALTER TABLE issue DROP COLUMN quality;
             ALTER TABLE issue DROP COLUMN unattended;
             ALTER TABLE issue DROP COLUMN milestone;
             ALTER TABLE issue DROP COLUMN execution;
             ALTER TABLE project DROP COLUMN unattended;
             ALTER TABLE project DROP COLUMN execution;
             ALTER TABLE project DROP COLUMN project_type;
             ALTER TABLE project DROP COLUMN phase;
             DROP TABLE IF EXISTS board_touchpoints;
             DROP TABLE IF EXISTS playtest_pending;
             DROP TABLE IF EXISTS challenge_gate;
             DROP TABLE IF EXISTS relay_round;
             DROP TABLE IF EXISTS challenge_nudge;
             PRAGMA user_version = 22;",
        )
        .unwrap();
    }
    let store2 = BoardStore::open(&db_path, "NB").unwrap();
    let rec = store2.get_dispatch("legacy-task").unwrap().unwrap();
    assert_eq!(rec.generation, 0, "存量行迁移后代际 = 0（首派语义）");
    // 占用闸放行前提：终结存量行（否则在途派发挡新 claim）。
    assert!(
        store2
            .finish_dispatch("legacy-task", dispatch_state::DONE)
            .unwrap()
    );
    let issue = store2.get_issue_by_number("NB-1").unwrap();
    assert_eq!(
        store2
            .try_claim_dispatch("new-task", issue.id, "node-c", &admin())
            .unwrap(),
        Some(1),
        "迁移后新派发代际照常按行数计数"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_dispatch_baseline_roundtrip() {
    let (store, dir) = temp_store("dispatch-baseline");
    let issue = store.create_issue(new_issue("基线归属")).unwrap();
    store
        .insert_dispatch("task-b1", issue.id, "node-b", &admin())
        .unwrap();

    // 无基线 = 未参与档案管线（归属裁决：到达的变更集不合入）。
    assert!(store.get_dispatch_baseline("task-b1").unwrap().is_none());
    assert!(
        store
            .get_dispatch_baseline("no-such-task")
            .unwrap()
            .is_none()
    );

    // 基线推送成功后写入 → 可查。
    store.set_dispatch_baseline("task-b1", "0123abcd").unwrap();
    assert_eq!(
        store.get_dispatch_baseline("task-b1").unwrap().as_deref(),
        Some("0123abcd")
    );

    // 幂等 upsert（防御性覆盖：同 task_id 重写取新值）。
    store.set_dispatch_baseline("task-b1", "fedcba99").unwrap();
    assert_eq!(
        store.get_dispatch_baseline("task-b1").unwrap().as_deref(),
        Some("fedcba99")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_recent_completed_dispatch_durations() {
    let (store, dir) = temp_store("dispatch-durations");
    // 两个 issue：一个带职能（大小写/空白混杂，验证 COALESCE+LOWER 归一），
    // 一个不带（空 → "_" 公共桶）。
    let mut prof_issue = new_issue("职能单");
    prof_issue.required_profession = Some("  Dev:CPP ".to_string());
    let prof_issue = store.create_issue(prof_issue).unwrap();
    let plain_issue = store.create_issue(new_issue("无职能单")).unwrap();

    // 空仓 → 空样本。
    assert!(
        store
            .recent_completed_dispatch_durations(64)
            .unwrap()
            .is_empty()
    );

    // 未完结派发（completed_at IS NULL）→ 不进样本。
    store
        .insert_dispatch("task-run", prof_issue.id, "node-fast", &admin())
        .unwrap();

    store
        .insert_dispatch("task-a1", prof_issue.id, "node-fast", &admin())
        .unwrap();
    store
        .insert_dispatch("task-a2", plain_issue.id, "node-slow", &admin())
        .unwrap();
    assert!(
        store
            .finish_dispatch("task-a1", dispatch_state::DONE)
            .unwrap()
    );
    assert!(
        store
            .finish_dispatch("task-a2", dispatch_state::DONE)
            .unwrap()
    );

    // 秒级时间戳粒度下同秒完结会得 duration=0（被 WHERE 过滤）——测试里
    // 把 dispatched_at 锚到 completed_at - 120，得到确定性的正时长
    // （真时长语义由 node_perf 单测覆盖，这里只验投影与过滤）。
    // 锚 completed_at 而非 dispatched_at 自身回拨：后者隐含「insert 与
    // finish 落在同一墙钟秒」假设，重载 runner 上跨秒即得 121 假红。
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE issue_dispatch
             SET dispatched_at = completed_at - 120
             WHERE task_id IN ('task-a1', 'task-a2')",
            [],
        )
        .unwrap();
    }

    let samples = store.recent_completed_dispatch_durations(64).unwrap();
    assert_eq!(samples.len(), 2);
    // rowid DESC = 最新优先：task-a2 在前。
    assert_eq!(samples[0].worker_id, "node-slow");
    assert_eq!(samples[0].profession, "_");
    assert_eq!(samples[1].worker_id, "node-fast");
    // 职能归一：trim + 小写。
    assert_eq!(samples[1].profession, "dev:cpp");
    // 查询 WHERE 已保证时长为正。
    assert!(samples.iter().all(|s| s.duration_secs == 120));

    // limit 生效：只要 1 条 → 最新一条。
    let one = store.recent_completed_dispatch_durations(1).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].worker_id, "node-slow");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_dispatch_scoped_to_issue() {
    let (store, dir) = temp_store("dispatch-scope");
    let a = store.create_issue(new_issue("甲")).unwrap();
    let b = store.create_issue(new_issue("乙")).unwrap();
    store
        .insert_dispatch("t-a", a.id, "node-b", &admin())
        .unwrap();
    // b 无 active；a 的记录不串到 b。
    assert!(!store.has_active_dispatch(b.id).unwrap());
    assert!(store.list_dispatches(b.id).unwrap().is_empty());
    assert_eq!(store.list_dispatches(a.id).unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

// -- 看板拖拽（issue.move 原子「状态 + 排序」）--

#[test]
fn test_move_issue_cross_column_reorder_and_illegal() {
    let (store, dir) = temp_store("move-issue");
    let a = store.create_issue(new_issue("拖拽")).unwrap();

    // 跨列：backlog → in_progress + position 一次完成；status_change 评论 + 活动。
    let moved = store
        .move_issue(a.id, IssueStatus::InProgress, 42, &admin())
        .unwrap();
    assert_eq!(moved.status, IssueStatus::InProgress);
    assert_eq!(moved.position, 42);
    let sc = store
        .list_comments(a.id)
        .unwrap()
        .iter()
        .filter(|c| c.ctype == CommentType::StatusChange)
        .count();
    assert_eq!(sc, 1, "cross-column move writes exactly one status_change");
    let acts = store.list_activity(a.id).unwrap();
    let st = acts
        .iter()
        .find(|x| x.action == "status_changed")
        .expect("status_changed activity");
    assert!(st.details.as_deref().unwrap().contains("in_progress"));

    // 同列重排：status 不变 → reordered 活动，不再写 status_change 评论。
    let reordered = store
        .move_issue(a.id, IssueStatus::InProgress, 7, &admin())
        .unwrap();
    assert_eq!(reordered.status, IssueStatus::InProgress);
    assert_eq!(reordered.position, 7);
    assert!(
        store
            .list_activity(a.id)
            .unwrap()
            .iter()
            .any(|x| x.action == "reordered")
    );
    let sc2 = store
        .list_comments(a.id)
        .unwrap()
        .iter()
        .filter(|c| c.ctype == CommentType::StatusChange)
        .count();
    assert_eq!(sc2, 1, "reorder must not add another status_change");

    // 非法转移：in_progress → backlog 拒绝，状态保持。
    let err = store
        .move_issue(a.id, IssueStatus::Backlog, 1, &admin())
        .unwrap_err();
    assert!(err.contains("非法状态转移"), "{err}");
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::InProgress
    );

    // 不存在的 issue。
    assert!(
        store
            .move_issue(999, IssueStatus::Todo, 1, &admin())
            .is_err()
    );
    cleanup(&dir);
}

// -- 通知 / 收件箱--

#[test]
fn test_notification_assigned_and_status_changed_to_assignee() {
    let (store, dir) = temp_store("notify-assign");
    let a = store.create_issue(new_issue("通知指派")).unwrap();
    let worker = Actor::new("worker", "node-b");

    // 指派 → 被指派人收到 assigned。
    store
        .assign_issue(
            a.id,
            Some(AssignmentType::Worker),
            Some("node-b".into()),
            &admin(),
        )
        .unwrap();
    let inbox = store
        .list_notifications("worker", Some("node-b"), false, 100)
        .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].kind, "assigned");
    assert_eq!(inbox[0].issue_id, Some(a.id));
    assert!(!inbox[0].read);

    // 重复指派同一人（值未变）→ 不重复通知。
    store
        .assign_issue(
            a.id,
            Some(AssignmentType::Worker),
            Some("node-b".into()),
            &admin(),
        )
        .unwrap();
    assert_eq!(
        store
            .list_notifications("worker", Some("node-b"), false, 100)
            .unwrap()
            .len(),
        1
    );

    // 操作者（admin）移动状态 → 指派对象收到 status_changed。
    store
        .move_issue(a.id, IssueStatus::InProgress, 3, &admin())
        .unwrap();
    let inbox = store
        .list_notifications("worker", Some("node-b"), false, 100)
        .unwrap();
    assert_eq!(inbox.len(), 2);
    assert!(inbox.iter().any(|n| n.kind == "status_changed"));

    // 指派对象自己转移 → 不给自己通知。
    store
        .transition_issue(a.id, IssueStatus::InReview, &worker)
        .unwrap();
    assert_eq!(
        store
            .list_notifications("worker", Some("node-b"), false, 100)
            .unwrap()
            .len(),
        2
    );

    // 清空指派 → 无新通知（收件人没了）。
    store.assign_issue(a.id, None, None, &admin()).unwrap();
    assert_eq!(
        store
            .list_notifications("worker", Some("node-b"), false, 100)
            .unwrap()
            .len(),
        2
    );
    cleanup(&dir);
}

#[test]
fn test_notification_comment_and_mention_precedence() {
    let (store, dir) = temp_store("notify-comment");
    let alice = Actor::admin("alice");
    let mut ni = new_issue("评论通知");
    ni.creator = alice.clone();
    let a = store.create_issue(ni).unwrap();
    let worker = Actor::new("worker", "node-b");
    store
        .assign_issue(
            a.id,
            Some(AssignmentType::Worker),
            Some("node-b".into()),
            &alice,
        )
        .unwrap();

    // alice 评论并 @node-b → node-b 只收 mentioned（优先于 commented，不重复）。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: alice.clone(),
            content: "请看 @node-b 这里".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    let inbox = store
        .list_notifications("worker", Some("node-b"), false, 100)
        .unwrap();
    assert_eq!(inbox.len(), 2, "assigned + mentioned");
    assert_eq!(inbox[0].kind, "mentioned"); // created_at 降序 → 最新在前
    assert_eq!(inbox[0].content, "请看 @node-b 这里");

    // 无 @ 的普通评论 → node-b 收 commented；作者 alice 不收自己。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: alice.clone(),
            content: "普通更新".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    let inbox = store
        .list_notifications("worker", Some("node-b"), false, 100)
        .unwrap();
    assert_eq!(inbox.len(), 3);
    assert_eq!(inbox[0].kind, "commented");
    // alice 自己评论：作者被排除，订阅（creator）不产生通知。
    assert!(
        store
            .list_notifications("admin", Some("alice"), false, 100)
            .unwrap()
            .is_empty()
    );

    // worker 评论 @alice → alice（订阅者）收 mentioned。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: worker.clone(),
            content: "已完成 @alice".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    let alice_inbox = store
        .list_notifications("admin", Some("alice"), false, 100)
        .unwrap();
    assert_eq!(alice_inbox.len(), 1);
    assert_eq!(alice_inbox[0].kind, "mentioned");

    // status_change/system 评论不产生通知。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: alice.clone(),
            content: "x → y".into(),
            parent_id: None,
            ctype: CommentType::StatusChange,
        })
        .unwrap();
    assert_eq!(
        store
            .list_notifications("worker", Some("node-b"), false, 100)
            .unwrap()
            .len(),
        3
    );

    // 未命中候选的 @token 静默忽略。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: alice.clone(),
            content: "@nobody-in-board 未知提及".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    assert_eq!(
        store
            .list_notifications("worker", Some("node-b"), false, 100)
            .unwrap()
            .len(),
        4 // 只多了一条 commented
    );
    cleanup(&dir);
}

#[test]
fn test_notification_discussion_question_notify_system_silent() {
    let (store, dir) = temp_store("notify-discussion");
    let alice = Actor::admin("alice");
    let mut ni = new_issue("讨论通知");
    ni.creator = alice.clone();
    let a = store.create_issue(ni).unwrap();
    let worker = Actor::new("worker", "node-b");
    store
        .assign_issue(
            a.id,
            Some(AssignmentType::Worker),
            Some("node-b".into()),
            &alice,
        )
        .unwrap();

    // BUG-20261227-055：board_wait post（discussion）此前被 == Comment 门控
    // 排除——worker @all 评审邀请零通知（InboxPanel 永远看不到）。discussion
    // 进通知面后：alice（creator 订阅者）收 commented；@all 非候选 id，
    // 不解析为 mentioned。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: worker.clone(),
            content: "@all 请评审".into(),
            parent_id: None,
            ctype: CommentType::Discussion,
        })
        .unwrap();
    let inbox = store
        .list_notifications("admin", Some("alice"), false, 100)
        .unwrap();
    assert_eq!(inbox.len(), 1, "discussion @all 邀请 → alice 收 commented");
    assert_eq!(inbox[0].kind, "commented");
    // worker 只剩 assigned 一条（自己的评论不通知自己）。
    let worker_inbox = store
        .list_notifications("worker", Some("node-b"), false, 100)
        .unwrap();
    assert_eq!(worker_inbox.len(), 1);
    assert_eq!(worker_inbox[0].kind, "assigned");

    // discussion 内可解析 @id 照常 mentioned（提及优先）。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: worker.clone(),
            content: "@alice 补充上下文".into(),
            parent_id: None,
            ctype: CommentType::Discussion,
        })
        .unwrap();
    let inbox = store
        .list_notifications("admin", Some("alice"), false, 100)
        .unwrap();
    assert_eq!(inbox.len(), 2);
    assert_eq!(inbox[0].kind, "mentioned");

    // question 类同面（内容类全进通知面）。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: worker.clone(),
            content: "验收标准第 2 条如何取数？".into(),
            parent_id: None,
            ctype: CommentType::Question,
        })
        .unwrap();
    let inbox = store
        .list_notifications("admin", Some("alice"), false, 100)
        .unwrap();
    assert_eq!(inbox.len(), 3);
    assert_eq!(inbox[0].kind, "commented");

    // system 注记（board_wait 落痕族）零通知（机械面不骚扰）。
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: Actor::system("board"),
            content: "⏳ board_wait 落痕：起 10:00:00 → 止 10:00:05".into(),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();
    assert_eq!(
        store
            .list_notifications("admin", Some("alice"), false, 100)
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        store
            .list_notifications("worker", Some("node-b"), false, 100)
            .unwrap()
            .len(),
        1
    );
    cleanup(&dir);
}

#[test]
fn test_notification_inbox_read_flow_and_admin_wildcard() {
    let (store, dir) = temp_store("notify-inbox");
    let a = store.create_issue(new_issue("收件箱")).unwrap();
    // 两位 admin 收件人（admin wildcard：recipient_id=None 全可）。
    for (kind, id) in [("admin", "alice"), ("admin", "bob")] {
        store
            .notify(NewNotification {
                recipient: Actor::new(kind, id),
                kind: "commented".into(),
                title: "NB-1 收件箱".to_string(),
                content: "hello".into(),
                issue_id: Some(a.id),
            })
            .unwrap();
    }
    // admin 收件箱（不指定 id）→ 两位的都可见；worker 类型不串。
    assert_eq!(
        store
            .list_notifications("admin", None, false, 100)
            .unwrap()
            .len(),
        2
    );
    assert!(
        store
            .list_notifications("worker", None, false, 100)
            .unwrap()
            .is_empty()
    );

    // unread_only 过滤 + 未读数。
    assert_eq!(
        store
            .list_notifications("admin", None, true, 100)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(store.unread_notification_count("admin", None).unwrap(), 2);

    // 单条已读（幂等）。
    let first = &store.list_notifications("admin", None, false, 100).unwrap()[0];
    assert!(store.mark_notification_read(first.id).unwrap());
    assert!(
        !store.mark_notification_read(first.id).unwrap(),
        "重复标记幂等"
    );
    assert_eq!(store.unread_notification_count("admin", None).unwrap(), 1);
    assert_eq!(
        store
            .list_notifications("admin", None, true, 100)
            .unwrap()
            .len(),
        1
    );

    // 全部已读（返回条数；再跑一次 = 0）。
    assert_eq!(store.mark_all_notifications_read("admin", None).unwrap(), 1);
    assert_eq!(store.mark_all_notifications_read("admin", None).unwrap(), 0);
    assert_eq!(store.unread_notification_count("admin", None).unwrap(), 0);

    // limit 生效（created_at 降序截断）。
    assert_eq!(
        store
            .list_notifications("admin", None, false, 1)
            .unwrap()
            .len(),
        1
    );
    cleanup(&dir);
}

// -- 项目更新 / 附件读取--

#[test]
fn test_update_project_patch() {
    let (store, dir) = temp_store("project-patch");
    let p = store
        .create_project(
            "原项目",
            "说明",
            None,
            "🚀",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    // 部分更新：status 归档 + 改 icon；其余字段不动。
    let updated = store
        .update_project(
            p.id,
            &ProjectPatch {
                status: Some("archived".into()),
                icon: Some("📦".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(updated.status, "archived");
    assert_eq!(updated.icon, "📦");
    assert_eq!(updated.name, "原项目");
    assert_eq!(updated.description, "说明");

    // 改名 + 空名拒绝 + 不存在报错。
    let renamed = store
        .update_project(
            p.id,
            &ProjectPatch {
                name: Some("新项目".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(renamed.name, "新项目");
    assert!(
        store
            .update_project(
                p.id,
                &ProjectPatch {
                    name: Some("  ".into()),
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert!(store.update_project(999, &ProjectPatch::default()).is_err());

    // 改名撞 UNIQUE。
    store
        .create_project(
            "另一个",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert!(
        store
            .update_project(
                p.id,
                &ProjectPatch {
                    name: Some("另一个".into()),
                    ..Default::default()
                }
            )
            .is_err()
    );
    cleanup(&dir);
}

#[test]
fn test_get_attachment_by_id() {
    let (store, dir) = temp_store("attachment-get");
    let a = store.create_issue(new_issue("附件")).unwrap();
    let att = store
        .add_attachment(a.id, "log.txt", "board/files/x", 42)
        .unwrap();
    let got = store.get_attachment(att.id).unwrap();
    assert_eq!(got.filename, "log.txt");
    assert_eq!(got.storage_path, "board/files/x");
    assert!(store.get_attachment(9999).is_err());
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 派发取消 / 超时兜底（cancel_dispatch / fail_dispatch / 在途列表）
// ---------------------------------------------------------------------------

#[test]
fn test_cancel_dispatch_wins_race_writes_activity() {
    let (store, dir) = temp_store("cancel-dispatch");
    let issue = store.create_issue(new_issue("要取消的")).unwrap();
    store
        .insert_dispatch("task-c1", issue.id, "node-b", &admin())
        .unwrap();

    // 取消 → Some(record)（赢得竞态）+ state=cancelled + completed_at + 活动。
    let rec = store
        .cancel_dispatch("task-c1", &admin())
        .unwrap()
        .expect("won race");
    assert_eq!(rec.state, dispatch_state::CANCELLED);
    assert!(rec.completed_at.is_some());
    let acts = store.list_activity(issue.id).unwrap();
    assert!(acts.iter().any(|a| a.action == "dispatch_cancelled"
        && a.details.as_deref().unwrap_or("").contains("task-c1")));

    // 已取消再取消 → None（幂等跳过，不重复写活动）。
    assert!(
        store
            .cancel_dispatch("task-c1", &admin())
            .unwrap()
            .is_none()
    );
    let acts = store.list_activity(issue.id).unwrap();
    assert_eq!(
        acts.iter()
            .filter(|a| a.action == "dispatch_cancelled")
            .count(),
        1
    );
    // 无活跃派发了。
    assert!(!store.has_active_dispatch(issue.id).unwrap());
    assert!(store.get_active_dispatch(issue.id).unwrap().is_none());
    cleanup(&dir);
}

#[test]
fn test_cancel_dispatch_loses_race_to_callback() {
    let (store, dir) = temp_store("cancel-vs-callback");
    let issue = store.create_issue(new_issue("回调先到")).unwrap();
    store
        .insert_dispatch("task-c2", issue.id, "node-b", &admin())
        .unwrap();
    // 写回回调先终结（done）→ cancel 竞态输 → None + state 保持 done。
    assert!(
        store
            .finish_dispatch("task-c2", dispatch_state::DONE)
            .unwrap()
    );
    assert!(
        store
            .cancel_dispatch("task-c2", &admin())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store.get_dispatch("task-c2").unwrap().unwrap().state,
        dispatch_state::DONE
    );
    // 取消不存在/已终态的 task → None 不报错。
    assert!(
        store
            .cancel_dispatch("no-such", &admin())
            .unwrap()
            .is_none()
    );
    cleanup(&dir);
}

#[test]
fn test_fail_dispatch_timeout_race_and_activity() {
    let (store, dir) = temp_store("fail-dispatch");
    let issue = store.create_issue(new_issue("要超时的")).unwrap();
    store
        .insert_dispatch("task-f1", issue.id, "node-b", &admin())
        .unwrap();

    // sweep 兜底 → Some + failed + dispatch_timeout 活动（details 进活动）。
    let rec = store
        .fail_dispatch("task-f1", "timeout after 3600s")
        .unwrap()
        .expect("won race");
    assert_eq!(rec.state, dispatch_state::FAILED);
    assert!(rec.completed_at.is_some());
    let acts = store.list_activity(issue.id).unwrap();
    assert!(acts.iter().any(|a| {
        a.action == "dispatch_timeout"
            && a.details
                .as_deref()
                .unwrap_or("")
                .contains("timeout after 3600s")
    }));

    // 已 failed 再 fail → None；回调先到同理。
    assert!(store.fail_dispatch("task-f1", "again").unwrap().is_none());
    store
        .insert_dispatch("task-f2", issue.id, "node-c", &admin())
        .unwrap();
    assert!(
        store
            .finish_dispatch("task-f2", dispatch_state::DONE)
            .unwrap()
    );
    assert!(
        store
            .fail_dispatch("task-f2", "late sweep")
            .unwrap()
            .is_none()
    );
    cleanup(&dir);
}

/// `fail_dispatch_checked` 代际闸——generation 等值才允许
/// 失败落定（sweep 持有的 record 快照与库里行同代才算竞态赢家；代际不匹配
/// = Ok(None) 且行原样不动）。generation = 该 issue 派发行数（插入序，0 起）。
#[test]
fn test_fail_dispatch_checked_generation_gate() {
    let (store, dir) = temp_store("fail-checked-gen");
    let issue = store.create_issue(new_issue("代际闸")).unwrap();

    // 第 0 代：等值 → 赢家 Some + failed。
    store
        .insert_dispatch("task-g0", issue.id, "node-b", &admin())
        .unwrap();
    let rec = store
        .fail_dispatch_checked("task-g0", "sweep gen0", 0)
        .unwrap()
        .expect("等值代际必须赢");
    assert_eq!(rec.state, dispatch_state::FAILED);
    assert_eq!(rec.generation, 0);
    // 已 failed 再来（等值代际）→ 状态闸拦截 → None。
    assert!(
        store
            .fail_dispatch_checked("task-g0", "again", 0)
            .unwrap()
            .is_none()
    );

    // 第 1 代（重派）：新行等值 → 赢家。
    store
        .insert_dispatch("task-g1", issue.id, "node-c", &admin())
        .unwrap();
    let rec1 = store
        .fail_dispatch_checked("task-g1", "sweep gen1", 1)
        .unwrap()
        .expect("第 1 代等值必须赢");
    assert_eq!(rec1.generation, 1);

    // 第 2 代：持旧代际快照（1）失败新行 → Ok(None)，行保持活跃。
    store
        .insert_dispatch("task-g2", issue.id, "node-b", &admin())
        .unwrap();
    assert!(
        store
            .fail_dispatch_checked("task-g2", "stale sweep", 1)
            .unwrap()
            .is_none()
    );
    let untouched = store.get_dispatch("task-g2").unwrap().expect("行在");
    assert_eq!(untouched.state, dispatch_state::DISPATCHED);
    assert!(untouched.completed_at.is_none(), "代际失配不得写完结时间");

    // 等值代际补刀 → 正常落定。
    let rec2 = store
        .fail_dispatch_checked("task-g2", "fresh sweep", 2)
        .unwrap()
        .expect("第 2 代等值必须赢");
    assert_eq!(rec2.generation, 2);

    // 不存在的 task → None（状态闸 0 行命中）。
    assert!(
        store
            .fail_dispatch_checked("task-none", "ghost", 0)
            .unwrap()
            .is_none()
    );
    cleanup(&dir);
}

#[test]
fn test_list_active_dispatches_across_issues() {
    let (store, dir) = temp_store("active-list");
    let a = store.create_issue(new_issue("甲")).unwrap();
    let b = store.create_issue(new_issue("乙")).unwrap();
    store
        .insert_dispatch("t-1", a.id, "node-b", &admin())
        .unwrap();
    store
        .insert_dispatch("t-2", b.id, "node-c", &admin())
        .unwrap();

    // 全部在途：跨 issue 2 条。
    let active = store.list_active_dispatches().unwrap();
    assert_eq!(active.len(), 2);

    // 单 issue 取最新活跃（多条取最新一条）。
    store
        .insert_dispatch("t-3", a.id, "node-d", &admin())
        .unwrap();
    let got = store.get_active_dispatch(a.id).unwrap().expect("active");
    assert_eq!(got.task_id, "t-3");

    // 终结其余两条 → 在途列表只剩 t-3。
    assert!(store.finish_dispatch("t-1", dispatch_state::DONE).unwrap());
    store
        .cancel_dispatch("t-2", &admin())
        .unwrap()
        .expect("won");
    let active = store.list_active_dispatches().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].task_id, "t-3");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// running（已开跑）派发的在途语义（实机回归
// ——超时 sweep / 取消 / 写回终结必须覆盖 running，否则卡死永久化）
// ---------------------------------------------------------------------------

#[test]
fn test_running_dispatch_is_active_and_sweep_can_fail_it() {
    let (store, dir) = temp_store("running-active");
    let issue = store.create_issue(new_issue("执行中")).unwrap();
    store
        .insert_dispatch("task-r1", issue.id, "node-b", &admin())
        .unwrap();
    // 出队开跑：dispatched → running。
    assert!(store.mark_dispatch_running("task-r1", "node-b").unwrap());

    // running 在途：active 列表 / has_active / get_active / 负载统计都要看见。
    let active = store.list_active_dispatches().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].task_id, "task-r1");
    assert_eq!(active[0].state, dispatch_state::RUNNING);
    assert!(store.has_active_dispatch(issue.id).unwrap());
    assert_eq!(
        store
            .get_active_dispatch(issue.id)
            .unwrap()
            .unwrap()
            .task_id,
        "task-r1"
    );
    assert_eq!(
        store.count_active_dispatch_by_worker().unwrap()["node-b"],
        1
    );

    // 超时 sweep 兜底可终结 running（worker 中途失联的唯一回收路径）。
    let rec = store
        .fail_dispatch("task-r1", "running 超时")
        .unwrap()
        .expect("sweep wins on running");
    assert_eq!(rec.state, dispatch_state::FAILED);
    assert!(rec.completed_at.is_some());
    cleanup(&dir);
}

#[test]
fn test_running_dispatch_cancellable_then_late_callback_dropped() {
    let (store, dir) = temp_store("running-cancel");
    let issue = store.create_issue(new_issue("取消执行中")).unwrap();
    store
        .insert_dispatch("task-r2", issue.id, "node-b", &admin())
        .unwrap();
    store.mark_dispatch_running("task-r2", "node-b").unwrap();

    // 用户取消执行中的单：赢得竞态 → cancelled（前误报「派发已终结」）。
    let rec = store
        .cancel_dispatch("task-r2", &admin())
        .unwrap()
        .expect("cancel wins on running");
    assert_eq!(rec.state, dispatch_state::CANCELLED);

    // 迟到的回调（写回路径）：finish_dispatch 对 cancelled 诚实返回 false
    // ——写回方据此幂等跳过（gateway 终态守卫同语义）。
    assert!(
        !store
            .finish_dispatch("task-r2", dispatch_state::DONE)
            .unwrap()
    );
    assert_eq!(
        store.get_dispatch("task-r2").unwrap().unwrap().state,
        dispatch_state::CANCELLED
    );
    cleanup(&dir);
}

#[test]
fn test_running_dispatch_callback_writes_back() {
    let (store, dir) = temp_store("running-writeback");
    let issue = store.create_issue(new_issue("跑完回报")).unwrap();
    store
        .insert_dispatch("task-r3", issue.id, "node-b", &admin())
        .unwrap();
    store.mark_dispatch_running("task-r3", "node-b").unwrap();
    // 正常回报：running → done 可终结（「already terminal (running),
    // skip」事故的直接回归锁）。
    assert!(
        store
            .finish_dispatch("task-r3", dispatch_state::DONE)
            .unwrap()
    );
    let rec = store.get_dispatch("task-r3").unwrap().unwrap();
    assert_eq!(rec.state, dispatch_state::DONE);
    assert!(rec.completed_at.is_some());
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// autopilot 规则 CRUD + run 簿记
// ---------------------------------------------------------------------------

fn new_ap(name: &str) -> NewAutopilot {
    NewAutopilot {
        name: name.to_string(),
        cron: "0 9 * * *".to_string(),
        title: "每日站会纪要 {date}".to_string(),
        description: "自动生成".to_string(),
        priority: priority::MEDIUM,
        project_id: None,
        target: String::new(),
        enabled: true,
        auto_plan: false,
        acceptance_criteria: None,
        session_key: None,
        mode: crate::models::AUTOPILOT_MODE_LIVE.to_string(),
    }
}

#[test]
fn test_autopilot_crud_and_validation() {
    let (store, dir) = temp_store("autopilot-crud");

    // 创建 → 字段落库 + 默认 cron_job_id=None。
    let ap = store.create_autopilot(&new_ap("日报")).unwrap();
    assert_eq!(ap.name, "日报");
    assert_eq!(ap.cron, "0 9 * * *");
    assert!(ap.enabled);
    assert_eq!(ap.cron_job_id, None);
    assert_eq!(ap.last_run_at, None);

    // 空校验：name/title/cron。
    let mut bad = new_ap("x");
    bad.name = "  ".into();
    assert!(store.create_autopilot(&bad).is_err());
    bad = new_ap("x");
    bad.title = String::new();
    assert!(store.create_autopilot(&bad).is_err());
    bad = new_ap("x");
    bad.cron = String::new();
    assert!(store.create_autopilot(&bad).is_err());

    // 列表 + patch 更新（含禁用 + target）。
    store.create_autopilot(&new_ap("周报")).unwrap();
    assert_eq!(store.list_autopilots().unwrap().len(), 2);
    let updated = store
        .update_autopilot(
            ap.id,
            &AutopilotPatch {
                target: Some("node-b".into()),
                enabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(updated.target, "node-b");
    assert!(!updated.enabled);
    assert_eq!(updated.cron, "0 9 * * *"); // 未 patch 的字段不动
    assert!(
        store
            .update_autopilot(
                ap.id,
                &AutopilotPatch {
                    name: Some(" ".into()),
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert!(
        store
            .update_autopilot(999, &AutopilotPatch::default())
            .is_err()
    );

    // 删除（幂等）。
    assert!(store.remove_autopilot(ap.id).unwrap());
    assert!(!store.remove_autopilot(ap.id).unwrap());
    assert!(store.get_autopilot(ap.id).is_err());
    cleanup(&dir);
}

// （授权快照升级） autopilot.mode 字段——v25 迁移默认 live、
// shadow 落库 round-trip、promote（update 改 live）、非法值双闸 loud 拒绝、
// 簿记写入（mark_run/set_cron_job）不漂移 updated_at 版本。
#[test]
fn test_autopilot_mode_shadow_and_lineage_version() {
    let (store, dir) = temp_store("autopilot-mode");

    // 存量/缺省形态：mode 缺省构造 = live（serde default 同源语义）。
    let live_ap = store.create_autopilot(&new_ap("live规则")).unwrap();
    assert_eq!(live_ap.mode, crate::models::AUTOPILOT_MODE_LIVE);

    // shadow 建档 + round-trip。
    let mut shadow_n = new_ap("影子规则");
    shadow_n.mode = crate::models::AUTOPILOT_MODE_SHADOW.to_string();
    let shadow_ap = store.create_autopilot(&shadow_n).unwrap();
    assert_eq!(shadow_ap.mode, crate::models::AUTOPILOT_MODE_SHADOW);
    assert_eq!(store.get_autopilot(shadow_ap.id).unwrap().mode, "shadow");

    // 非法值 create/update 双闸 loud 拒绝。
    let mut bad = new_ap("坏模式");
    bad.mode = "pilot".into();
    assert!(store.create_autopilot(&bad).is_err());
    assert!(
        store
            .update_autopilot(
                live_ap.id,
                &AutopilotPatch {
                    mode: Some("pilot".into()),
                    ..Default::default()
                },
            )
            .is_err()
    );

    // promote：shadow → live 走 patch（WSAPI autopilot.update 同源）。
    let promoted = store
        .update_autopilot(
            shadow_ap.id,
            &AutopilotPatch {
                mode: Some(crate::models::AUTOPILOT_MODE_LIVE.into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(promoted.mode, "live");

    // 版本语义：updated_at 只随内容/授权 patch 变化——触发落账与
    // cron job 簿记写入都不 bump（否则在途单子的 `rule:{id}@{updated_at}`
    // 血统戳逐次漂移，旧版身份回查不到）。
    let before = store.get_autopilot(live_ap.id).unwrap().updated_at;
    store.mark_autopilot_run(live_ap.id).unwrap();
    store
        .set_autopilot_cron_job(live_ap.id, Some("job-x"))
        .unwrap();
    let after_bookkeeping = store.get_autopilot(live_ap.id).unwrap();
    assert_eq!(after_bookkeeping.updated_at, before);
    assert!(after_bookkeeping.last_run_at.is_some());
    assert_eq!(after_bookkeeping.cron_job_id.as_deref(), Some("job-x"));
    // 内容 patch 照常推进版本。
    std::thread::sleep(std::time::Duration::from_millis(1100));
    store
        .update_autopilot(
            live_ap.id,
            &AutopilotPatch {
                title: Some("改名".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let after_patch = store.get_autopilot(live_ap.id).unwrap().updated_at;
    assert!(after_patch > before, "内容 patch 必须推进版本号");
    cleanup(&dir);
}

#[test]
fn test_autopilot_cron_bookkeeping_and_run_history() {
    let (store, dir) = temp_store("autopilot-run");
    let ap = store.create_autopilot(&new_ap("触发器")).unwrap();

    // 回存 job id → 清除 → 不存在的 id 报错。
    store
        .set_autopilot_cron_job(ap.id, Some("cron-abc"))
        .unwrap();
    assert_eq!(
        store.get_autopilot(ap.id).unwrap().cron_job_id.as_deref(),
        Some("cron-abc")
    );
    store.set_autopilot_cron_job(ap.id, None).unwrap();
    assert_eq!(store.get_autopilot(ap.id).unwrap().cron_job_id, None);
    assert!(store.set_autopilot_cron_job(999, Some("x")).is_err());

    // 触发建 issue（origin=autopilot/{id}）→ mark_run + run 历史按 origin 反查。
    let mut ni = new_issue("日报 2026-08-31");
    ni.origin = Some(crate::models::TaskOrigin {
        origin_type: "autopilot".into(),
        origin_id: ap.id.to_string(),
        origin_meta: Default::default(),
    });
    let r1 = store.create_issue(ni).unwrap();
    store.mark_autopilot_run(ap.id).unwrap();
    assert!(store.get_autopilot(ap.id).unwrap().last_run_at.is_some());

    // 别的 issue（无 origin / 别的规则）不混进历史。
    store.create_issue(new_issue("无关")).unwrap();
    let history = store
        .list_issues_by_origin("autopilot", &ap.id.to_string(), 10)
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, r1.id);

    // limit 生效。
    assert_eq!(
        store
            .list_issues_by_origin("autopilot", &ap.id.to_string(), 0)
            .unwrap()
            .len(),
        0
    );
    cleanup(&dir);
}

#[test]
fn test_notify_dispatch_event_recipients_dedup() {
    let (store, dir) = temp_store("dispatch-notify");

    // issue：创建者 admin/admin，指派 worker/node-b（创建时两者均已自动订阅）。
    let mut ni = new_issue("会失败的任务");
    ni.assignee = Some(AssignmentType::Worker);
    ni.assignee_id = Some("node-b".into());
    let issue = store.create_issue(ni).unwrap();

    // 额外订阅者（创建者 ∪ 指派 ∪ 订阅者去重后应多出这一个）。
    store
        .subscribe(issue.id, &Actor::admin("watcher"), "watch")
        .unwrap();

    store
        .notify_dispatch_event(
            issue.id,
            crate::models::notification_kind::DISPATCH_FAILED,
            "超时未回报（3600s）",
        )
        .unwrap();

    // admin wildcard（创建者 + watcher）各一条，worker 一条；kind/issue 归属正确。
    let admins = store.list_notifications("admin", None, false, 100).unwrap();
    assert_eq!(admins.len(), 2, "creator+watcher, deduped: {admins:?}");
    assert!(admins.iter().all(
        |n| n.kind == crate::models::notification_kind::DISPATCH_FAILED
            && n.issue_id == Some(issue.id)
    ));
    let workers = store
        .list_notifications("worker", Some("node-b"), false, 100)
        .unwrap();
    assert_eq!(workers.len(), 1);

    // 不存在的 issue 报错。
    assert!(
        store
            .notify_dispatch_event(999, crate::models::notification_kind::DISPATCH_FAILED, "x")
            .is_err()
    );

    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// Swarm：planner 拆解支撑（required 列 + 依赖表 + 子单列表）
// ---------------------------------------------------------------------------

#[test]
fn test_required_role_and_tags_roundtrip() {
    let (store, dir) = temp_store("required-roundtrip");
    let mut ni = new_issue("带派发需求");
    ni.required_role = Some("worker".into());
    ni.required_tags = vec!["rust".into(), "backend".into()];
    let issue = store.create_issue(ni).unwrap();
    let back = store.get_issue(issue.id).unwrap();
    assert_eq!(back.required_role.as_deref(), Some("worker"));
    assert_eq!(
        back.required_tags,
        vec!["rust".to_string(), "backend".to_string()]
    );

    // 未带需求的 issue：None / 空（宽容默认，不是 Option<Vec>）。
    let plain = store.create_issue(new_issue("无需求")).unwrap();
    let back = store.get_issue(plain.id).unwrap();
    assert_eq!(back.required_role, None);
    assert!(back.required_tags.is_empty());

    cleanup(&dir);
}

#[test]
fn test_required_role_whitespace_normalizes_to_none() {
    let (store, dir) = temp_store("required-blank");
    let mut ni = new_issue("空白角色");
    ni.required_role = Some("   ".into());
    let issue = store.create_issue(ni).unwrap();
    let back = store.get_issue(issue.id).unwrap();
    assert_eq!(back.required_role, None, "空白角色应与 None 同义");
    cleanup(&dir);
}

#[test]
fn test_dependencies_set_and_query_both_directions() {
    let (store, dir) = temp_store("deps-directions");
    let a = store.create_issue(new_issue("A")).unwrap();
    let b = store.create_issue(new_issue("B")).unwrap();
    let c = store.create_issue(new_issue("C")).unwrap();

    store
        .set_issue_dependencies(c.id, &[a.id, b.id])
        .expect("设置依赖边");
    assert_eq!(store.dependencies_of(c.id).unwrap(), vec![a.id, b.id]);
    assert_eq!(store.dependents_of(a.id).unwrap(), vec![c.id]);
    assert_eq!(store.dependents_of(b.id).unwrap(), vec![c.id]);
    // C 不被任何人依赖；A/B 无依赖。
    assert!(store.dependents_of(c.id).unwrap().is_empty());
    assert!(store.dependencies_of(a.id).unwrap().is_empty());

    cleanup(&dir);
}

#[test]
fn test_dependencies_replace_semantics() {
    let (store, dir) = temp_store("deps-replace");
    let a = store.create_issue(new_issue("A")).unwrap();
    let b = store.create_issue(new_issue("B")).unwrap();
    let c = store.create_issue(new_issue("C")).unwrap();

    store.set_issue_dependencies(c.id, &[a.id]).unwrap();
    store.set_issue_dependencies(c.id, &[b.id]).unwrap();
    assert_eq!(
        store.dependencies_of(c.id).unwrap(),
        vec![b.id],
        "重设必须整体替换"
    );
    assert!(
        store.dependents_of(a.id).unwrap().is_empty(),
        "旧边必须清掉"
    );

    // 空切片 = 清空。
    store.set_issue_dependencies(c.id, &[]).unwrap();
    assert!(store.dependencies_of(c.id).unwrap().is_empty());

    cleanup(&dir);
}

#[test]
fn test_dependencies_reject_unknown_issue_fk() {
    let (store, dir) = temp_store("deps-fk");
    let a = store.create_issue(new_issue("A")).unwrap();
    // 引用不存在的 issue id：FK 约束诚实拒绝（不静默吞）。
    assert!(store.set_issue_dependencies(a.id, &[999_999]).is_err());
    assert!(store.dependencies_of(a.id).unwrap().is_empty());
    cleanup(&dir);
}

#[test]
fn test_dependencies_dedup_repeats() {
    let (store, dir) = temp_store("deps-dedup");
    let a = store.create_issue(new_issue("A")).unwrap();
    let c = store.create_issue(new_issue("C")).unwrap();
    store.set_issue_dependencies(c.id, &[a.id, a.id]).unwrap();
    assert_eq!(
        store.dependencies_of(c.id).unwrap(),
        vec![a.id],
        "重复边去重"
    );
    cleanup(&dir);
}

#[test]
fn test_list_children_returns_creation_order() {
    let (store, dir) = temp_store("list-children");
    let parent = store.create_issue(new_issue("父单")).unwrap();
    let c1 = store
        .create_issue(NewIssue {
            title: "子一".into(),
            parent_issue_id: Some(parent.id),
            ..NewIssue::default()
        })
        .unwrap();
    let c2 = store
        .create_issue(NewIssue {
            title: "子二".into(),
            parent_issue_id: Some(parent.id),
            ..NewIssue::default()
        })
        .unwrap();
    // 无关父单的 issue 不混入。
    let _other = store.create_issue(new_issue("别人家")).unwrap();

    let children = store.list_children(parent.id).unwrap();
    assert_eq!(
        children.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![c1.id, c2.id],
        "按创建序返回且只含本父单子单"
    );
    assert!(store.list_children(999_999).unwrap().is_empty());

    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 讨论频道 + 任务资产（Swarm）
// ---------------------------------------------------------------------------

use crate::models::{NewChannel, NewChannelMessage, channel_message_type};

fn sys_actor() -> Actor {
    Actor::system("board")
}

#[test]
fn test_ensure_default_channels_is_idempotent() {
    let (store, dir) = temp_store("ensure-channels");
    store.ensure_default_channels().unwrap();
    store.ensure_default_channels().unwrap(); // 二次 ensure 零副作用
    let names: Vec<String> = store
        .list_channels()
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, vec!["#dev", "#qa", "#general", "#team"]);
    cleanup(&dir);
}

#[test]
fn test_create_channel_normalizes_and_rejects_duplicates() {
    let (store, dir) = temp_store("create-channel");
    // 缺 # 前缀自动补。
    let c = store
        .create_channel(NewChannel {
            name: "design".to_string(),
            topic: "设计讨论".to_string(),
        })
        .unwrap();
    assert_eq!(c.name, "#design");
    assert_eq!(c.topic, "设计讨论");
    // 重名报错（含已归一化形态再建）。
    let err = store
        .create_channel(NewChannel {
            name: "#design".to_string(),
            topic: String::new(),
        })
        .unwrap_err();
    assert!(err.contains("already exists"), "got: {err}");
    // 空名拒绝。
    assert!(
        store
            .create_channel(NewChannel {
                name: "   ".to_string(),
                topic: String::new(),
            })
            .is_err()
    );
    // 按名查询（输入同样归一化）。
    let got = store.get_channel_by_name("design").unwrap().unwrap();
    assert_eq!(got.id, c.id);
    assert!(store.get_channel_by_name("#nope").unwrap().is_none());
    cleanup(&dir);
}

#[test]
fn test_channel_membership_join_leave_list() {
    let (store, dir) = temp_store("membership");
    store.ensure_default_channels().unwrap();
    let qa = store.get_channel_by_name("#qa").unwrap().unwrap();
    let missing_id = 999_999;

    // 不存在的频道报错（非 FK 裸错）。
    let err = store
        .join_channel(missing_id, Actor::agent("node-b"))
        .unwrap_err();
    assert!(err.contains("not found"), "got: {err}");

    // 入频道幂等。
    store.join_channel(qa.id, Actor::agent("node-b")).unwrap();
    store.join_channel(qa.id, Actor::agent("node-b")).unwrap();
    store.join_channel(qa.id, Actor::admin("admin")).unwrap();
    let members = store.list_channel_members(qa.id).unwrap();
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|m| m.channel_id == qa.id));
    assert_eq!(members[0].member.kind, "admin"); // 排序 member_type, member_id
    assert_eq!(members[1].member.id, "node-b");

    // 离频道幂等；未入成员离队也是 no-op。
    store.leave_channel(qa.id, &Actor::agent("node-b")).unwrap();
    store
        .leave_channel(qa.id, &Actor::agent("never-joined"))
        .unwrap();
    let members = store.list_channel_members(qa.id).unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].member.id, "admin");
    cleanup(&dir);
}

/// Swarm：first-join 判据 —— 成员跨全表零行才算全新节点。
#[test]
fn test_has_any_channel_membership_first_join_predicate() {
    let (store, dir) = temp_store("first-join");
    store.ensure_default_channels().unwrap();
    let dev = store.get_channel_by_name("#dev").unwrap().unwrap();
    let general = store.get_channel_by_name("#general").unwrap().unwrap();

    // 全新节点：任何频道都无行 → 可自动收编。
    assert!(
        !store
            .has_any_channel_membership(&Actor::agent("node-x"))
            .unwrap()
    );

    // 入了 #dev 后：不再算全新（announce 不重复收编）。
    store.join_channel(dev.id, Actor::agent("node-x")).unwrap();
    assert!(
        store
            .has_any_channel_membership(&Actor::agent("node-x"))
            .unwrap()
    );

    // 只在 #general 的成员同样判「已见」——被管理员 leave 出 #dev 的
    // 成员若在其他频道有行就不会被拉回。
    store
        .join_channel(general.id, Actor::agent("node-y"))
        .unwrap();
    assert!(
        store
            .has_any_channel_membership(&Actor::agent("node-y"))
            .unwrap()
    );
    store
        .leave_channel(general.id, &Actor::agent("node-y"))
        .unwrap();
    assert!(
        !store
            .has_any_channel_membership(&Actor::agent("node-y"))
            .unwrap()
    );
    cleanup(&dir);
}

#[test]
fn test_channel_message_append_list_and_cursor() {
    let (store, dir) = temp_store("messages");
    store.ensure_default_channels().unwrap();
    let dev = store.get_channel_by_name("#dev").unwrap().unwrap();

    // 纯空白内容拒绝。
    assert!(
        store
            .append_channel_message(NewChannelMessage {
                channel_id: dev.id,
                sender: sys_actor(),
                content: "   ".to_string(),
                parent_id: None,
                mtype: String::new(),
            })
            .is_err()
    );

    let m1 = store
        .append_channel_message(NewChannelMessage {
            channel_id: dev.id,
            sender: Actor::admin("admin"),
            content: "第一条".to_string(),
            parent_id: None,
            mtype: String::new(),
        })
        .unwrap();
    assert_eq!(m1.mtype, channel_message_type::TEXT);
    let m2 = store
        .append_channel_message(NewChannelMessage {
            channel_id: dev.id,
            sender: Actor::agent("node-b"),
            content: "线程回复".to_string(),
            parent_id: Some(m1.id),
            mtype: channel_message_type::SYSTEM.to_string(),
        })
        .unwrap();
    assert_eq!(m2.mtype, channel_message_type::SYSTEM);
    assert_eq!(m2.parent_id, Some(m1.id));
    // 别的频道消息不混入（ensure 顺序 dev=1, qa=2, general=3）。
    let _other = store
        .append_channel_message(NewChannelMessage {
            channel_id: dev.id + 1,
            sender: sys_actor(),
            content: "别频道".to_string(),
            parent_id: None,
            mtype: String::new(),
        })
        .unwrap();

    let all = store.list_channel_messages(dev.id, 0, 100).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, m1.id);
    assert_eq!(all[1].id, m2.id);

    // after_id 游标：补拉与翻页语义。
    let page2 = store.list_channel_messages(dev.id, m1.id, 100).unwrap();
    assert_eq!(page2.iter().map(|m| m.id).collect::<Vec<_>>(), vec![m2.id]);
    let first_only = store.list_channel_messages(dev.id, 0, 1).unwrap();
    assert_eq!(first_only.len(), 1);
    assert_eq!(first_only[0].id, m1.id);

    // 未读游标只前进（回拨被 MAX 拒绝）。
    store.join_channel(dev.id, Actor::admin("admin")).unwrap();
    store
        .mark_channel_seen(dev.id, &Actor::admin("admin"), m1.id)
        .unwrap();
    store
        .mark_channel_seen(dev.id, &Actor::admin("admin"), m2.id)
        .unwrap();
    store
        .mark_channel_seen(dev.id, &Actor::admin("admin"), m1.id)
        .unwrap();
    let members = store.list_channel_members(dev.id).unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].member.id, "admin");
    assert_eq!(members[0].last_seen_message_id, m2.id);
    cleanup(&dir);
}

#[test]
fn test_channel_message_parent_endpoint_validated() {
    let (store, dir) = temp_store("channel_parent_gate");
    store.ensure_default_channels().unwrap();
    let dev = store.get_channel_by_name("#dev").unwrap().unwrap();
    let qa = store.get_channel_by_name("#qa").unwrap().unwrap();

    let m1 = store
        .append_channel_message(NewChannelMessage {
            channel_id: dev.id,
            sender: Actor::admin("admin"),
            content: "根消息".to_string(),
            parent_id: None,
            mtype: String::new(),
        })
        .unwrap();

    // 悬空父：拒绝。
    let err = store
        .append_channel_message(NewChannelMessage {
            channel_id: dev.id,
            sender: sys_actor(),
            content: "悬空回复".to_string(),
            parent_id: Some(999_999),
            mtype: String::new(),
        })
        .unwrap_err();
    assert!(
        err.contains("parent message 999999 not found"),
        "got: {err}"
    );

    // 跨频道父：拒绝（DiscussionPanel 按 parent_id !== null 画 ↳，跨频道
    // 线程标记是误导）。
    let err = store
        .append_channel_message(NewChannelMessage {
            channel_id: qa.id,
            sender: sys_actor(),
            content: "跨频道回复".to_string(),
            parent_id: Some(m1.id),
            mtype: String::new(),
        })
        .unwrap_err();
    assert!(err.contains("belongs to channel"), "got: {err}");

    // 同频道合法父：OK。
    let m2 = store
        .append_channel_message(NewChannelMessage {
            channel_id: dev.id,
            sender: Actor::agent("node-b"),
            content: "合法线程回复".to_string(),
            parent_id: Some(m1.id),
            mtype: String::new(),
        })
        .unwrap();
    assert_eq!(m2.parent_id, Some(m1.id));
    cleanup(&dir);
}

#[test]
fn test_sweep_channel_messages_respects_retention() {
    let (store, dir) = temp_store("sweep");
    store.ensure_default_channels().unwrap();
    let dev = store.get_channel_by_name("#dev").unwrap().unwrap();
    for i in 0..5 {
        store
            .append_channel_message(NewChannelMessage {
                channel_id: dev.id,
                sender: sys_actor(),
                content: format!("消息{i}"),
                parent_id: None,
                mtype: String::new(),
            })
            .unwrap();
    }

    // retention 0 = 永久保留（清扫直接 no-op）。
    assert_eq!(store.sweep_channel_messages(0).unwrap(), 0);
    assert_eq!(
        store.list_channel_messages(dev.id, 0, 100).unwrap().len(),
        5
    );

    // 全部消息都是刚写入的 → 90 天保留扫不掉。
    assert_eq!(store.sweep_channel_messages(90).unwrap(), 0);

    // 直接回拨 created_at 到 100 天前 → 90 天保留应全清。
    {
        let conn = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        let old = chrono::Utc::now().timestamp() - 100 * 24 * 3600;
        conn.execute(
            "UPDATE channel_message SET created_at = ?1",
            rusqlite::params![old],
        )
        .unwrap();
    }
    assert_eq!(store.sweep_channel_messages(90).unwrap(), 5);
    assert!(
        store
            .list_channel_messages(dev.id, 0, 100)
            .unwrap()
            .is_empty()
    );
    cleanup(&dir);
}

/// 回归锁（BUG-20261107-025 横向扫）：config 来源 retention_days 只挡 <=0
/// 无上界，`*24*3600` 无受检乘法——debug panic（每日维护任务假死）/
/// release 环绕 → cutoff 漂移（误删全表或漏扫）。饱和语义 = 荒谬大保留窗
/// 什么都不删。
#[test]
fn test_sweep_channel_messages_absurd_retention_saturates() {
    let (store, dir) = temp_store("sweep-saturate");
    store.ensure_default_channels().unwrap();
    let dev = store.get_channel_by_name("#dev").unwrap().unwrap();
    store
        .append_channel_message(NewChannelMessage {
            channel_id: dev.id,
            sender: sys_actor(),
            content: "幸存消息".into(),
            parent_id: None,
            mtype: String::new(),
        })
        .unwrap();

    // 2e14 天：serde 合法 i64，×86400 溢出 i64::MAX（≈9.2e18 / 86400 ≈ 1.07e14）。
    assert_eq!(
        store.sweep_channel_messages(200_000_000_000_000).unwrap(),
        0
    );
    assert_eq!(
        store.list_channel_messages(dev.id, 0, 100).unwrap().len(),
        1,
        "饱和语义 = 荒谬大保留窗什么都不删"
    );
    cleanup(&dir);
}

#[test]
fn test_asset_register_lookup_upsert() {
    let (store, dir) = temp_store("asset-crud");
    assert!(store.lookup_asset("no-such-ref").unwrap().is_none());

    let a = store
        .register_asset(NewAsset {
            ref_name: "report.md".to_string(),
            origin_issue: Some(1),
            sha256: "aaa".to_string(),
            size: 100,
        })
        .unwrap();
    assert_eq!(a.path, "report.md"); // path 恒 = ref
    assert_eq!(a.origin_issue, Some(1));

    // 同 ref 重登记 = 幂等 upsert（新内容覆盖索引）。
    let b = store
        .register_asset(NewAsset {
            ref_name: "report.md".to_string(),
            origin_issue: Some(2),
            sha256: "bbb".to_string(),
            size: 200,
        })
        .unwrap();
    assert_eq!(b.id, a.id);
    let got = store.lookup_asset("report.md").unwrap().unwrap();
    assert_eq!(got.sha256, "bbb");
    assert_eq!(got.size, 200);
    assert_eq!(got.origin_issue, Some(2));
    assert_eq!(store.assets_for_issue(2).unwrap().len(), 1);
    assert!(store.assets_for_issue(1).unwrap().is_empty());

    // 空 ref 拒绝。
    assert!(
        store
            .register_asset(NewAsset {
                ref_name: " ".to_string(),
                origin_issue: None,
                sha256: String::new(),
                size: 0,
            })
            .is_err()
    );
    cleanup(&dir);
}

// BUG-20261219-018 回归锁：登记 chokepoint 过引用名统一闸（sanitize
// 「注册登记与下载端点两侧都过这道」的登记侧）——穿越/分隔符/隐藏名/
// 保留名/空白前导/超长一律 Err 且不入表；合法名不受影响。
#[test]
fn test_register_asset_enforces_ref_gate() {
    let (store, dir) = temp_store("asset-gate");
    assert!(
        store
            .register_asset(NewAsset {
                ref_name: "report.md".to_string(),
                origin_issue: Some(1),
                sha256: "aaa".to_string(),
                size: 1,
            })
            .is_ok(),
        "合法 ref 不受闸影响"
    );
    let bad_refs = [
        "../evil",       // 穿越序列
        "..",            // 纯 ..
        "sub/evil.txt",  // 正斜杠分隔符
        "sub\\evil.txt", // 反斜杠分隔符
        ".hidden",       // 隐藏名
        "con",           // Windows 保留设备名
        " x",            // 空白前导（旧 trim 空检查会放行入库的形态）
    ];
    for bad in bad_refs {
        assert!(
            store
                .register_asset(NewAsset {
                    ref_name: bad.to_string(),
                    origin_issue: None,
                    sha256: String::new(),
                    size: 0,
                })
                .is_err(),
            "ref `{bad}` 必须被登记闸拒绝"
        );
        assert!(
            store.lookup_asset(bad.trim()).unwrap().is_none(),
            "被拒 ref `{bad}` 不得入表"
        );
    }
    let long = format!("{}x", "a".repeat(200));
    assert!(
        store
            .register_asset(NewAsset {
                ref_name: long,
                origin_issue: None,
                sha256: String::new(),
                size: 0,
            })
            .is_err(),
        "超长 ref（>200 字节）必须被登记闸拒绝"
    );
    cleanup(&dir);
}

#[test]
fn test_asset_unbind_uses_reference_counting() {
    let (store, dir) = temp_store("asset-unbind");
    // 同一 ref 绑两个 issue。
    for issue in [1, 2] {
        store
            .register_asset(NewAsset {
                ref_name: "shared.bin".to_string(),
                origin_issue: Some(issue),
                sha256: "s".to_string(),
                size: 1,
            })
            .unwrap();
    }
    store
        .register_asset(NewAsset {
            ref_name: "only-one.bin".to_string(),
            origin_issue: Some(1),
            sha256: "o".to_string(),
            size: 2,
        })
        .unwrap();

    // 解绑 issue 1：shared.bin 仍被 issue 2 引用（不返回），only-one.bin 彻底释放。
    let released = store.unbind_assets_for_issue(1).unwrap();
    assert_eq!(released, vec!["only-one.bin".to_string()]);
    assert!(store.lookup_asset("shared.bin").unwrap().is_some());
    assert!(store.lookup_asset("only-one.bin").unwrap().is_none());

    // 解绑 issue 2：shared.bin 失去最后一个引用 → 释放。
    let released = store.unbind_assets_for_issue(2).unwrap();
    assert_eq!(released, vec!["shared.bin".to_string()]);
    assert!(store.lookup_asset("shared.bin").unwrap().is_none());
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 信封落库（幂等 + seq 台账 + 补拉）
// ---------------------------------------------------------------------------

/// 同 (origin_node, client_msg_id) 重发返回首响，不重复落库；
/// issue 评论与频道消息两路都走一遍。
#[test]
fn test_post_discussion_envelope_idempotent_both_targets() {
    let (store, dir) = temp_store("envelope-idem");
    store.ensure_default_channels().unwrap();
    let issue = store
        .create_issue(NewIssue {
            title: "幂等评论".to_string(),
            ..Default::default()
        })
        .unwrap();
    let dev = store.get_channel_by_name("#dev").unwrap().unwrap();
    let author = Actor::agent("node-b");

    // 首发落库：issue 评论 + 频道消息，各带唯一幂等键。
    let first = store
        .post_discussion_envelope(
            "node-b",
            "u-issue-1",
            crate::models::thread_kind::ISSUE,
            issue.id,
            &author,
            "看一下这个问题",
            None,
            "discussion",
        )
        .unwrap();
    assert!(first.is_new);
    assert_eq!(first.response["comment_id"], first.message_id);
    assert!(first.seq > 0);

    let first_ch = store
        .post_discussion_envelope(
            "node-b",
            "u-ch-1",
            crate::models::thread_kind::CHANNEL,
            dev.id,
            &author,
            "频道里说一句",
            None,
            "text",
        )
        .unwrap();
    assert!(first_ch.is_new);
    assert_eq!(first_ch.response["message_id"], first_ch.message_id);

    // 重发：is_new=false，首响原样返回，库不增长，seq 不推进。
    let dup = store
        .post_discussion_envelope(
            "node-b",
            "u-issue-1",
            crate::models::thread_kind::ISSUE,
            issue.id,
            &author,
            "看一下这个问题",
            None,
            "discussion",
        )
        .unwrap();
    assert!(!dup.is_new);
    assert_eq!(dup.response, first.response);
    assert_eq!(store.list_comments(issue.id).unwrap().len(), 1);

    let dup_ch = store
        .post_discussion_envelope(
            "node-b",
            "u-ch-1",
            crate::models::thread_kind::CHANNEL,
            dev.id,
            &author,
            "频道里说一句",
            None,
            "text",
        )
        .unwrap();
    assert!(!dup_ch.is_new);
    assert_eq!(dup_ch.response, first_ch.response);
    assert_eq!(
        store.list_channel_messages(dev.id, 0, 100).unwrap().len(),
        1
    );

    // 不同 origin 的同 id 不冲突（幂等键按节点隔离）。
    let other = store
        .post_discussion_envelope(
            "node-c",
            "u-issue-1",
            crate::models::thread_kind::ISSUE,
            issue.id,
            &Actor::agent("node-c"),
            "另一节点独立键",
            None,
            "discussion",
        )
        .unwrap();
    assert!(other.is_new);
    assert_eq!(store.list_comments(issue.id).unwrap().len(), 2);

    // 落库失败（不存在的频道）→ 认领行回滚，同 id 重试可成功。
    let err = store
        .post_discussion_envelope(
            "node-d",
            "u-fail-1",
            crate::models::thread_kind::CHANNEL,
            999_999,
            &Actor::agent("node-d"),
            "投不进去",
            None,
            "text",
        )
        .unwrap_err();
    assert!(err.contains("FOREIGN KEY"), "got: {err}");
    let retry = store
        .post_discussion_envelope(
            "node-d",
            "u-fail-1",
            crate::models::thread_kind::CHANNEL,
            dev.id,
            &Actor::agent("node-d"),
            "换个地方再试",
            None,
            "text",
        )
        .unwrap();
    assert!(retry.is_new, "失败回滚后同 id 重试应作为首次处理");
    cleanup(&dir);
}

/// BUG-20261114-031 回归锁：post_discussion_envelope 幂等链路**中途**
/// 失败（② 落库已成功、③ seq 登记失败）必须整体回滚——旧实现无事务，
/// 失败路径只删认领行，② 已写的评论残留，同 id 重试整套重落（重复
/// 评论+重复通知）。既有 FK 失败测试只覆盖「任何写之前失败」分支，本锁
/// 钉的是写了一半之后的回滚语义。
#[test]
fn test_post_discussion_envelope_mid_sequence_failure_rolls_back_completely() {
    let (store, dir) = temp_store("envelope-midfail");
    let issue = store.create_issue(new_issue("中途失败回滚")).unwrap();
    let author = Actor::agent("node-b");

    // SQLite 触发器强制 seq_ledger 写失败（模拟②成功后③失败——触发器
    // 挂在评论/订阅/活动写入**之后**的环节）。
    {
        let raw = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        raw.execute(
            "CREATE TRIGGER force_seq_fail BEFORE INSERT ON seq_ledger
             BEGIN SELECT RAISE(ABORT, 'forced failure'); END;",
            [],
        )
        .unwrap();
    }

    let err = store
        .post_discussion_envelope(
            "node-b",
            "mid-1",
            crate::models::thread_kind::ISSUE,
            issue.id,
            &author,
            "半路失败",
            None,
            "discussion",
        )
        .unwrap_err();
    assert!(err.contains("forced failure"), "got: {err}");

    // ② 已写的评论（连带订阅/活动）必须随事务回滚，不得残留半套。
    assert_eq!(
        store.list_comments(issue.id).unwrap().len(),
        0,
        "中途失败必须整体回滚（旧实现残留评论，同 id 重试即产生重复评论）"
    );

    // 拆除触发器，同 id 重试必须作为全新请求成功，恰好一条评论。
    {
        let raw = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        raw.execute("DROP TRIGGER force_seq_fail;", []).unwrap();
    }
    let retry = store
        .post_discussion_envelope(
            "node-b",
            "mid-1",
            crate::models::thread_kind::ISSUE,
            issue.id,
            &author,
            "重试成功",
            None,
            "discussion",
        )
        .unwrap();
    assert!(retry.is_new, "整体回滚后同 id 重试应作为首次处理");
    assert_eq!(store.list_comments(issue.id).unwrap().len(), 1);
    cleanup(&dir);
}

/// BUG-20261114-031 横向同族回归锁：add_comment 的多写序列（评论+订阅+
/// 活动+N 通知）中途失败（通知插入 RAISE ABORT）必须整体回滚——旧实现
/// 无事务，调用方拿到 Err 但评论/订阅/活动已残留（用户面：报错了评论
/// 却在，重试即重复）。
#[test]
fn test_add_comment_partial_side_effects_rollback_on_failure() {
    let (store, dir) = temp_store("comment-midfail");
    let issue = store.create_issue(new_issue("通知失败回滚")).unwrap();

    // 触发器挂在 notification 写入（序列最后一环）；作者 node-b ≠ 创建者
    // admin（create_issue 自动订阅），评论必然触发 admin 的站内通知。
    {
        let raw = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        raw.execute(
            "CREATE TRIGGER force_notif_fail BEFORE INSERT ON notification
             BEGIN SELECT RAISE(ABORT, 'forced notif failure'); END;",
            [],
        )
        .unwrap();
    }
    let err = store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::agent("node-b"),
            content: "触发通知失败".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap_err();
    assert!(err.contains("forced notif failure"), "got: {err}");
    assert_eq!(
        store.list_comments(issue.id).unwrap().len(),
        0,
        "add_comment 中途失败必须整体回滚（旧实现残留评论+订阅+活动半套）"
    );

    {
        let raw = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        raw.execute("DROP TRIGGER force_notif_fail;", []).unwrap();
    }
    let ok = store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::agent("node-b"),
            content: "重试成功".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    assert!(ok.id > 0);
    assert_eq!(store.list_comments(issue.id).unwrap().len(), 1);
    cleanup(&dir);
}

/// seq 台账：单调递增 + board.sync 增量补拉（的存储侧）。
#[test]
fn test_seq_ledger_and_list_messages_since() {
    let (store, dir) = temp_store("seq-ledger");
    store.ensure_default_channels().unwrap();
    let issue = store
        .create_issue(NewIssue {
            title: "台账".to_string(),
            ..Default::default()
        })
        .unwrap();
    let qa = store.get_channel_by_name("#qa").unwrap().unwrap();

    assert_eq!(store.latest_seq().unwrap(), 0, "空表 latest=0");

    // 三条消息：issue 评论 ×2 + 频道消息 ×1（混排）。
    let p1 = store
        .post_discussion_envelope(
            "node-b",
            "s-1",
            crate::models::thread_kind::ISSUE,
            issue.id,
            &Actor::agent("node-b"),
            "第一条评论",
            None,
            "discussion",
        )
        .unwrap();
    let p2 = store
        .post_discussion_envelope(
            "node-c",
            "s-2",
            crate::models::thread_kind::CHANNEL,
            qa.id,
            &Actor::agent("node-c"),
            "@node-b 频道喊你",
            None,
            "text",
        )
        .unwrap();
    let p3 = store
        .post_discussion_envelope(
            "node-b",
            "s-3",
            crate::models::thread_kind::ISSUE,
            issue.id,
            &Actor::admin("admin"),
            "回复第一条",
            Some(p1.message_id),
            "question",
        )
        .unwrap();
    assert!(
        p1.seq < p2.seq && p2.seq < p3.seq,
        "seq 单调递增: {} {} {}",
        p1.seq,
        p2.seq,
        p3.seq
    );
    assert_eq!(store.latest_seq().unwrap(), p3.seq);

    // 补拉：since=p1.seq → 拿到 p2/p3，含原表内容与发送者。
    let entries = store.list_messages_since(p1.seq, 100).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].seq, p2.seq);
    assert_eq!(entries[0].thread_kind, "channel");
    assert_eq!(entries[0].sender_id, "node-c");
    assert_eq!(entries[0].content, "@node-b 频道喊你");
    assert_eq!(entries[1].seq, p3.seq);
    assert_eq!(entries[1].thread_kind, "issue");
    assert_eq!(entries[1].kind_tag, "question");
    assert_eq!(entries[1].parent_id, Some(p1.message_id));

    // since=0 全量；limit 截断取最早。
    assert_eq!(store.list_messages_since(0, 100).unwrap().len(), 3);
    assert_eq!(store.list_messages_since(0, 2).unwrap().len(), 2);
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// team_memory（集体记忆：蒸馏写闸 + 检索源）
// ---------------------------------------------------------------------------

use crate::models::NewTeamMemory;

fn new_memory(category: &str, scope: &str, content: &str) -> NewTeamMemory {
    NewTeamMemory {
        category: category.to_string(),
        scope: scope.to_string(),
        content: content.to_string(),
        source: "NB-7".to_string(),
        author: "node-a".to_string(),
    }
}

#[test]
fn test_team_memory_add_list_and_scope_normalization() {
    let (store, dir) = temp_store("team-memory-add");
    let (id, merged) = store
        .add_team_memory(new_memory("pitfall", "  Auth  ", "token 过期要刷新"))
        .unwrap();
    assert!(!merged);
    // scope 归一化（trim + 小写）落库。
    let all = store.list_team_memory(None, false).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, id);
    assert_eq!(all[0].scope, "auth");
    assert_eq!(all[0].use_count, 0);
    assert!(!all[0].deprecated);
    // scope 过滤（大小写不敏感）。
    assert_eq!(
        store.list_team_memory(Some("AUTH"), false).unwrap().len(),
        1
    );
    assert_eq!(
        store.list_team_memory(Some("nope"), false).unwrap().len(),
        0
    );
    // 空 scope/content 拒绝（蒸馏纪律兜底）。
    assert!(
        store
            .add_team_memory(new_memory("pitfall", "  ", "x"))
            .is_err()
    );
    assert!(
        store
            .add_team_memory(new_memory("pitfall", "auth", "   "))
            .is_err()
    );
    cleanup(&dir);
}

#[test]
fn test_team_memory_dedup_merges_into_old_entry() {
    let (store, dir) = temp_store("team-memory-dedup");
    let (id1, _) = store
        .add_team_memory(new_memory("pitfall", "auth", "token 过期要刷新"))
        .unwrap();
    // 完全相同 → 并进旧条目。
    let (id2, merged2) = store
        .add_team_memory(new_memory("pattern", "auth", "token 过期要刷新"))
        .unwrap();
    assert!(merged2);
    assert_eq!(id2, id1);
    // 空格差异视为重复。
    let (_, merged3) = store
        .add_team_memory(new_memory("pitfall", "auth", "token  过期要刷新"))
        .unwrap();
    assert!(merged3);
    // 内容互为包含（子串）→ 从宽并入。
    let (_, merged4) = store
        .add_team_memory(new_memory(
            "pitfall",
            "auth",
            "token 过期要刷新，先刷新再重试",
        ))
        .unwrap();
    assert!(merged4);
    // 不同 scope 不合并。
    let (_, merged5) = store
        .add_team_memory(new_memory("pitfall", "db", "token 过期要刷新"))
        .unwrap();
    assert!(!merged5);
    // 旧条目 use_count=3（三次并入）；总数 2（auth 原条 + db 新条）。
    let all = store.list_team_memory(None, false).unwrap();
    assert_eq!(all.len(), 2);
    let merged_entry = all.iter().find(|e| e.id == id1).unwrap();
    assert_eq!(merged_entry.use_count, 3);
    // 并进旧条目时 category/source/author 不变（旧条目身份稳定）。
    assert_eq!(merged_entry.category, "pitfall");
    cleanup(&dir);
}

#[test]
fn test_team_memory_search_mark_deprecate_remove() {
    let (store, dir) = temp_store("team-memory-lifecycle");
    let (id1, _) = store
        .add_team_memory(new_memory("pitfall", "auth", "token 过期要刷新"))
        .unwrap();
    let (id2, _) = store
        .add_team_memory(new_memory("pattern", "rust", "先 cargo check 再改"))
        .unwrap();
    // 关键词检索（scope/content/source 命中）。
    assert_eq!(store.search_team_memory("过期").unwrap().len(), 1);
    assert_eq!(store.search_team_memory("RUST").unwrap().len(), 1);
    assert_eq!(store.search_team_memory("NB-7").unwrap().len(), 2);
    // use_count 批量计数（注入端调用）。
    store.mark_team_memory_used(&[id1, id1, id2]).unwrap();
    let all = store.list_team_memory(None, false).unwrap();
    assert_eq!(all[0].id, id1, "use_count 降序排前");
    assert_eq!(all[0].use_count, 2);
    // 软删后列表默认滤掉；include_deprecated 可见。
    store.set_team_memory_deprecated(id1, true).unwrap();
    assert_eq!(store.list_team_memory(None, false).unwrap().len(), 1);
    let with_dep = store.list_team_memory(None, true).unwrap();
    assert_eq!(with_dep.len(), 2);
    assert!(with_dep.iter().find(|e| e.id == id1).unwrap().deprecated);
    // 不存在的 id 报错。
    assert!(store.set_team_memory_deprecated(9999, true).is_err());
    assert!(store.remove_team_memory(9999).is_err());
    // 彻底删除。
    store.remove_team_memory(id2).unwrap();
    assert_eq!(store.list_team_memory(None, true).unwrap().len(), 1);
    cleanup(&dir);
}

#[test]
fn test_team_memory_migration_preserves_existing_data() {
    // v8 迁移幂等：旧库（含 issue 数据）打开后 team_memory 表在场且旧数据
    // 完好（user_version 迁移链回归）。
    let (store, dir) = temp_store("team-memory-migration");
    let issue = store.create_issue(new_issue("迁移前的 issue")).unwrap();
    store
        .add_team_memory(new_memory("convention", "board", "经验先落库"))
        .unwrap();
    drop(store);
    // 重新打开同一库。
    let store2 = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    assert_eq!(store2.list_team_memory(None, false).unwrap().len(), 1);
    assert!(store2.get_issue(issue.id).is_ok());
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 全自动流转：auto_plan serde 兼容 + project.status 宽容读取
// ---------------------------------------------------------------------------

#[test]
fn test_autopilot_serde_roundtrip_auto_plan_default() {
    // 存量 JSON（无 auto_plan 键）→ 反序列化 false（行为不变）；显式 true
    // 透传；序列化带键。
    let legacy = r#"{"id":1,"name":"日报","cron":"0 9 * * *","title":"t","priority":1,
        "project_id":null,"target":"","enabled":true,"cron_job_id":null,
        "last_run_at":null,"created_at":0,"updated_at":0}"#;
    let ap: Autopilot = serde_json::from_str(legacy).unwrap();
    assert!(
        !ap.auto_plan,
        "缺省必须反序列化为 false（存量规则行为不变）"
    );
    let mut ap = ap;
    ap.auto_plan = true;
    let json = serde_json::to_string(&ap).unwrap();
    assert!(
        json.contains("\"auto_plan\":true"),
        "序列化应带 auto_plan 键: {json}"
    );
}

#[test]
fn test_autopilot_acceptance_criteria_roundtrip() {
    // F-：验收标准字段 create/update 全链 round-trip + 空串归一 None。
    let (store, _dir) = temp_store("autopilot-acceptance");

    // create 带 → Some；不填（None）→ 读回 None（DB 存 ''）。
    let mut n = new_ap("带标准");
    n.acceptance_criteria = Some("报告包含三项指标".to_string());
    let ap = store.create_autopilot(&n).unwrap();
    assert_eq!(ap.acceptance_criteria.as_deref(), Some("报告包含三项指标"));
    let ap_none = store.create_autopilot(&new_ap("无标准")).unwrap();
    assert_eq!(ap_none.acceptance_criteria, None);

    // update 覆盖 / 清空（Some("")）/ 不改（None）。
    let ap = store
        .update_autopilot(
            ap.id,
            &AutopilotPatch {
                acceptance_criteria: Some("新标准".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(ap.acceptance_criteria.as_deref(), Some("新标准"));
    let cleared = store
        .update_autopilot(
            ap.id,
            &AutopilotPatch {
                acceptance_criteria: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cleared.acceptance_criteria, None, "Some(\"\") = 清空");
    let untouched = store
        .update_autopilot(
            cleared.id,
            &AutopilotPatch {
                name: Some("改名".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        untouched.acceptance_criteria, None,
        "patch None = 不改（保持清空态）"
    );

    // 旧库迁移兼容：v14 存量行（无该列）经 ALTER DEFAULT '' 落地 → 读回 None。
    let legacy_json = r#"{"id":9,"name":"老规则","cron":"0 9 * * *","title":"t","priority":1,
        "project_id":null,"target":"","enabled":true,"auto_plan":false,"cron_job_id":null,
        "last_run_at":null,"created_at":0,"updated_at":0}"#;
    let legacy: Autopilot = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(
        legacy.acceptance_criteria, None,
        "存量 JSON 缺键反序列化为 None（行为不变）"
    );
}

#[test]
fn test_autopilot_session_key_roundtrip() {
    // （三期）：父会话绑定字段 create/update 全链
    // round-trip + 空串归一 None + 存量 JSON 缺键反序列化 None。
    let (store, dir) = temp_store("autopilot-session-key");

    // create 带 → Some；不填（None）→ 读回 None（DB 存 ''）。
    let mut n = new_ap("带绑定");
    n.session_key = Some("agent:main:session:l23store".to_string());
    let ap = store.create_autopilot(&n).unwrap();
    assert_eq!(
        ap.session_key.as_deref(),
        Some("agent:main:session:l23store")
    );
    let ap_none = store.create_autopilot(&new_ap("无绑定")).unwrap();
    assert_eq!(ap_none.session_key, None);

    // update 覆盖 / 清空（Some("")）/ 不改（None）。
    let ap = store
        .update_autopilot(
            ap.id,
            &AutopilotPatch {
                session_key: Some("k2".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(ap.session_key.as_deref(), Some("k2"));
    let cleared = store
        .update_autopilot(
            ap.id,
            &AutopilotPatch {
                session_key: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cleared.session_key, None, "Some(\"\") = 清空");
    let untouched = store
        .update_autopilot(
            cleared.id,
            &AutopilotPatch {
                name: Some("改名".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        untouched.session_key, None,
        "patch None = 不改（保持清空态）"
    );

    // 跨连接持久化复核：重开同一 DB 读回（真相源在盘上）。
    let db = dir.join("board.db");
    drop(store);
    let reopened = BoardStore::open(&db, "NB").unwrap();
    let rules = reopened.list_autopilots().unwrap();
    let bound = rules.iter().find(|a| a.id == cleared.id).unwrap();
    assert_eq!(bound.session_key, None);
    let other = rules.iter().find(|a| a.id == ap_none.id).unwrap();
    assert_eq!(other.session_key, None);

    // 存量 JSON（v22 前，无 session_key 键）→ 反序列化 None（行为不变）。
    let legacy_json = r#"{"id":9,"name":"老规则","cron":"0 9 * * *","title":"t","priority":1,
        "project_id":null,"target":"","enabled":true,"auto_plan":false,"cron_job_id":null,
        "last_run_at":null,"created_at":0,"updated_at":0}"#;
    let legacy: Autopilot = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(
        legacy.session_key, None,
        "存量 JSON 缺键反序列化为 None（行为不变）"
    );
    cleanup(&dir);
}

#[test]
fn test_project_status_lenient_read_unknown_value() {
    // 存量库里的未知 status 字符串 → 读取宽容映射 active（WARN 一次），
    // 不炸不拒读。
    let (store, dir) = temp_store("project-status-lenient");
    let pid = store
        .create_project(
            "老项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    // 直接 SQL 改成词表外的值（模拟存量的自由字符串时代遗留数据）。
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE project SET status = 'frozen_weird' WHERE id = ?1",
            params![pid],
        )
        .unwrap();
    }
    let p = store.get_project(pid).unwrap();
    assert_eq!(p.status, "active", "未知值读取时宽容映射 active");
    // 未知值写不进去（update_project 对词表外 loud 拒绝）。
    assert!(
        store
            .update_project(
                pid,
                &crate::models::ProjectPatch {
                    status: Some("another_weird".to_string()),
                    ..Default::default()
                }
            )
            .is_err()
    );
    cleanup(&dir);
}

// -- 回归（全自动流转 UAT 抓真 bug 后钉死）--

/// 同秒派发乱序回归：`dispatched_at` 秒级精度下，同一秒内连续 insert 的
/// 多条派发必须按插入序读回（rowid 序），"最新派发"不得被随机 UUID 决胜
/// 打乱—— 连续同节点判定与回调路由都吃这个序（cluster-uat 实测）。
#[test]
fn test_dispatch_list_order_is_insertion_order_within_same_second() {
    let (store, dir) = temp_store("dispatch-order");
    let issue = store.create_issue(new_issue("同秒三连派")).unwrap();
    store
        .insert_dispatch("task-zzz", issue.id, "node-b", &admin())
        .unwrap();
    store
        .insert_dispatch("task-aaa", issue.id, "node-c", &admin())
        .unwrap();
    store
        .insert_dispatch("task-mmm", issue.id, "node-d", &admin())
        .unwrap();
    let list = store.list_dispatches(issue.id).unwrap();
    let workers: Vec<&str> = list.iter().map(|d| d.worker_id.as_str()).collect();
    assert_eq!(
        workers,
        vec!["node-b", "node-c", "node-d"],
        "同秒多条派发按插入序读回（不受 task_id UUID 排序影响）"
    );
    // 活跃派发取最新插入的（回调写回路由语义）。
    let active = store.get_active_dispatch(issue.id).unwrap().unwrap();
    assert_eq!(active.worker_id, "node-d");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 项目级验收标准（v10 列）round-trip：create 写入 → get 读回；patch 更新；
/// 缺省为空串。
#[test]
fn test_project_acceptance_criteria_roundtrip() {
    let (store, dir) = temp_store("project-ac");
    let p = store
        .create_project(
            "带标准项目",
            "说明",
            None,
            "🚀",
            "交付说明文本。\n<REVIEW_FAIL>",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(p.acceptance_criteria, "交付说明文本。\n<REVIEW_FAIL>");
    // 缺省空串。
    let p2 = store
        .create_project(
            "无标准项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(p2.acceptance_criteria, "");
    // patch 更新。
    let updated = store
        .update_project(
            p.id,
            &crate::models::ProjectPatch {
                acceptance_criteria: Some("新标准".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(updated.acceptance_criteria, "新标准");
    // patch None 不动。
    let untouched = store.get_project(p.id).unwrap();
    assert_eq!(untouched.acceptance_criteria, "新标准");
    let _ = std::fs::remove_dir_all(&dir);
}

// -- 决策流审计（全自动流转）--

/// list_recent_activity：JOIN 补齐单号/标题、按 id 倒序、limit 截断、
/// action 过滤只留 auto_decide 词表。
#[test]
fn test_audit_list_recent_activity_filter_and_limit() {
    let (store, dir) = temp_store("audit-list");
    let a = store.create_issue(new_issue("决策甲")).unwrap();
    let b = store.create_issue(new_issue("决策乙")).unwrap();
    store
        .add_activity(
            a.id,
            &admin(),
            "auto_decide",
            Some(r#"{"decision":"auto_accept"}"#),
        )
        .unwrap();
    store
        .add_activity(
            b.id,
            &admin(),
            "auto_decide",
            Some(r#"{"decision":"redispatch"}"#),
        )
        .unwrap();
    // 非 auto_decide 词表行（状态变更）不应进决策流。
    store
        .add_activity(a.id, &admin(), "status_change", Some("x"))
        .unwrap();
    store
        .add_activity(
            b.id,
            &admin(),
            "auto_decide",
            Some(r#"{"decision":"escalate_human"}"#),
        )
        .unwrap();

    // 全量倒序 + JOIN 字段。
    let rows = store.list_recent_activity(500, None).unwrap();
    let auto: Vec<_> = rows
        .iter()
        .filter(|r| r.activity.action == "auto_decide")
        .collect();
    assert_eq!(auto.len(), 3);
    assert_eq!(auto[0].issue_title, "决策乙");
    assert_eq!(auto[2].issue_number, a.number);
    assert_eq!(
        auto[0].activity.details.as_deref(),
        Some(r#"{"decision":"escalate_human"}"#)
    );

    // limit 截断取最新。
    let top1 = store.list_recent_activity(1, None).unwrap();
    assert_eq!(top1.len(), 1);
    assert_eq!(top1[0].activity.action, "auto_decide");
    assert_eq!(top1[0].issue_title, "决策乙");

    // action 过滤。
    let filtered = store
        .list_recent_activity(500, Some("status_change"))
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].activity.action, "status_change");
    let _ = std::fs::remove_dir_all(&dir);
}

/// list_recent_activity_paged：offset 翻页（F- 刷屏挤占窗口时仍可翻到
/// 最新——ORDER BY id DESC LIMIT ? OFFSET ?）。
#[test]
fn test_audit_list_recent_activity_paged_offset() {
    let (store, dir) = temp_store("audit-list-paged");
    let a = store.create_issue(new_issue("翻页甲")).unwrap();
    for i in 0..5 {
        store
            .add_activity(
                a.id,
                &admin(),
                "auto_decide",
                Some(&format!(r#"{{"n":{i}}}"#)),
            )
            .unwrap();
    }
    // 第 1 页（最新 2 条）+ 第 2 页（offset=2）+ 第 3 页（offset=4）拼起来
    // 是全量倒序。
    let page1 = store
        .list_recent_activity_paged(2, 0, Some("auto_decide"))
        .unwrap();
    let page2 = store
        .list_recent_activity_paged(2, 2, Some("auto_decide"))
        .unwrap();
    let page3 = store
        .list_recent_activity_paged(2, 4, Some("auto_decide"))
        .unwrap();
    assert_eq!(page1.len(), 2);
    assert_eq!(page2.len(), 2);
    assert_eq!(page3.len(), 1);
    let full = store
        .list_recent_activity_paged(500, 0, Some("auto_decide"))
        .unwrap();
    let ids: Vec<i64> = full.iter().map(|r| r.activity.id).collect();
    assert_eq!(
        ids,
        vec![
            page1[0].activity.id,
            page1[1].activity.id,
            page2[0].activity.id,
            page2[1].activity.id,
            page3[0].activity.id,
        ]
    );
    // offset 超出总量 = 空页（不炸）。
    assert!(
        store
            .list_recent_activity_paged(2, 999, Some("auto_decide"))
            .unwrap()
            .is_empty()
    );
    // 旧签名（无 offset）行为不变：等价 offset=0。
    let legacy = store
        .list_recent_activity(500, Some("auto_decide"))
        .unwrap();
    assert_eq!(legacy.len(), full.len());
    let _ = std::fs::remove_dir_all(&dir);
}

/// rollback_decision：done 单回滚 → in_review + 系统评论 + 活动记录；
/// 非 auto_decide 拒；已非 done 拒（再回滚防重）；activity 不存在拒。
#[test]
fn test_audit_rollback_done_to_in_review_and_reentry_rejected() {
    let (store, dir) = temp_store("audit-rollback");
    let mut issue = store.create_issue(new_issue("自动收货回滚")).unwrap();
    store
        .add_activity(
            issue.id,
            &admin(),
            "auto_decide",
            Some(r#"{"decision":"auto_accept","verdict":"PASS"}"#),
        )
        .unwrap();
    // 非 auto_decide 活动不能回滚。
    store
        .add_activity(issue.id, &admin(), "status_change", Some("x"))
        .unwrap();
    let noise = store
        .list_recent_activity(1, Some("status_change"))
        .unwrap()[0]
        .activity
        .id;
    assert!(store.rollback_decision(noise).is_err());

    // 推到 done（模拟自动收货后的状态）。
    store
        .transition_issue(issue.id, IssueStatus::Done, &admin())
        .unwrap();
    let activity_id = store.list_recent_activity(1, Some("auto_decide")).unwrap()[0]
        .activity
        .id;

    let rolled = store.rollback_decision(activity_id).unwrap();
    assert_eq!(rolled.status, IssueStatus::InReview);
    issue = store.get_issue(issue.id).unwrap();
    assert_eq!(issue.status, IssueStatus::InReview);

    // 系统评论 + 回滚活动已落。
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("审计回滚")),
        "回滚必须留系统评论"
    );
    let acts = store
        .list_recent_activity(500, Some("status_changed"))
        .unwrap();
    assert!(
        acts.iter().any(|r| r
            .activity
            .details
            .as_deref()
            .unwrap_or("")
            .contains("audit_rollback")),
        "回滚必须留 status_changed 活动"
    );

    // 再回滚拒：单已退回 in_review，非 done。
    let err = store.rollback_decision(activity_id).unwrap_err();
    assert!(err.contains("done"), "再回滚应拒绝：{err}");

    // activity 不存在拒。
    assert!(store.rollback_decision(999_999).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// rollback_done_to_in_review（修复）：done 单 bypass 回滚到
/// in_review + 系统评论 + status_changed 审计；非 done 幂等返回
/// Ok(false)（T-XFER-5 首轮实机实证：普通 transition_issue 对
/// done→in_review loud 拒绝，回滚静默失败、单据假性收货）。
#[test]
fn test_done_rollback_bypass_to_in_review() {
    let (store, dir) = temp_store("done-rollback");
    let issue = store.create_issue(new_issue("超限转人工")).unwrap();

    // 非 done：无需回滚（幂等 false，不报错）。
    assert!(
        !store
            .rollback_done_to_in_review(issue.id, "测试：非 done")
            .unwrap()
    );

    // 推到 done → bypass 回滚成功。
    store
        .transition_issue(issue.id, IssueStatus::Done, &admin())
        .unwrap();
    assert!(
        store
            .rollback_done_to_in_review(issue.id, "执行档案超护栏")
            .unwrap()
    );
    let rolled = store.get_issue(issue.id).unwrap();
    assert_eq!(rolled.status, IssueStatus::InReview);

    // 系统评论 + status_changed 审计留痕。
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("终态回滚")),
        "回滚必须留系统评论"
    );
    let acts = store
        .list_recent_activity(500, Some("status_changed"))
        .unwrap();
    assert!(
        acts.iter().any(|r| r
            .activity
            .details
            .as_deref()
            .unwrap_or("")
            .contains("done_rollback")),
        "回滚必须留 status_changed 活动"
    );

    // 不存在的 issue：loud 拒。
    assert!(store.rollback_done_to_in_review(999_999, "x").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// / + （看板项目档案 goal）：IssueFilter 排除旗标 + 取消单清理
// ---------------------------------------------------------------------------

/// 三个排除旗标逐个生效 + 组合（Default=false：内部调用方全量可）。
#[test]
fn test_issue_filter_exclusion_flags() {
    let (store, dir) = temp_store("filter-exclusion");
    let proj = store
        .create_project(
            "归档项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let mut in_proj = new_issue("项目子单");
    in_proj.project_id = Some(proj.id);
    let a = store.create_issue(in_proj).unwrap().id;
    let b = store.create_issue(new_issue("独立单")).unwrap().id;
    let c = store.create_issue(new_issue("取消单")).unwrap().id;
    store
        .transition_issue(c, IssueStatus::Cancelled, &admin())
        .unwrap();
    store.bulk_archive_cancelled(&[c], &admin()).unwrap();
    // 归档项目。
    store
        .update_project(
            proj.id,
            &ProjectPatch {
                status: Some("archived".into()),
                ..Default::default()
            },
        )
        .unwrap();

    let ids_of = |f: &IssueFilter| -> Vec<i64> {
        let mut v: Vec<i64> = store
            .list_issues(f)
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        v.sort();
        v
    };

    // Default：全量可见（内部调用方语义不变）。
    let mut all = ids_of(&IssueFilter::default());
    all.sort();
    assert_eq!(all, vec![a, b, c]);

    // 只排归档项目子单。
    let f = IssueFilter {
        exclude_archived_projects: true,
        ..Default::default()
    };
    assert_eq!(ids_of(&f), vec![b, c]);

    // 只排已取消单。
    let f = IssueFilter {
        exclude_cancelled: true,
        ..Default::default()
    };
    assert_eq!(ids_of(&f), vec![a, b]);

    // 只排 hidden 单（永久收起，无放行口）。
    let f = IssueFilter {
        exclude_hidden: true,
        ..Default::default()
    };
    assert_eq!(ids_of(&f), vec![a, b]);

    // 三旗标全开（WSAPI issue.list 默认形态）：只剩独立活跃单。
    let f = IssueFilter {
        exclude_archived_projects: true,
        exclude_cancelled: true,
        exclude_hidden: true,
        ..Default::default()
    };
    assert_eq!(ids_of(&f), vec![b]);
    cleanup(&dir);
}

/// bulk_archive_cancelled：取消单打 hidden → 列表消失；happy/幂等；
/// 非取消单（含混批）整体拒绝不部分落账；逐单审计。
#[test]
fn test_bulk_archive_cancelled() {
    let (store, dir) = temp_store("bulk-archive");
    let i1 = store.create_issue(new_issue("取消甲")).unwrap();
    let i2 = store.create_issue(new_issue("取消乙")).unwrap();
    let live = store.create_issue(new_issue("活单")).unwrap();
    for id in [i1.id, i2.id] {
        store
            .transition_issue(id, IssueStatus::Cancelled, &admin())
            .unwrap();
    }

    // happy：两单打标。
    let out = store
        .bulk_archive_cancelled(&[i1.id, i2.id], &admin())
        .unwrap();
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|i| i.hidden));
    for id in [i1.id, i2.id] {
        assert!(store.get_issue(id).unwrap().hidden);
    }

    // 列表层面：exclude_hidden 后消失，exclude_cancelled 同样消失。
    let f = IssueFilter {
        exclude_hidden: true,
        ..Default::default()
    };
    let left: Vec<i64> = store
        .list_issues(&f)
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(left, vec![live.id]);

    // 幂等：已 hidden 的取消单重复清理不炸。
    let again = store.bulk_archive_cancelled(&[i1.id], &admin()).unwrap();
    assert_eq!(again.len(), 1);
    assert!(again[0].hidden);

    // 非取消单拒绝（单发）。
    let err = store
        .bulk_archive_cancelled(&[live.id], &admin())
        .unwrap_err();
    assert!(err.contains("不是已取消单"), "拒绝文案：{err}");
    assert!(!store.get_issue(live.id).unwrap().hidden);

    // 混批整体拒绝、不部分落账（live 不被误标，i2 状态不变）。
    let err = store
        .bulk_archive_cancelled(&[i2.id, live.id], &admin())
        .unwrap_err();
    assert!(err.contains("不是已取消单"), "混批拒绝文案：{err}");
    assert!(!store.get_issue(live.id).unwrap().hidden);
    assert!(
        store.get_issue(i2.id).unwrap().hidden,
        "已清理单不受混批失败影响"
    );

    // 不存在的 id 拒绝。
    assert!(store.bulk_archive_cancelled(&[999_999], &admin()).is_err());

    // 逐单审计：happy 两次（首批 + 幂等补跑）→ i1 恰 2 条 issue_bulk_archive。
    let acts = store
        .list_recent_activity(100, Some("issue_bulk_archive"))
        .unwrap();
    let i1_acts = acts.iter().filter(|r| r.activity.issue_id == i1.id).count();
    let i2_acts = acts.iter().filter(|r| r.activity.issue_id == i2.id).count();
    assert_eq!(i1_acts, 2, "i1 审计条数：{i1_acts}");
    assert_eq!(i2_acts, 1, "i2 审计条数：{i2_acts}");
    assert!(
        acts.iter().all(|r| r
            .activity
            .details
            .as_deref()
            .unwrap_or("")
            .contains("永久收起")),
        "审计 details 应带清理语义"
    );
    cleanup(&dir);
}

// -- 项目档案目录（看板项目档案 goal）--

#[test]
fn test_project_directory_bind_and_readback() {
    let (store, dir) = temp_store("project-directory");
    // 绑定写入 + 读回（create_project 唯一写入口）。目录字符串原样存
    // （store 不做平台化改写）。
    let p = store
        .create_project(
            "档案项目",
            "",
            None,
            "",
            "",
            Some("X:/archives/p1"),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(p.directory.as_deref(), Some("X:/archives/p1"));
    let got = store.get_project(p.id).unwrap();
    assert_eq!(got.directory.as_deref(), Some("X:/archives/p1"));
    // list_projects 同样投影。
    assert!(
        store
            .list_projects()
            .unwrap()
            .iter()
            .all(|x| x.id != p.id || x.directory.is_some())
    );
    // None = 存量形态。
    let legacy = store
        .create_project(
            "存量项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(legacy.directory, None);
    // 绑定不可变：update_project 改名不改目录，patch 无 directory 字段可写。
    store
        .update_project(
            p.id,
            &ProjectPatch {
                name: Some("改名后的项目".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    let renamed = store.get_project(p.id).unwrap();
    assert_eq!(renamed.name, "改名后的项目");
    assert_eq!(
        renamed.directory.as_deref(),
        Some("X:/archives/p1"),
        "改名不改目录"
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// /：冲突冻结 + 待补合并队列
// ---------------------------------------------------------------------------

#[test]
fn test_conflict_freeze_roundtrip_and_default_off() {
    let (store, dir) = temp_store("conflict-freeze");
    let p = store
        .create_project(
            "冻结项目",
            "",
            None,
            "",
            "",
            Some("X:/archives/fz"),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    // 默认不冻结。
    assert!(!store.get_project(p.id).unwrap().conflict_frozen);
    // 置位。
    store.set_project_conflict_frozen(p.id, true).unwrap();
    assert!(store.get_project(p.id).unwrap().conflict_frozen);
    // 解除。
    store.set_project_conflict_frozen(p.id, false).unwrap();
    assert!(!store.get_project(p.id).unwrap().conflict_frozen);
    cleanup(&dir);
}

#[test]
fn test_unfreeze_preserves_pending_merges() {
    // 关键语义：解除冻结**不清** pending_merges——队列由补合并逐条
    // pop 消费；提前清空会让冻结期交付静默丢失。
    let (store, dir) = temp_store("unfreeze-keeps-queue");
    let p = store
        .create_project(
            "队列项目",
            "",
            None,
            "",
            "",
            Some("X:/archives/q"),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    store
        .append_pending_merge(
            p.id,
            crate::models::PendingMerge {
                task_id: "task-1".into(),
                issue_id: 11,
                placement_dir: "/tmp/placement-a".into(),
                reason: "conflict_freeze".into(),
                parked_at_ms: 1_000,
            },
        )
        .unwrap();
    store.set_project_conflict_frozen(p.id, true).unwrap();
    store.set_project_conflict_frozen(p.id, false).unwrap();
    let project = store.get_project(p.id).unwrap();
    assert_eq!(project.pending_merges.len(), 1, "解冻不得清队列");
    assert_eq!(project.pending_merges[0].task_id, "task-1");
    cleanup(&dir);
}

#[test]
fn test_pending_merge_append_pop_fifo() {
    let (store, dir) = temp_store("pending-fifo");
    let p = store
        .create_project(
            "FIFO 项目",
            "",
            None,
            "",
            "",
            Some("X:/archives/fifo"),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    // 空队列 pop → None。
    assert!(store.pop_pending_merge(p.id).unwrap().is_none());
    let mk = |tid: &str, issue: i64| crate::models::PendingMerge {
        task_id: tid.into(),
        issue_id: issue,
        placement_dir: format!("/tmp/{tid}"),
        reason: "conflict_freeze".into(),
        parked_at_ms: 42,
    };
    store.append_pending_merge(p.id, mk("t-a", 1)).unwrap();
    store.append_pending_merge(p.id, mk("t-b", 2)).unwrap();
    // FIFO：先登记先消费。
    let first = store.pop_pending_merge(p.id).unwrap().unwrap();
    assert_eq!(first.task_id, "t-a");
    let second = store.pop_pending_merge(p.id).unwrap().unwrap();
    assert_eq!(second.task_id, "t-b");
    // 消费完 → None。
    assert!(store.pop_pending_merge(p.id).unwrap().is_none());
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// SAN-06/07/08（横扫加固）：后代闭包 / reopen 依赖闸
// ---------------------------------------------------------------------------

/// 三层链 P→A→B（父子边）。Subtree 闭包返回全部后代；中间层置 done 后
/// 仍穿透返回 B（终态过滤是调用方语义，不是遍历语义）。
#[test]
fn test_descendants_subtree_penetrates_terminal() {
    let (store, dir) = temp_store("desc-subtree");
    let p = store.create_issue(new_issue("父")).unwrap();
    let a = store
        .create_issue(NewIssue {
            parent_issue_id: Some(p.id),
            ..new_issue("子")
        })
        .unwrap();
    let b = store
        .create_issue(NewIssue {
            parent_issue_id: Some(a.id),
            ..new_issue("孙")
        })
        .unwrap();

    let got = store.descendants(&[p.id], DescendantEdges::Subtree);
    let mut ids: Vec<i64> = got.iter().map(|i| i.id).collect();
    ids.sort();
    assert_eq!(ids, vec![a.id, b.id], "Subtree = 全部父子后代");

    // 穿透终态：A done 后 B 仍在闭包里（SAN-06 冻结缺口的可见性根基）。
    store
        .transition_issue(a.id, IssueStatus::InProgress, &admin())
        .unwrap();
    store
        .transition_issue(a.id, IssueStatus::InReview, &admin())
        .unwrap();
    store
        .transition_issue(a.id, IssueStatus::Done, &admin())
        .unwrap();
    let got = store.descendants(&[p.id], DescendantEdges::Subtree);
    assert!(got.iter().any(|i| i.id == b.id), "done 中间层不得截断遍历");
    cleanup(&dir);
}

/// 依赖边只在 CascadeUnion 展开：Y 的 dependent X 进级联闭包、不进子树
/// 闭包（收口完成度不被跨树在途依赖污染）。
#[test]
fn test_descendants_cascade_union_includes_dependency_edges() {
    let (store, dir) = temp_store("desc-cascade");
    let y = store.create_issue(new_issue("上游")).unwrap();
    let x = store.create_issue(new_issue("下游")).unwrap();
    store.set_issue_dependencies(x.id, &[y.id]).unwrap();

    let subtree = store.descendants(&[y.id], DescendantEdges::Subtree);
    assert!(!subtree.iter().any(|i| i.id == x.id), "依赖边不进子树闭包");

    let cascade = store.descendants(&[y.id], DescendantEdges::CascadeUnion);
    assert!(cascade.iter().any(|i| i.id == x.id), "依赖边进级联闭包");
    // root 自身不在结果里。
    assert!(!cascade.iter().any(|i| i.id == y.id), "不含 root 自身");
    cleanup(&dir);
}

/// 防环：双向依赖（手工建单可造）不挂死、每节点只出一次。
#[test]
fn test_descendants_cycle_guard() {
    let (store, dir) = temp_store("desc-cycle");
    let a = store.create_issue(new_issue("环A")).unwrap();
    let b = store.create_issue(new_issue("环B")).unwrap();
    store.set_issue_dependencies(a.id, &[b.id]).unwrap();
    store.set_issue_dependencies(b.id, &[a.id]).unwrap();

    let got = store.descendants(&[a.id], DescendantEdges::CascadeUnion);
    assert_eq!(got.len(), 1, "环被 visited 截断");
    assert_eq!(got[0].id, b.id);
    cleanup(&dir);
}

/// SAN-07：上游依赖仍 cancelled 时本单不可单独 reopen；上游恢复后才放行。
#[test]
fn test_reopen_rejected_while_upstream_cancelled() {
    let (store, dir) = temp_store("reopen-dep");
    let up = store.create_issue(new_issue("上游")).unwrap();
    let down = store.create_issue(new_issue("下游")).unwrap();
    store.set_issue_dependencies(down.id, &[up.id]).unwrap();

    // store 层直落终态（级联在 handler 层，此处构造的是「级联后残局」）。
    store
        .transition_issue(up.id, IssueStatus::Cancelled, &admin())
        .unwrap();
    store
        .transition_issue(down.id, IssueStatus::Cancelled, &admin())
        .unwrap();

    // 下游先复活 → 拒（上游还死着，复活即永久 backlog 僵尸）。
    let err = store
        .reopen_issue(down.id, &admin())
        .expect_err("upstream cancelled must block reopen");
    assert!(err.contains("上游依赖"), "{err}");

    // 先恢复上游 → 下游 reopen 放行。
    store.reopen_issue(up.id, &admin()).unwrap();
    store.reopen_issue(down.id, &admin()).unwrap();
    assert_eq!(
        store.get_issue(down.id).unwrap().status,
        IssueStatus::Backlog
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 集群专业职能框架：required_profession 落库 round-trip
// ---------------------------------------------------------------------------

#[test]
fn test_required_profession_roundtrip_and_blank_to_none() {
    let (store, dir) = temp_store("profession-roundtrip");
    let mut ni = new_issue("职能子单");
    ni.required_profession = Some("dev:cpp".into());
    let issue = store.create_issue(ni).unwrap();
    let back = store.get_issue(issue.id).unwrap();
    assert_eq!(back.required_profession.as_deref(), Some("dev:cpp"));

    // 空白 → NULL（不限职能），与 required_role 同款归一。
    let mut ni = new_issue("空白职能");
    ni.required_profession = Some("   ".into());
    let issue = store.create_issue(ni).unwrap();
    let back = store.get_issue(issue.id).unwrap();
    assert_eq!(back.required_profession, None);

    // 未带职能的 issue 读回 None（v17 迁移存量行同形态）。
    let plain = store.create_issue(new_issue("无职能")).unwrap();
    let back = store.get_issue(plain.id).unwrap();
    assert_eq!(back.required_profession, None);

    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 环境能力硬条件：required_capabilities 落库 round-trip
// ---------------------------------------------------------------------------

#[test]
fn test_required_capabilities_roundtrip_and_empty_to_null() {
    let (store, dir) = temp_store("caps-roundtrip");
    let mut ni = new_issue("能力子单");
    ni.required_capabilities = vec!["chrome".into(), "docker".into()];
    let issue = store.create_issue(ni).unwrap();
    let back = store.get_issue(issue.id).unwrap();
    assert_eq!(back.required_capabilities, vec!["chrome", "docker"]);

    // 空数组 → NULL（行上不落 "[]"），读回空 = 无能力需求。
    let mut ni = new_issue("空能力");
    ni.required_capabilities = Vec::new();
    let issue = store.create_issue(ni).unwrap();
    let back = store.get_issue(issue.id).unwrap();
    assert!(back.required_capabilities.is_empty());

    // 未带能力的 issue 读回空（v18 迁移存量行同形态）。
    let plain = store.create_issue(new_issue("无能力")).unwrap();
    let back = store.get_issue(plain.id).unwrap();
    assert!(back.required_capabilities.is_empty());

    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 送达失败自动重试——退避阶梯 + 候选查询（评论即账本）
// ---------------------------------------------------------------------------

#[test]
fn test_send_failure_backoff_ladder() {
    // 1m→2m→4m→8m→16m→30m 封顶；0 次失败 = 立即可试
    assert_eq!(super::send_failure_backoff_secs(0), 0);
    assert_eq!(super::send_failure_backoff_secs(1), 60);
    assert_eq!(super::send_failure_backoff_secs(2), 120);
    assert_eq!(super::send_failure_backoff_secs(3), 240);
    assert_eq!(super::send_failure_backoff_secs(4), 480);
    assert_eq!(super::send_failure_backoff_secs(5), 960);
    assert_eq!(super::send_failure_backoff_secs(6), 1800);
    assert_eq!(super::send_failure_backoff_secs(50), 1800);
}

#[test]
fn test_send_failure_candidates_marker_and_state_gates() {
    let (store, dir) = temp_store("send-failure-candidates");
    let actor = crate::assignment::Actor::system("board");

    // 候选：todo + 最后一条 system 评论是送达失败标记 + 最新派发行 failed
    //（账本闸）。状态回流走真实的 rollback_dispatch_failure（生产路径：直写
    // SQL 绕状态机，普通转移 in_progress→todo 会被状态机拒绝）。
    let hit = store.create_issue(new_issue("送达失败单")).unwrap();
    store
        .insert_dispatch("task-sf-1", hit.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-sf-1", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .transition_issue(hit.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: hit.id,
            author: actor.clone(),
            content: format!(
                "{}: [connect] RPC 送达失败（连接拒绝）",
                super::SEND_FAILURE_MARK
            ),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    assert!(
        store
            .rollback_dispatch_failure(hit.id, IssueStatus::Todo, None, None, &actor)
            .unwrap(),
        "rollback restores in_progress → todo"
    );

    let cands = store
        .list_send_failure_candidates(super::SEND_FAILURE_MARK)
        .unwrap();
    assert_eq!(cands.len(), 1, "one send-failure candidate expected");
    assert_eq!(cands[0].0, hit.id);
    assert_eq!(cands[0].1, 1, "attempts = 1");
    assert!(cands[0].2 > 0, "last_fail unix secs recorded");
    assert_eq!(
        cands[0].3, "todo",
        "status column feeds sweep executor branch"
    );

    // 非候选①：标记评论不是最后一条 system 评论（之后又有别的系统评论）
    store
        .add_comment(crate::models::NewComment {
            issue_id: hit.id,
            author: actor.clone(),
            content: "后续系统事件".into(),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    assert!(
        store
            .list_send_failure_candidates(super::SEND_FAILURE_MARK)
            .unwrap()
            .is_empty(),
        "marker not last → not a candidate"
    );

    // 非②：状态不在待派态（补齐账本/时序前件，让状态闸成为唯一失败闸——
    // 否则无派发行时 NULL 时序比较也会排除，断言空过是假阳性）
    let busy = store.create_issue(new_issue("执行中失败单")).unwrap();
    store
        .insert_dispatch("task-sf-2", busy.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-sf-2", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .transition_issue(busy.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: busy.id,
            author: actor.clone(),
            content: format!("{}: [connect] x", super::SEND_FAILURE_MARK),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    assert!(
        store
            .list_send_failure_candidates(super::SEND_FAILURE_MARK)
            .unwrap()
            .is_empty(),
        "in_progress → not a candidate"
    );

    // 非③：用户普通评论引用标记文本不算（ctype 过滤）。补齐候选前件后断言
    // 仍是候选且 attempts 不涨——普通评论既不当标记也不计次（空池断言在
    // 无派发行构造下是假阳性，测不到 ctype 过滤本身）。
    let quoted = store.create_issue(new_issue("引用标记单")).unwrap();
    store
        .insert_dispatch("task-sf-3", quoted.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-sf-3", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: quoted.id,
            author: actor.clone(),
            content: format!("{}: [connect] y", super::SEND_FAILURE_MARK),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: quoted.id,
            author: actor.clone(),
            content: format!("记录一下 {} 这个格式", super::SEND_FAILURE_MARK),
            parent_id: None,
            ctype: crate::models::CommentType::Comment,
        })
        .unwrap();
    let quoted_cands = store
        .list_send_failure_candidates(super::SEND_FAILURE_MARK)
        .unwrap();
    assert_eq!(
        quoted_cands.len(),
        1,
        "user Comment quoting mark neither \
               ejects nor inflates (ctype filter)"
    );
    assert_eq!(quoted_cands[0].1, 1, "attempts counts system ⛔ only");

    // 非④：非前缀引用（标记在中间）不计入 attempts——前缀锚定（instr=1）。
    // 中段引用在前、真标记在后：候选成立且计数只认前缀那条。
    let mid = store.create_issue(new_issue("中段标记单")).unwrap();
    store
        .insert_dispatch("task-sf-4", mid.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-sf-4", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: mid.id,
            author: actor.clone(),
            content: format!("复盘 {} 的成因", super::SEND_FAILURE_MARK),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: mid.id,
            author: actor.clone(),
            content: format!("{}: [timeout] z", super::SEND_FAILURE_MARK),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    let mid_cands = store
        .list_send_failure_candidates(super::SEND_FAILURE_MARK)
        .unwrap();
    // ③ 的 quoted 单按构造仍是候选（ctype 隔离断言留它入池）——按 id 定位
    // 本用例的单，不做全池长度断言。
    let mid_entry = mid_cands
        .iter()
        .find(|(id, _, _, _)| *id == mid.id)
        .expect("prefix-anchored ⛔ as marker");
    assert_eq!(
        mid_entry.1, 1,
        "mid-mark reference must not inflate attempts"
    );

    cleanup(&dir);
}

#[test]
fn test_send_failure_worker_error_shape_stays_out_of_pool() {
    let (store, dir) = temp_store("send-failure-worker-error");
    let actor = crate::assignment::Actor::system("board");

    // 闭环批根修锁：worker 汇报失败 / 交付守卫拦截只写
    // **Comment 型**评论 + finish_dispatch(failed)，无 system 评论落盘——
    // 此前旧 ⛔ 滞留 last-system 位且计数冻结，标记时序闸（⛔ 必须 ≥ 最新
    // 派发行 completed_at）把这种「第三种 failed 终态」请出池：无时序闸时
    // settled 波/30s tick 盲重派 + max_send_retries 熔断永不触发。
    let hit = store
        .create_issue(new_issue("先送达失败后worker失败单"))
        .unwrap();
    // 第一次派发：真送达失败（⛔ system 标记 + 回滚 in_review）→ 入池前件
    store
        .insert_dispatch("task-we-1", hit.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-we-1", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .transition_issue(hit.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: hit.id,
            author: actor.clone(),
            content: format!("{}: [connect] RPC 送达失败", super::SEND_FAILURE_MARK),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    store
        .rollback_dispatch_failure(hit.id, IssueStatus::InReview, None, None, &actor)
        .unwrap();
    assert_eq!(
        store
            .list_send_failure_candidates(super::SEND_FAILURE_MARK)
            .unwrap()
            .len(),
        1,
        "precondition: in pool after genuine send failure"
    );

    // 生产时序分离显式建模：时序闸粒度是 unix 秒，测试同秒跑完两轮不可
    // 分辨；生产中自动重试必过 ≥60s 退避、人工重派是秒级以上操作，后续
    // 派发轮的 completed_at 必然晚于 ⛔ 所在秒。回拨 ⛔ 120s 等价于
    // 「worker 轮在标记之后完成」，把生产保证的时间分离搬进测试。
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE comment SET created_at = created_at - 120
             WHERE issue_id = ?1 AND ctype = 'system'",
            params![hit.id],
        )
        .unwrap();

    // 第二次派发：送达成功但 worker 汇报失败（生产形态 board_dispatch.rs：
    // finish(FAILED) + Comment 型「⛔ worker 汇报失败」+ status→in_review，
    // 全程无 system 评论）
    store
        .insert_dispatch("task-we-2", hit.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-we-2", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: hit.id,
            author: crate::assignment::Actor::agent("worker-a"),
            content: "⛔ worker 汇报失败：编译错误".into(),
            parent_id: None,
            ctype: crate::models::CommentType::Comment,
        })
        .unwrap();

    let cands = store
        .list_send_failure_candidates(super::SEND_FAILURE_MARK)
        .unwrap();
    assert!(
        cands.iter().all(|(id, _, _, _)| *id != hit.id),
        "worker-error failed round (Comment-type, no new system ⛔) must NOT \
         re-admit via stale ⛔ — timing gate: old ⛔ < latest completed_at"
    );
    cleanup(&dir);
}

#[test]
fn test_send_failure_success_delivery_exits_pool() {
    let (store, dir) = temp_store("send-failure-success-exit");
    let actor = crate::assignment::Actor::system("board");

    // 多角度审计批根修锁：成功交付只写 Delivery 评论 + 派发行
    // done，**不写 system 评论**——无账本闸时旧 ⛔ 仍是最后一条 system 评论，
    // 交付后 in_review 立即重新入池（评审进行中被重派的乒乓循环）。重派成功
    // 后账本尾行顶掉 failed → 必须出池。
    let hit = store.create_issue(new_issue("重试后成功交付单")).unwrap();
    // 第一次派发：送达失败（failed 行 + ⛔ 标记 + 回滚 in_review）
    store
        .insert_dispatch("task-se-1", hit.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-se-1", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .transition_issue(hit.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: hit.id,
            author: actor.clone(),
            content: format!("{}: [timeout] RPC 送达失败", super::SEND_FAILURE_MARK),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    store
        .rollback_dispatch_failure(hit.id, IssueStatus::InReview, None, None, &actor)
        .unwrap();
    assert_eq!(
        store
            .list_send_failure_candidates(super::SEND_FAILURE_MARK)
            .unwrap()
            .len(),
        1,
        "precondition: in pool after send failure"
    );

    // 第二次派发：重试成功 → worker 交付（Delivery ctype 评论，生产形态）
    // + 派发行 done + in_review。
    store
        .insert_dispatch("task-se-2", hit.id, "worker-a", &actor)
        .unwrap();
    store
        .transition_issue(hit.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: hit.id,
            author: crate::assignment::Actor::agent("worker-a"),
            content: "交付内容……".into(),
            parent_id: None,
            ctype: crate::models::CommentType::Delivery,
        })
        .unwrap();
    store
        .finish_dispatch("task-se-2", crate::models::dispatch_state::DONE)
        .unwrap();
    store
        .transition_issue(hit.id, IssueStatus::InReview, &actor)
        .unwrap();

    let cands = store
        .list_send_failure_candidates(super::SEND_FAILURE_MARK)
        .unwrap();
    assert!(
        cands.iter().all(|(id, _, _, _)| *id != hit.id),
        "successful delivery (done ledger row) must evict from pool — \
         old ⛔ marker alone must NOT re-admit an in_review issue"
    );
    cleanup(&dir);
}

#[test]
fn test_rollback_dispatch_failure_yields_to_active_dispatch() {
    let (store, dir) = temp_store("rollback-active-dispatch-guard");
    let actor = crate::assignment::Actor::system("board");

    // 多角度审计批根修锁：finish_dispatch(failed) 与回退之间
    // 有并发触发源抢到新 claim（dispatched 行在途）→ 回退必须让位
    //（Ok(false)），状态不动——把在跑任务回退会谎报状态位。
    let issue = store.create_issue(new_issue("竞态接管单")).unwrap();
    store
        .insert_dispatch("task-ra-1", issue.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-ra-1", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &actor)
        .unwrap();
    // 并发接管：新派发 claim（dispatched = 在途）
    store
        .insert_dispatch("task-ra-2", issue.id, "worker-b", &actor)
        .unwrap();

    assert!(
        !store
            .rollback_dispatch_failure(issue.id, IssueStatus::Todo, None, None, &actor)
            .unwrap(),
        "rollback must yield when an active dispatch exists"
    );
    assert_eq!(
        store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress,
        "status untouched when yielding"
    );
    cleanup(&dir);
}

#[test]
fn test_send_failure_attempts_count_multiple_markers() {
    let (store, dir) = temp_store("send-failure-attempts");
    let actor = crate::assignment::Actor::system("board");
    let issue = store.create_issue(new_issue("两连败单")).unwrap();
    for (i, category) in ["connect", "timeout"].iter().enumerate() {
        store
            .insert_dispatch(&format!("task-am-{i}"), issue.id, "worker-a", &actor)
            .unwrap();
        store
            .finish_dispatch(
                &format!("task-am-{i}"),
                crate::models::dispatch_state::FAILED,
            )
            .unwrap();
        store
            .add_comment(crate::models::NewComment {
                issue_id: issue.id,
                author: actor.clone(),
                content: format!("{}: [{category}] RPC 送达失败", super::SEND_FAILURE_MARK),
                parent_id: None,
                ctype: crate::models::CommentType::System,
            })
            .unwrap();
    }
    let cands = store
        .list_send_failure_candidates(super::SEND_FAILURE_MARK)
        .unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].1, 2, "attempts = marker comment count");
    assert_eq!(cands[0].3, "backlog", "create_issue 默认态");
    cleanup(&dir);
}

#[test]
fn test_send_failure_in_review_pool() {
    let (store, dir) = temp_store("send-failure-in-review");
    let actor = crate::assignment::Actor::system("board");

    // 复检批根修形态：评审 FAIL → 自动重派（dispatch_issue_core 收 in_review）
    // → 送达失败回滚回 in_review + ⛔ → 必须在重试池（原始事故形状，
    // 旧查询 status IN ('backlog','todo') 漏掉 → in_review 滞留待人工）。
    // 状态回流走真实 rollback_dispatch_failure（生产路径）。
    let hit = store.create_issue(new_issue("评审重派送达失败单")).unwrap();
    store
        .insert_dispatch("task-ir-1", hit.id, "worker-a", &actor)
        .unwrap();
    store
        .finish_dispatch("task-ir-1", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .transition_issue(hit.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(hit.id, IssueStatus::InReview, &actor)
        .unwrap();
    // 派发推进（dispatch_issue_core：in_review 合法派发态 → in_progress），
    // 送达失败后 rollback 回滚到派发前状态（生产流序；守卫要求当前仍是
    // in_progress，先转回 in_review 再回滚会被竞态让位语义拒绝）。
    store
        .transition_issue(hit.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: hit.id,
            author: actor.clone(),
            content: format!(
                "{}: [timeout] RPC 送达失败（等待 ACK 超时）",
                super::SEND_FAILURE_MARK
            ),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    assert!(
        store
            .rollback_dispatch_failure(hit.id, IssueStatus::InReview, None, None, &actor)
            .unwrap(),
        "rollback restores in_progress → in_review"
    );

    let cands = store
        .list_send_failure_candidates(super::SEND_FAILURE_MARK)
        .unwrap();
    assert_eq!(cands.len(), 1, "in_review send-failure must stay in pool");
    assert_eq!(cands[0].0, hit.id);
    assert_eq!(cands[0].1, 1);
    assert_eq!(cands[0].3, "in_review", "sweep branches on this");

    // in_review 负闸①：review Err 臂的 ⛔ 前缀评论（「⛔ 验收未通过，自动
    // 重派失败」）不是送达失败标记——issue 留在 in_review 但**不入池**
    //（重派失败走评审 fuse/人工，不归送达重试管；前缀纪律防误收）。
    let review_fail = store.create_issue(new_issue("评审重派机制失败单")).unwrap();
    store
        .transition_issue(review_fail.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(review_fail.id, IssueStatus::InReview, &actor)
        .unwrap();
    store
        .add_comment(crate::models::NewComment {
            issue_id: review_fail.id,
            author: actor.clone(),
            content: "⛔ 验收未通过，自动重派失败：无可用候选节点".into(),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    assert!(
        store
            .list_send_failure_candidates(super::SEND_FAILURE_MARK)
            .unwrap()
            .iter()
            .all(|(id, _, _, _)| *id != review_fail.id),
        "review-redispatch failure comment is NOT a send-failure marker"
    );

    // in_review 负闸②（多角度审计批重写实形态）：🛑 预算熔断/⏸ 暂停类
    // system 评论（真实生产者 = sweep 超限臂与 file: 锚点暂停臂）顶掉 ⛔
    // 标记 → 出池。旧版本此处钉的是「System worker 交付评论」，但生产
    // 交付写的是 Delivery ctype + 账本 done（成功出池见
    // test_send_failure_success_delivery_exits_pool）——假形态已纠正。
    store
        .add_comment(crate::models::NewComment {
            issue_id: hit.id,
            author: actor.clone(),
            content: "🛑 送达失败自动重试已达预算上限（本单 3 次 > board.budget.max_send_retries=2）：转人工处理。".into(),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
    assert!(
        store
            .list_send_failure_candidates(super::SEND_FAILURE_MARK)
            .unwrap()
            .iter()
            .all(|(id, _, _, _)| *id != hit.id),
        "superseding system comment (🛑 fuse) evicts from pool (in_review shape)"
    );

    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 授予标签台账（E）
// ---------------------------------------------------------------------------

/// grant_tags_to_node 确定性语义：合并去重（大小写不敏感）+ trim + 空 tag
/// 跳过 + 返回值只含实际新授予。
#[test]
fn grant_tags_dedup_and_trim_semantics() {
    let (store, dir) = temp_store("grant-tags-sem");
    let granted = store
        .grant_tags_to_node(
            "Node-A",
            &[
                " cpp ".to_string(),
                "CPP".to_string(),
                "".to_string(),
                "   ".to_string(),
                "test-whitebox".to_string(),
            ],
        )
        .unwrap();
    assert_eq!(
        granted,
        vec!["cpp", "test-whitebox"],
        "trim 后授予；重复（大小写不敏感）/空跳过；返回=实际新授予"
    );
    let again = store
        .grant_tags_to_node("Node-A", &["cpp".to_string(), "rust".to_string()])
        .unwrap();
    assert_eq!(again, vec!["rust"], "已拥有的不再重复授予");
    let map = store.granted_tags_map().unwrap();
    assert_eq!(
        map.get("Node-A").unwrap(),
        &vec![
            "cpp".to_string(),
            "test-whitebox".to_string(),
            "rust".to_string()
        ]
    );
    cleanup(&dir);
}

/// 单临界区回归（并发压力钉）：grant 曾拆成 get_meta/set_meta 两次
/// 独立加锁——落定波与 sweep 波并发授予同一节点时后写者覆盖前写者，丢一
/// 次授予（下次授予自愈，但该次匹配滑进松弛阶梯 + 一条误导性降级评论）。
/// 现为 conn 锁内 RMW 单临界区。压力形态：8 线程 barrier 齐发，各向同一
/// 节点授 20 个互斥 tag × 30 轮 → 终态必须全量在账。并发时序测试本质是
/// 概率性取证（确定性语义见上测）；临界区若被拆开，此形态下丢更新高概率
/// 现形。
#[test]
fn grant_tags_concurrent_writers_do_not_lose_grants() {
    let (store, dir) = temp_store("grant-tags-race");
    let store = std::sync::Arc::new(store);
    const THREADS: usize = 8;
    const TAGS_PER_THREAD: usize = 20;
    const ROUNDS: usize = 30;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
    let mut handles = Vec::new();
    for t in 0..THREADS {
        let store = store.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let tags: Vec<String> = (0..TAGS_PER_THREAD).map(|j| format!("t{t}_{j}")).collect();
            for _ in 0..ROUNDS {
                store.grant_tags_to_node("race-node", &tags).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let map = store.granted_tags_map().unwrap();
    let got = map.get("race-node").expect("race-node 必须在账");
    let expected: std::collections::HashSet<String> = (0..THREADS)
        .flat_map(|t| (0..TAGS_PER_THREAD).map(move |j| format!("t{t}_{j}")))
        .collect();
    let got_set: std::collections::HashSet<_> = got.iter().cloned().collect();
    assert_eq!(
        got_set, expected,
        "并发授予不得丢更新（丢任一 tag = RMW 临界区被拆开的回归）"
    );
    cleanup(&dir);
}

/// 存量 granted_tags JSON 损坏 → grant_tags_to_node 诚实拒绝写（BUG-20261124-018
/// 回归锁）：旧实现 `unwrap_or_default()` 静默当空 map——本次授予回写把全部
/// 既有节点授予整条毁掉（读侧 granted_tags_map 同步隐形），违反同文件
/// append_pending_merge / pop_pending_merge 在横扫族 C 六轮（2026-11-06）
/// 确立的「损坏诚实拒绝写」纪律。现：Err 上抛 + 原值保留。
#[test]
fn grant_tags_corrupt_existing_json_rejected_not_wiped() {
    let (store, dir) = temp_store("grant-tags-corrupt");
    // 先正常授予一笔（既有数据基础）。
    store
        .grant_tags_to_node("Node-A", &["cpp".to_string()])
        .unwrap();
    // 手工把 board_meta.granted_tags 写成损坏 JSON（模拟手工改库/损坏）。
    store.set_meta("granted_tags", "{not valid json!!").unwrap();
    // 损坏态下授予必须 Err（诚实拒绝），不得静默清空回写。
    let err = store
        .grant_tags_to_node("Node-B", &["rust".to_string()])
        .unwrap_err();
    assert!(
        err.contains("granted_tags 解析失败"),
        "错误信息必须指明 granted_tags 解析失败：{err}"
    );
    // 原损坏值原样保留（库内数据不动——修复是调用方的职责，不是库悄悄重置）。
    let raw = store.get_meta("granted_tags").unwrap().unwrap();
    assert_eq!(
        raw, "{not valid json!!",
        "损坏值必须原样保留，不得被回写覆盖"
    );
    // 读侧投影维持既有语义：损坏按无授予 + WARN（fail-closed）。
    assert!(store.granted_tags_map().unwrap().is_empty());
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// NB-CODE-012：人工跳过评审直达 done 的审计评论
// ---------------------------------------------------------------------------

/// 人工（非 agent）从非 InReview 状态直达 done → 必须落 system 审计评论；
/// InReview→done（正常验收链）与 agent 链的 done 都不产生。
#[test]
fn test_skip_review_done_leaves_audit_comment() {
    let (store, dir) = temp_store("skip-review-audit");

    // ① 人工 backlog → done（跳过评审链）→ 审计评论必须存在。
    let a = store.create_issue(new_issue("跳链直达")).unwrap();
    store
        .transition_issue(a.id, IssueStatus::Done, &admin())
        .unwrap();
    let comments = store.list_comments(a.id).unwrap();
    let audit = comments
        .iter()
        .find(|c| c.content.contains("跳过评审直达完成"));
    assert!(audit.is_some(), "人工跳链必须落审计评论: {comments:?}");
    let audit = audit.unwrap();
    assert_eq!(audit.ctype, CommentType::System);
    assert_eq!(audit.author.kind, "system");
    assert!(
        audit.content.contains("backlog → done"),
        "评论须含转移来源: {}",
        audit.content
    );

    // ② 正常验收链 InReview → done → 不产生审计评论。
    let b = store.create_issue(new_issue("正常验收")).unwrap();
    store
        .transition_issue(b.id, IssueStatus::InProgress, &admin())
        .unwrap();
    store
        .transition_issue(b.id, IssueStatus::InReview, &admin())
        .unwrap();
    store
        .transition_issue(b.id, IssueStatus::Done, &admin())
        .unwrap();
    assert!(
        !store
            .list_comments(b.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("跳过评审直达完成")),
        "InReview→done 是正常验收链，不落审计评论"
    );

    // ③ agent 链（auto_accept）非 InReview 直达 done → 不产生审计评论
    //    （已有「✅ agent 验收通过」留痕，不重复告警）。
    let c = store.create_issue(new_issue("agent 验收")).unwrap();
    let agent = Actor::agent("mgr");
    store
        .transition_issue(c.id, IssueStatus::Done, &agent)
        .unwrap();
    assert!(
        !store
            .list_comments(c.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("跳过评审直达完成")),
        "agent 链不落跳链审计评论"
    );

    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// parent_issue_id / project_id 引用完整性（系统性检查：两列无
// REFERENCES 约束，create_issue / update_issue 显式校验把关）
// ---------------------------------------------------------------------------

#[test]
fn create_issue_rejects_dangling_parent_and_project() {
    let (store, dir) = temp_store("ref-dangling-create");
    let err = store
        .create_issue(NewIssue {
            parent_issue_id: Some(999_999),
            ..new_issue("悬空父单")
        })
        .unwrap_err();
    assert!(err.contains("parent_issue_id 999999 不存在"), "{err}");
    let err = store
        .create_issue(NewIssue {
            project_id: Some(888_888),
            ..new_issue("悬空项目")
        })
        .unwrap_err();
    assert!(err.contains("project_id 888888 不存在"), "{err}");
    cleanup(&dir);
}

#[test]
fn create_issue_accepts_valid_refs() {
    let (store, dir) = temp_store("ref-valid-create");
    let proj = store
        .create_project(
            "p",
            "",
            None,
            "📦",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let parent = store.create_issue(new_issue("父单")).unwrap();
    let child = store
        .create_issue(NewIssue {
            parent_issue_id: Some(parent.id),
            project_id: Some(proj.id),
            ..new_issue("子单")
        })
        .expect("合法引用必须通过");
    assert_eq!(child.parent_issue_id, Some(parent.id));
    assert_eq!(child.project_id, Some(proj.id));
    cleanup(&dir);
}

#[test]
fn update_issue_rejects_dangling_self_and_cycle_refs() {
    let (store, dir) = temp_store("ref-update-guard");
    let a = store.create_issue(new_issue("A")).unwrap();
    let b = store.create_issue(new_issue("B")).unwrap();
    store
        .update_issue(
            b.id,
            &IssuePatch {
                parent_issue_id: Some(a.id),
                ..Default::default()
            },
            &admin(),
        )
        .unwrap();

    // 悬空 parent。
    let err = store
        .update_issue(
            a.id,
            &IssuePatch {
                parent_issue_id: Some(999_999),
                ..Default::default()
            },
            &admin(),
        )
        .unwrap_err();
    assert!(err.contains("999999 不存在"), "{err}");

    // 自引用。
    let err = store
        .update_issue(
            a.id,
            &IssuePatch {
                parent_issue_id: Some(a.id),
                ..Default::default()
            },
            &admin(),
        )
        .unwrap_err();
    assert!(err.contains("不能指向自身"), "{err}");

    // 环：a 的 parent 指向 b，而 b 的 parent 已指向 a。
    let err = store
        .update_issue(
            a.id,
            &IssuePatch {
                parent_issue_id: Some(b.id),
                ..Default::default()
            },
            &admin(),
        )
        .unwrap_err();
    assert!(err.contains("父子环"), "{err}");

    // 悬空 project。
    let err = store
        .update_issue(
            a.id,
            &IssuePatch {
                project_id: Some(888_888),
                ..Default::default()
            },
            &admin(),
        )
        .unwrap_err();
    assert!(err.contains("project_id 888888 不存在"), "{err}");
    cleanup(&dir);
}

#[test]
fn update_issue_untouched_ref_columns_skip_validation() {
    // 存量数据可能带历史悬空引用：不改引用列的普通更新（改标题）不得被
    // 误拦——校验只对本 patch 实际改动的列生效。
    let (store, dir) = temp_store("ref-legacy-tolerant");
    let legacy_parent: i64 = 999_999;
    {
        // 直插一行带悬空 parent 的存量形态（绕过 create 校验）。
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO issue (number, title, description, status, priority,
                assignee_type, assignee_id, creator_type, creator_id,
                parent_issue_id, created_at, updated_at)
             VALUES ('NB-X1', 'legacy', '', 'backlog', 2, 'user', 'admin',
                     'admin', 'admin', ?1, 0, 0)",
            rusqlite::params![legacy_parent],
        )
        .unwrap();
    }
    let legacy = store.get_issue_by_number("NB-X1").unwrap();
    let updated = store
        .update_issue(
            legacy.id,
            &IssuePatch {
                title: Some("改标题不碰引用列".to_string()),
                ..Default::default()
            },
            &admin(),
        )
        .expect("不改引用列的更新必须放行");
    assert_eq!(updated.title, "改标题不碰引用列");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 认领制（集群任务认领机制）：claim_issue 原子置位 + claimable_check
// ---------------------------------------------------------------------------

#[test]
fn claim_issue_sets_assignee_atomically_and_tails_side_effects() {
    let (store, dir) = temp_store("claim-happy");
    let issue = store.create_issue(new_issue("认领我")).unwrap();
    let actor = Actor::agent("node-b");

    let claimed = store.claim_issue(issue.id, "node-b", &actor).unwrap();
    assert_eq!(claimed.assignee, Some(AssignmentType::Worker));
    assert_eq!(claimed.assignee_id.as_deref(), Some("node-b"));

    // 尾装齐：activity（claimed）+ subscriber + notification。
    let acts = store.list_activity(issue.id).unwrap();
    assert!(
        acts.iter().any(|a| a.action == "claimed"),
        "claimed activity 必须落：{:?}",
        acts.iter().map(|a| a.action.as_str()).collect::<Vec<_>>()
    );
    let subs = store.list_subscribers(issue.id).unwrap();
    assert!(
        subs.iter()
            .any(|s| s.subscriber.kind == "worker" && s.subscriber.id == "node-b"),
        "认领者必须进订阅表：{subs:?}"
    );
    let notes = store
        .list_notifications("worker", Some("node-b"), false, 50)
        .unwrap();
    assert!(
        notes.iter().any(|n| n.issue_id == Some(issue.id)),
        "认领者必须有站内通知：{notes:?}"
    );
    cleanup(&dir);
}

#[test]
fn claim_issue_second_claimant_rejected_with_current_assignee() {
    let (store, dir) = temp_store("claim-race");
    let issue = store.create_issue(new_issue("先到先得")).unwrap();
    store
        .claim_issue(issue.id, "node-b", &Actor::agent("node-b"))
        .expect("首领成功");

    let err = store
        .claim_issue(issue.id, "node-c", &Actor::agent("node-c"))
        .unwrap_err();
    assert!(
        err.contains("已被 node-b 认领"),
        "诚实拒绝带现任指派：{err}"
    );
    // 拒绝零副作用：assignee 仍是 node-b。
    let cur = store.get_issue(issue.id).unwrap();
    assert_eq!(cur.assignee_id.as_deref(), Some("node-b"));
    cleanup(&dir);
}

#[test]
fn claim_issue_threads_race_exactly_one_wins() {
    let (store, dir) = temp_store("claim-threads");
    let store = std::sync::Arc::new(store);
    let issue = store.create_issue(new_issue("双线程并发认领")).unwrap();

    let s1 = store.clone();
    let s2 = store.clone();
    let id = issue.id;
    let h1 = std::thread::spawn(move || s1.claim_issue(id, "node-b", &Actor::agent("node-b")));
    let h2 = std::thread::spawn(move || s2.claim_issue(id, "node-c", &Actor::agent("node-c")));
    let r1 = h1.join().unwrap();
    let r2 = h2.join().unwrap();
    let wins = [r1.is_ok(), r2.is_ok()].iter().filter(|w| **w).count();
    assert_eq!(wins, 1, "双线程并发认领必须恰好一胜：r1={r1:?} r2={r2:?}");
    let cur = store.get_issue(id).unwrap();
    let winner = if r1.is_ok() { "node-b" } else { "node-c" };
    assert_eq!(cur.assignee_id.as_deref(), Some(winner));
    cleanup(&dir);
}

#[test]
fn claim_issue_rejects_empty_claimer_and_missing_issue() {
    let (store, dir) = temp_store("claim-invalid");
    let issue = store.create_issue(new_issue("x")).unwrap();
    assert!(store.claim_issue(issue.id, "  ", &admin()).is_err());
    assert!(store.claim_issue(999_999, "node-b", &admin()).is_err());
    cleanup(&dir);
}

#[test]
fn rollback_claim_clears_only_when_assignee_is_still_claimer() {
    let (store, dir) = temp_store("claim-rollback-guard");
    let actor = Actor::agent("node-b");

    // ① 正常回滚：指派仍是认领者本人 → 清空 + 审计留痕。
    let i1 = store.create_issue(new_issue("回滚 happy")).unwrap();
    store.claim_issue(i1.id, "node-b", &actor).unwrap();
    assert!(store.rollback_claim(i1.id, "node-b", &admin()).unwrap());
    let cur = store.get_issue(i1.id).unwrap();
    assert!(
        cur.assignee.is_none() && cur.assignee_id.is_none(),
        "回滚后必须回到未指派：{cur:?}"
    );
    assert!(
        store
            .list_activity(i1.id)
            .unwrap()
            .iter()
            .any(|a| a.action == "assigned"
                && a.details
                    .as_deref()
                    .is_some_and(|d| d.contains("认领派发失败回滚"))),
        "回滚必须留审计痕迹"
    );

    // ② 竞态守卫：并发派发赢家已把 assignee 回填成 node-c → 让位不清空。
    //    （handle_claim 派发失败路径的现实场景：claim→dispatch 窗口内
    //    dashboard 手动派发/补派抢先 try_claim_dispatch + assign 回填。）
    let i2 = store.create_issue(new_issue("让位")).unwrap();
    store.claim_issue(i2.id, "node-b", &actor).unwrap();
    store
        .assign_issue(
            i2.id,
            Some(AssignmentType::Worker),
            Some("node-c".to_string()),
            &admin(),
        )
        .unwrap();
    assert!(
        !store.rollback_claim(i2.id, "node-b", &admin()).unwrap(),
        "指派已易主，回滚必须让位"
    );
    let cur = store.get_issue(i2.id).unwrap();
    assert_eq!(
        cur.assignee_id.as_deref(),
        Some("node-c"),
        "并发赢家的指派不得被回滚踩掉"
    );

    // ③ 未指派单 → false 零副作用。
    let i3 = store.create_issue(new_issue("无人认领")).unwrap();
    assert!(!store.rollback_claim(i3.id, "node-b", &admin()).unwrap());
    assert!(store.get_issue(i3.id).unwrap().assignee_id.is_none());
    cleanup(&dir);
}

#[test]
fn claimable_check_matrix() {
    let (store, dir) = temp_store("claimable-matrix");
    let admin = admin();

    // ① 正常待领单：Ok。
    let free = store.create_issue(new_issue("待领")).unwrap();
    assert!(store.claimable_check(free.id).is_ok());

    // ② 已被认领：拒（原因带现任）。
    store
        .claim_issue(free.id, "node-b", &Actor::agent("node-b"))
        .unwrap();
    let err = store.claimable_check(free.id).unwrap_err();
    assert!(err.contains("已被 node-b 认领"), "{err}");

    // ③ 非待领状态：InProgress / Done / Blocked 全拒（Todo 本身可领，正向钉住）。
    let todo = store.create_issue(new_issue("状态-todo")).unwrap();
    store
        .transition_issue(todo.id, IssueStatus::Todo, &admin)
        .unwrap();
    assert!(store.claimable_check(todo.id).is_ok(), "todo 可领");
    for status in [
        IssueStatus::InProgress,
        IssueStatus::Blocked,
        IssueStatus::InReview,
    ] {
        let it = store.create_issue(new_issue("状态投")).unwrap();
        store
            .transition_issue(it.id, IssueStatus::InProgress, &admin)
            .unwrap();
        if status != IssueStatus::InProgress {
            store.transition_issue(it.id, status, &admin).unwrap();
        }
        let err = store.claimable_check(it.id).unwrap_err();
        assert!(err.contains("状态"), "{status}: {err}");
    }
    let done = store.create_issue(new_issue("终态")).unwrap();
    store
        .transition_issue(done.id, IssueStatus::Done, &admin)
        .unwrap();
    assert!(store.claimable_check(done.id).is_err());

    // ④ 父单（有子单）：拒。
    let parent = store
        .create_issue(crate::models::NewIssue {
            parent_issue_id: None,
            ..new_issue("父单")
        })
        .unwrap();
    store
        .create_issue(crate::models::NewIssue {
            parent_issue_id: Some(parent.id),
            ..new_issue("子单")
        })
        .unwrap();
    let err = store.claimable_check(parent.id).unwrap_err();
    assert!(err.contains("叶子子单"), "{err}");
    // 子单本身可领。
    let child = store.list_children(parent.id).unwrap().remove(0);
    assert!(store.claimable_check(child.id).is_ok());

    // ⑤ 依赖未完成：拒；依赖 Done 后恢复可领。
    let dep_a = store.create_issue(new_issue("依赖A")).unwrap();
    let dep_b = store.create_issue(new_issue("依赖B")).unwrap();
    let dependent = store.create_issue(new_issue("被依赖挡住")).unwrap();
    store
        .set_issue_dependencies(dependent.id, &[dep_a.id, dep_b.id])
        .unwrap();
    let err = store.claimable_check(dependent.id).unwrap_err();
    assert!(err.contains("依赖未完成"), "{err}");
    store
        .transition_issue(dep_a.id, IssueStatus::Done, &admin)
        .unwrap();
    assert!(
        store.claimable_check(dependent.id).is_err(),
        "还剩 dep_b 未完成"
    );
    store
        .transition_issue(dep_b.id, IssueStatus::Done, &admin)
        .unwrap();
    assert!(store.claimable_check(dependent.id).is_ok());

    // ⑥ 在途派发：拒（直插一行 dispatched）。
    let busy = store.create_issue(new_issue("在途")).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO issue_dispatch (task_id, issue_id, worker_id, state, dispatched_at)
             VALUES ('t-busy', ?1, 'node-b', 'dispatched', 0)",
            rusqlite::params![busy.id],
        )
        .unwrap();
    }
    let err = store.claimable_check(busy.id).unwrap_err();
    assert!(err.contains("进行中的派发"), "{err}");

    cleanup(&dir);
}

#[test]
fn ensure_default_channels_includes_team() {
    let (store, dir) = temp_store("team-seed");
    store.ensure_default_channels().unwrap();
    let team = store.get_channel_by_name("#team").unwrap();
    assert!(team.is_some(), "#team 默认频道必须种子化");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// （存储层查询语义审计）：LIKE 通配符字面化
// ---------------------------------------------------------------------------

/// BUG-163：list_issues 搜索词含 %/_ 时按 LIKE 通配符解释——
/// `parse_json` 误命中 `parseXjson`（`_` = 任意单字符）、`a%b` 误命中
/// `ab`（`%` = 任意串）。修复后搜索词字面匹配（ESCAPE 转义）。
#[test]
fn list_issues_search_treats_like_wildcards_literally() {
    let (store, dir) = temp_store("r221-like-issues");
    store.create_issue(new_issue("parse_json helper")).unwrap();
    store.create_issue(new_issue("parseXjson helper")).unwrap();
    store.create_issue(new_issue("a%b literal")).unwrap();
    store.create_issue(new_issue("ab literal")).unwrap();

    let search = |q: &str| {
        let filter = IssueFilter {
            query: Some(q.to_string()),
            ..IssueFilter::default()
        };
        store
            .list_issues(&filter)
            .unwrap()
            .into_iter()
            .map(|i| i.title)
            .collect::<Vec<_>>()
    };

    let hits = search("parse_json");
    assert_eq!(hits.len(), 1, "`_` 必须按字面匹配而非单字符通配: {hits:?}");
    assert_eq!(hits[0], "parse_json helper");

    let hits = search("a%b");
    assert_eq!(hits.len(), 1, "`%` 必须按字面匹配而非任意串通配: {hits:?}");
    assert_eq!(hits[0], "a%b literal");

    cleanup(&dir);
}

/// BUG-164：search_team_memory 转义不全——`%` 直接剥除（含 `%` 的
/// 字面条目搜不到，`100%` 退化为 `100` 把 `100x done` 也误命中），`_`
/// 完全未处理（仍按单字符通配符解释）。修复后与 list_issues 同源
/// escape_like + ESCAPE 子句。
#[test]
fn search_team_memory_escapes_like_wildcards() {
    let (store, dir) = temp_store("r221-like-memory");
    store
        .add_team_memory(new_memory("pitfall", "r221", "foo_bar entry"))
        .unwrap();
    store
        .add_team_memory(new_memory("pitfall", "r221", "fooqbar entry"))
        .unwrap();
    store
        .add_team_memory(new_memory("pitfall", "r221", "100% done"))
        .unwrap();
    store
        .add_team_memory(new_memory("pitfall", "r221", "100x done"))
        .unwrap();

    // `_` 字面匹配（旧实现 `foo_bar` 命中两条）。
    let hits = store.search_team_memory("foo_bar").unwrap();
    assert_eq!(hits.len(), 1, "`_` 必须按字面匹配: {hits:?}");
    assert_eq!(hits[0].content, "foo_bar entry");

    // `%` 字面匹配：`100%` 只命中含字面 % 的条目。
    let hits = store.search_team_memory("100%").unwrap();
    assert_eq!(hits.len(), 1, "`%` 必须按字面匹配: {hits:?}");
    assert_eq!(hits[0].content, "100% done");

    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 自检取证路由持久层（表 selfcheck_pending）
// ---------------------------------------------------------------------------

/// 状态机全流程：register（未路由）→ 兜底路由可见 → mark_routed 烧入 →
/// 重复回调不覆盖 → 兜底路由不再可见（防二次二段）→ 完成删行。
#[test]
fn selfcheck_pending_state_machine_end_to_end() {
    let (store, dir) = temp_store("selfcheck-pending");
    let issue = store.create_issue(new_issue("取证路由状态机")).unwrap();

    // 未路由：兜底路由可见；同 issue 在途判定命中。
    store
        .register_selfcheck_pending("sc-task-1", issue.id, "node-b")
        .unwrap();
    assert_eq!(
        store.get_pending_selfcheck_route("sc-task-1").unwrap(),
        Some(issue.id),
        "重启恢复：内存表 miss 后持久行应兜底路由"
    );
    assert!(
        store.has_selfcheck_pending_for_issue(issue.id).unwrap(),
        "在途判定（跨重启重入闸）应命中"
    );

    // 路由落地：首个回调烧入 status/response。
    let routed = store
        .mark_selfcheck_routed("sc-task-1", "ok", "证据正文")
        .unwrap();
    assert!(routed, "首路由应成功");

    // worker 重试的重复回调：不覆盖已烧入证据（语义 = 内存表 take 即移除）。
    let dup = store
        .mark_selfcheck_routed("sc-task-1", "error", "重复回调的污染文本")
        .unwrap();
    assert!(!dup, "重复路由必须被拒（status IS NULL 闸）");

    // 已路由行不再进兜底路由（防二次二段验收）。
    assert_eq!(
        store.get_pending_selfcheck_route("sc-task-1").unwrap(),
        None,
        "已路由行不得再次兜底路由"
    );

    // 全量枚举带状态与证据（sweep 臂 A 数据源）。
    let rows = store.list_selfcheck_pending().unwrap();
    assert_eq!(rows.len(), 1);
    let _row: SelfcheckPendingRow = rows[0].clone();
    assert_eq!(rows[0].task_id, "sc-task-1");
    assert_eq!(rows[0].worker_id, "node-b");
    assert_eq!(rows[0].status.as_deref(), Some("ok"));
    assert_eq!(rows[0].response.as_deref(), Some("证据正文"));

    // 二段完成删行：在途判定解除、枚举清零。
    store.delete_selfcheck_pending("sc-task-1").unwrap();
    assert!(
        !store.has_selfcheck_pending_for_issue(issue.id).unwrap(),
        "完成删行后在途判定应解除"
    );
    assert!(store.list_selfcheck_pending().unwrap().is_empty());

    cleanup(&dir);
}

/// 未路由行的兜底路由对不存在 task 返回 None（Route 0 miss 落点的
/// 诚实语义——Ok("received") 前最后一次机会落空）。
#[test]
fn selfcheck_pending_route_miss_returns_none() {
    let (store, dir) = temp_store("selfcheck-miss");
    assert_eq!(
        store.get_pending_selfcheck_route("no-such-task").unwrap(),
        None
    );
    assert_eq!(store.list_selfcheck_pending().unwrap().len(), 0);
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 人工触点 CRUD（v25；状态机见 touchpoint 模块测试）
// ---------------------------------------------------------------------------

fn new_touchpoint(issue_id: i64, project_id: Option<i64>) -> crate::models::NewTouchpoint {
    crate::models::NewTouchpoint {
        issue_id,
        project_id,
        kind: crate::models::TouchpointKind::Spec,
        deadline_ms: 1_800_000_000_000,
        payload: r#"{"version":"v1","body":"草案"}"#.into(),
    }
}

#[test]
fn touchpoint_create_and_roundtrip() {
    let (store, dir) = temp_store("tp-create");
    let issue = store.create_issue(new_issue("规格确认单")).unwrap();
    let tp = store
        .create_touchpoint(&new_touchpoint(issue.id, None))
        .unwrap();
    assert_eq!(tp.issue_id, issue.id);
    assert_eq!(tp.kind, crate::models::TouchpointKind::Spec);
    assert_eq!(tp.status, crate::models::TouchpointStatus::Pending);
    assert_eq!(tp.veto_rounds, 0);
    assert_eq!(tp.payload, r#"{"version":"v1","body":"草案"}"#);
    let back = store.get_touchpoint(tp.id).unwrap().unwrap();
    assert_eq!(back.id, tp.id);
    assert_eq!(back.deadline_ms, 1_800_000_000_000);
    assert!(back.audit.is_empty() || back.audit == "[]");
    cleanup(&dir);
}

#[test]
fn touchpoint_latest_and_history_queries() {
    let (store, dir) = temp_store("tp-history");
    let issue = store.create_issue(new_issue("原型单")).unwrap();
    let mut input = new_touchpoint(issue.id, None);
    input.kind = crate::models::TouchpointKind::Prototype;
    let tp1 = store.create_touchpoint(&input).unwrap();
    // 同单第二条触点（id 更大）= latest 命中新条。
    let tp2 = store.create_touchpoint(&input).unwrap();
    let latest = store
        .get_latest_touchpoint_by_issue(issue.id)
        .unwrap()
        .unwrap();
    assert_eq!(latest.id, tp2.id);
    assert_ne!(latest.id, tp1.id);
    let history = store.list_touchpoints_by_issue(issue.id).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].id, tp1.id);
    assert_eq!(history[1].id, tp2.id);
    // 无触点的单 = None / 空表。
    let other = store.create_issue(new_issue("无关单")).unwrap();
    assert!(
        store
            .get_latest_touchpoint_by_issue(other.id)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .list_touchpoints_by_issue(other.id)
            .unwrap()
            .is_empty()
    );
    cleanup(&dir);
}

#[test]
fn touchpoint_transition_state_machine_and_veto_counter() {
    let (store, dir) = temp_store("tp-transition");
    let issue = store.create_issue(new_issue("触点流转单")).unwrap();
    let tp = store
        .create_touchpoint(&new_touchpoint(issue.id, None))
        .unwrap();
    // pending → vetoed_local：veto_rounds +1，human_input 落列。
    let after_veto = store
        .transition_touchpoint(
            tp.id,
            crate::models::TouchpointStatus::VetoedLocal,
            r#"{"scope":"局部","reason":"按钮布局","rework_then_recheck":true}"#,
        )
        .unwrap();
    assert_eq!(
        after_veto.status,
        crate::models::TouchpointStatus::VetoedLocal
    );
    assert_eq!(after_veto.veto_rounds, 1);
    assert!(after_veto.human_input.contains("按钮布局"));
    // vetoed_local → confirmed：状态机拒绝（必须先回 pending）。
    let err = store
        .transition_touchpoint(tp.id, crate::models::TouchpointStatus::Confirmed, "")
        .unwrap_err();
    assert!(err.contains("非法转移"), "{err}");
    // 复验通过 → rehang 回 pending（换 deadline/payload）。
    let rehung = store
        .rehang_touchpoint(tp.id, 1_900_000_000_000, r#"{"version":"v2"}"#)
        .unwrap();
    assert_eq!(rehung.status, crate::models::TouchpointStatus::Pending);
    assert_eq!(rehung.deadline_ms, 1_900_000_000_000);
    assert_eq!(rehung.veto_rounds, 1, "重挂不清计数");
    // pending → confirmed 终态；终态不可重挂/再转移。
    let done = store
        .transition_touchpoint(tp.id, crate::models::TouchpointStatus::Confirmed, "")
        .unwrap();
    assert!(done.status.is_terminal());
    let err = store
        .rehang_touchpoint(tp.id, 2_000_000_000_000, "{}")
        .unwrap_err();
    assert!(err.contains("不可重挂"), "{err}");
    cleanup(&dir);
}

#[test]
fn touchpoint_pending_listing_and_audit_append() {
    let (store, dir) = temp_store("tp-sweep");
    let i1 = store.create_issue(new_issue("单1")).unwrap();
    let i2 = store.create_issue(new_issue("单2")).unwrap();
    let t1 = store
        .create_touchpoint(&new_touchpoint(i1.id, None))
        .unwrap();
    let mut input = new_touchpoint(i2.id, None);
    input.deadline_ms = 1_700_000_000_000; // 更早 deadline 排前。
    let t2 = store.create_touchpoint(&input).unwrap();
    let pending = store.list_pending_touchpoints().unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].id, t2.id, "deadline 升序");
    // 确认 t2 后 pending 只剩 t1。
    store
        .transition_touchpoint(t2.id, crate::models::TouchpointStatus::Confirmed, "")
        .unwrap();
    let pending = store.list_pending_touchpoints().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, t1.id);
    // 审计追加 append-only。
    store
        .append_touchpoint_audit(
            t1.id,
            crate::touchpoint::TouchpointAuditEvent::new(
                123,
                "human:admin",
                "remind",
                "T+10min 提醒",
            ),
        )
        .unwrap();
    let back = store.get_touchpoint(t1.id).unwrap().unwrap();
    let events: Vec<crate::touchpoint::TouchpointAuditEvent> =
        serde_json::from_str(&back.audit).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, "remind");
    cleanup(&dir);
}

#[test]
fn touchpoint_timeout_default_via_transition_and_cancel() {
    let (store, dir) = temp_store("tp-timeout");
    let i1 = store.create_issue(new_issue("超时单")).unwrap();
    let i2 = store.create_issue(new_issue("取消单")).unwrap();
    let t1 = store
        .create_touchpoint(&new_touchpoint(i1.id, None))
        .unwrap();
    let t2 = store
        .create_touchpoint(&new_touchpoint(i2.id, None))
        .unwrap();
    // sweep 超时收口：pending → timeout_defaulted（终态）。
    let defaulted = store
        .transition_touchpoint(t1.id, crate::models::TouchpointStatus::TimeoutDefaulted, "")
        .unwrap();
    assert_eq!(
        defaulted.status,
        crate::models::TouchpointStatus::TimeoutDefaulted
    );
    assert!(defaulted.status.is_terminal());
    // 人工取消整单：pending → cancelled。
    let cancelled = store
        .transition_touchpoint(t2.id, crate::models::TouchpointStatus::Cancelled, "")
        .unwrap();
    assert!(cancelled.status.is_terminal());
    cleanup(&dir);
}

#[test]
fn project_unattended_setter_roundtrip() {
    let (store, dir) = temp_store("proj-unattended");
    let p = store
        .create_project(
            "触点项目",
            "",
            None,
            "",
            "",
            None,
            Some(true),
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(p.unattended, Some(true));
    // 就地翻转 + 回 None（继承全局）。
    let flipped = store.set_project_unattended(p.id, Some(false)).unwrap();
    assert_eq!(flipped.unattended, Some(false));
    let inherited = store.set_project_unattended(p.id, None).unwrap();
    assert_eq!(inherited.unattended, None);
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 项目类型（v30 列）：创建一次性写入 + **创建后不可变**（patch 不含该字段）
// + 写路径 loud 校验 + 读路径宽容（NULL/未知落默认）。
// ---------------------------------------------------------------------------

#[test]
fn project_type_roundtrip_and_lenient_read() {
    let (store, dir) = temp_store("proj-type-roundtrip");
    let p = store
        .create_project(
            "类型项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(p.project_type, "project-dev");
    assert_eq!(store.get_project(p.id).unwrap().project_type, "project-dev");

    // 读路径宽容：直改库行为未知值（列 NOT NULL，NULL 不可达——`None` 臂
    // 是防御性保留）→ 回读落默认「项目开发」。
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE project SET project_type = 'time-travel' WHERE id = ?1",
            [p.id],
        )
        .unwrap();
    }
    assert_eq!(
        store.get_project(p.id).unwrap().project_type,
        "project-dev",
        "NULL/未知值宽容落默认"
    );
    cleanup(&dir);
}

#[test]
fn project_type_unknown_value_loud_rejected() {
    let (store, dir) = temp_store("proj-type-unknown");
    let err = store
        .create_project("坏类型项目", "", None, "", "", None, None, "bug-fix")
        .unwrap_err();
    assert!(err.contains("unknown project type"), "loud 校验：{err}");
    // 零副作用：库里没有该行。
    assert!(store.list_projects().unwrap().is_empty());
    cleanup(&dir);
}

#[test]
fn project_type_immutable_across_patch() {
    let (store, dir) = temp_store("proj-type-immutable");
    let p = store
        .create_project(
            "不可变项目",
            "v1",
            None,
            "🚀",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    // patch 打满全部可改字段——project_type 不在其中（编译期契约：struct
    // 无该字段），运行期断言值不变。
    let patched = store
        .update_project(
            p.id,
            &crate::ProjectPatch {
                name: Some("改名项目".into()),
                description: Some("v2".into()),
                status: Some("archived".into()),
                icon: Some("📦".into()),
                acceptance_criteria: Some("验收".into()),
            },
        )
        .unwrap();
    assert_eq!(patched.project_type, "project-dev", "patch 不触碰项目类型");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 初始状态分派（requirement-dev 批1 流程接入）：project_type 决定项目
// 初始环节——requirement-dev 创建即入 pending_confirm（方案确认环节，
// store 层单一分派点，不走转移表）；project-dev 维持 active。两形态各自
// 自洽（feature 关 = 类型值不在值域，新建 loud 拒绝零副作用）。
// ---------------------------------------------------------------------------

/// 初始状态分派表契约：值域内每个类型都有确定的初始状态（落库值 = 回读
/// 值），且**只有** requirement-dev 落 pending_confirm（其余一律 active——
/// 新增类型不显式分派时的回落语义）。
#[test]
fn initial_status_dispatch_by_project_type() {
    let (store, dir) = temp_store("proj-initial-status");
    let mut seen_requirement_dev = false;
    for (idx, t) in crate::PROJECT_TYPES.iter().enumerate() {
        let p = store
            .create_project(&format!("初始态项目{idx}"), "", None, "", "", None, None, t)
            .unwrap();
        let (expected, seen) = if *t == crate::PROJECT_TYPE_REQUIREMENT_DEV {
            (crate::models::ProjectStatus::PendingConfirm.as_str(), true)
        } else {
            (crate::models::ProjectStatus::Active.as_str(), false)
        };
        seen_requirement_dev |= seen;
        assert_eq!(p.status, expected, "类型 {t} 的初始状态（落库返回值）");
        assert_eq!(
            store.get_project(p.id).unwrap().status,
            expected,
            "类型 {t} 的初始状态（回读）"
        );
    }
    if crate::PROJECT_TYPES.contains(&crate::PROJECT_TYPE_REQUIREMENT_DEV) {
        assert!(
            seen_requirement_dev,
            "值域含 requirement-dev 时必须走到分派"
        );
    }
    cleanup(&dir);
}

/// feature 开形态：requirement-dev 建项目即入 pending_confirm；确认
///（→ active）合法；未确认直跳 in_progress 非法（状态机层：环节不可
/// 跳过）；放弃（→ archived）合法。
#[cfg(feature = "requirement-dev")]
#[test]
fn requirement_dev_starts_pending_confirm_and_transitions_are_guarded() {
    let (store, dir) = temp_store("proj-rqd-initial");
    let p = store
        .create_project(
            "需求开发项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    assert_eq!(p.project_type, crate::PROJECT_TYPE_REQUIREMENT_DEV);
    assert_eq!(
        p.status,
        crate::models::ProjectStatus::PendingConfirm.as_str(),
        "requirement-dev 创建即入方案确认环节"
    );
    // 环节不可跳过：未确认直跳 in_progress 非法。
    assert!(
        crate::project_state::validate_transition(
            crate::models::ProjectStatus::PendingConfirm,
            crate::models::ProjectStatus::InProgress
        )
        .is_err(),
        "未确认不得直跳进行中"
    );
    // 确认 → active。
    let confirmed = store
        .update_project(
            p.id,
            &crate::ProjectPatch {
                status: Some(crate::models::ProjectStatus::Active.as_str().into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        confirmed.status,
        crate::models::ProjectStatus::Active.as_str()
    );

    // 另一项目：放弃 → archived（合法）。
    let q = store
        .create_project(
            "放弃的需求",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    let dropped = store
        .update_project(
            q.id,
            &crate::ProjectPatch {
                status: Some(crate::models::ProjectStatus::Archived.as_str().into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        dropped.status,
        crate::models::ProjectStatus::Archived.as_str()
    );
    cleanup(&dir);
}

/// feature 关形态：requirement-dev 不在值域 → 新建 loud 拒绝零副作用
///（裁剪约定：关 = 类型值退出 PROJECT_TYPES）。
#[cfg(not(feature = "requirement-dev"))]
#[test]
fn requirement_dev_type_loud_rejected_when_compiled_out() {
    let (store, dir) = temp_store("proj-rqd-compiled-out");
    assert!(
        !crate::PROJECT_TYPES.contains(&crate::PROJECT_TYPE_REQUIREMENT_DEV),
        "feature 关形态值域不含 requirement-dev"
    );
    let err = store
        .create_project(
            "裁掉的需求",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap_err();
    assert!(err.contains("unknown project type"), "loud 拒绝：{err}");
    assert!(store.list_projects().unwrap().is_empty(), "零副作用");
    cleanup(&dir);
}

#[test]
fn project_phase_roundtrip_and_auxiliary_origin_classification() {
    use crate::challenge::{
        REQ_DRAFT_ORIGIN_TYPE, REQ_FIX_ORIGIN_TYPE, REQ_VERIFY_ORIGIN_TYPE,
        is_auxiliary_child_origin,
    };
    use crate::models::{ProjectPhase, TouchpointKind};

    // 所有阶段枚举与字符串互逆。
    for raw in ProjectPhase::ALL_PHASE_VALUES {
        let parsed = ProjectPhase::parse(raw).expect("已知阶段必须解析成功");
        assert_eq!(parsed.as_str(), *raw);
    }
    assert!(ProjectPhase::parse("unknown_phase").is_none());

    // TouchpointKind::PlanConfirm 互逆。
    assert_eq!(
        TouchpointKind::parse(TouchpointKind::PlanConfirm.as_str()),
        Some(TouchpointKind::PlanConfirm)
    );

    // 隐藏起草单属于辅助子单（不污染业务子单/拆解预算/FINISH）；
    // 集成验证单与打包/集成修复单属于可见实单，不进辅助集合。
    assert!(is_auxiliary_child_origin(REQ_DRAFT_ORIGIN_TYPE));
    assert!(!is_auxiliary_child_origin(REQ_VERIFY_ORIGIN_TYPE));
    assert!(!is_auxiliary_child_origin(REQ_FIX_ORIGIN_TYPE));

    // project-dev 初始 phase 恒空，set_project_phase 可推进并持久化。
    let (store, dir) = temp_store("proj-phase-setter");
    let p = store
        .create_project(
            "普通项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(p.phase, "");
    let p2 = store
        .set_project_phase(p.id, ProjectPhase::Packaging)
        .unwrap();
    assert_eq!(p2.phase, "packaging");
    let fetched = store.get_project(p.id).unwrap();
    assert_eq!(fetched.phase, "packaging");
    cleanup(&dir);
}

#[cfg(feature = "requirement-dev")]
#[test]
fn requirement_dev_initial_phase_is_identifying_and_advances() {
    use crate::models::ProjectPhase;
    let (store, dir) = temp_store("proj-rqd-phase");
    let p = store
        .create_project(
            "需求阶段项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    assert_eq!(p.phase, ProjectPhase::Identifying.as_str());
    for next in [
        ProjectPhase::Identifying,
        ProjectPhase::Drafting,
        ProjectPhase::PendingConfirm,
        ProjectPhase::AcceptanceDesigning,
        ProjectPhase::Planning,
        ProjectPhase::Implementing,
        ProjectPhase::Packaging,
        ProjectPhase::Integrating,
        ProjectPhase::Delivering,
        ProjectPhase::Completed,
    ] {
        let updated = store.set_project_phase(p.id, next).unwrap();
        assert_eq!(updated.phase, next.as_str());
    }
    cleanup(&dir);
}

#[cfg(feature = "requirement-dev")]
#[test]
fn archived_to_pending_confirm_restore_guard() {
    use crate::models::ProjectPhase;
    let (store, dir) = temp_store("archived-restore-guard");

    // ① requirement-dev 在方案确认环节（phase=pending_confirm）归档 →
    //    对称恢复回 pending_confirm 放行（恢复按 phase 回原位）。
    let p = store
        .create_project(
            "确认中归档",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    store
        .set_project_phase(p.id, ProjectPhase::PendingConfirm)
        .unwrap();
    store
        .update_project(
            p.id,
            &ProjectPatch {
                status: Some("archived".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let restored = store
        .update_project(
            p.id,
            &ProjectPatch {
                status: Some("pending_confirm".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(restored.status, "pending_confirm");

    // ② requirement-dev 在中段相位（phase=implementing）归档 → 拒绝
    //    （普通恢复用 active；放行会造出夹生态）。
    store
        .set_project_phase(p.id, ProjectPhase::Implementing)
        .unwrap();
    store
        .update_project(
            p.id,
            &ProjectPatch {
                status: Some("archived".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let err = store
        .update_project(
            p.id,
            &ProjectPatch {
                status: Some("pending_confirm".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        err.contains("仅限需求开发项目"),
        "报错应说明语义守卫：{err}"
    );

    // ③ project-dev 项目归档 → 恒拒绝（project_type 不符，报错带现场）。
    let q = store
        .create_project(
            "普通归档",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    store
        .set_project_phase(q.id, ProjectPhase::Drafting)
        .unwrap();
    store
        .update_project(
            q.id,
            &ProjectPatch {
                status: Some("archived".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let err = store
        .update_project(
            q.id,
            &ProjectPatch {
                status: Some("pending_confirm".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        err.contains("project_type=") && err.contains("phase="),
        "报错应带现场：{err}"
    );

    // ④ 非 archived 入口 → pending_confirm 仍非法（active 重开后再改不走
    //    对称恢复边——该边只服务 archived 起点一次）。
    store
        .update_project(
            p.id,
            &ProjectPatch {
                status: Some("active".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        store
            .update_project(
                p.id,
                &ProjectPatch {
                    status: Some("pending_confirm".into()),
                    ..Default::default()
                },
            )
            .is_err()
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 里程碑单标记（v26 列；触点体系 P3）：建单落库 + 回读保真。
// ---------------------------------------------------------------------------

#[test]
fn milestone_roundtrip_and_default() {
    let (store, dir) = temp_store("milestone-roundtrip");
    let marked = store
        .create_issue(NewIssue {
            milestone: true,
            quality: "experience".into(),
            ..new_issue("里程碑单")
        })
        .unwrap();
    let plain = store.create_issue(new_issue("普通单")).unwrap();
    assert!(
        store.get_issue(marked.id).unwrap().milestone,
        "milestone=true 落库后回读保真"
    );
    assert!(
        !store.get_issue(plain.id).unwrap().milestone,
        "缺省建单 milestone=false"
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// msg_dedup TTL 清扫（BUG-20261110-042）：open 时过期缓存行（>7 天）被删、
// 窗口内行保留——幂等缓存有界化。
// ---------------------------------------------------------------------------

#[test]
fn test_msg_dedup_ttl_sweep_on_open() {
    let (store, dir) = temp_store("msg-dedup-ttl");
    let db_path = dir.join("board.db");
    // 直塞两行缓存：一条过期（8 天前）、一条新鲜（现在）。
    let now = BoardStore::now();
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO msg_dedup (origin_node, client_msg_id, first_response, created_at)
             VALUES ('node-a', 'old-row', '{}', ?1)",
            [now - 8 * 24 * 3600],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO msg_dedup (origin_node, client_msg_id, first_response, created_at)
             VALUES ('node-a', 'fresh-row', '{}', ?1)",
            [now],
        )
        .unwrap();
    }
    drop(store);
    // 重开 → open 内 TTL 清扫应删过期行、留新鲜行。
    let store2 = BoardStore::open(&db_path, "NB").unwrap();
    let conn = store2.conn.lock().unwrap();
    let remaining: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT client_msg_id FROM msg_dedup ORDER BY client_msg_id")
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(
        remaining,
        vec!["fresh-row"],
        "过期行必须被清扫，窗口内行保留"
    );
}

/// BUG-20261113-160 回归锁：search_team_memory 查询侧折叠域必须与 SQL
/// lower()（仅 ASCII）对齐。旧实现查询词 Unicode 折叠（to_lowercase）——
/// 全角大写「ＡＢＣ」被折成「ａｂｃ」而存储侧 lower() 不折全角原样保留，
/// LIKE 永不命中（含全角字母的条目搜不到）。ASCII 折叠后：ASCII 大小写
/// 不敏感保留（RUST→rust 命中小写存储），非 ASCII 精确匹配（全角可命中）。
#[test]
fn search_team_memory_folding_domain_aligned_with_sql_lower() {
    let (store, dir) = temp_store("team-memory-fold");
    store
        .add_team_memory(new_memory("pattern", "rust", "RUST 环境变量"))
        .unwrap();
    store
        .add_team_memory(new_memory("pitfall", "db", "ＡＢＣ 全角大写条目"))
        .unwrap();

    // ASCII 大小写不敏感语义不变（查询大写命中小写存储）。
    assert_eq!(
        store.search_team_memory("RUST").unwrap().len(),
        1,
        "ASCII 大小写不敏感语义保留"
    );
    // 非 ASCII：全角大写查询词必须命中（旧实现折叠错位 0 命中）。
    assert_eq!(
        store.search_team_memory("ＡＢＣ").unwrap().len(),
        1,
        "全角大写查询必须命中（折叠域与 SQL lower() 对齐）"
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 执行团队双档（v29 列）：建单/建项目默认 + setter 收口 + 窗口闸 + 幂等
// + 继承解析 + 活动留痕 + 落库重开保真。
// ---------------------------------------------------------------------------

/// v29 默认形态：新单 execution=None（未表态继承）、新项目=Local（列
/// DEFAULT）；创建入口零改动（INSERT 缺列）——签名/结构体零迁移语义。
#[test]
fn execution_defaults_local_and_inherit() {
    let (store, dir) = temp_store("exec-default");
    let p = store
        .create_project(
            "默认档项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(p.execution, ExecutionTier::Local, "新项目默认本地档");
    let i = store.create_issue(new_issue("未表态单")).unwrap();
    assert_eq!(i.execution, None, "新单未表态（继承项目档）");
    // 项目档改动不影响未落显式值的既有单据行（继承是读时解析）。
    let i2 = store.get_issue(i.id).unwrap();
    assert_eq!(i2.execution, None);
    cleanup(&dir);
}

/// setter 双臂：issue 显式覆盖 / 清除回继承；project 改档即时生效；
/// 幂等重入不写库（updated_at 不动）；落库重开保真。
#[test]
fn execution_setters_roundtrip_and_idempotent() {
    let (store, dir) = temp_store("exec-setters");
    let p = store
        .create_project(
            "档位项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let i = store.create_issue(new_issue("待改档单")).unwrap();
    assert_eq!(
        i.status,
        IssueStatus::Backlog,
        "新建单默认 backlog（窗口闸内）"
    );

    // issue 显式覆盖：Todo 可改（窗口闸内）。
    let set = store
        .set_issue_execution(i.id, Some(ExecutionTier::Cluster), &admin())
        .unwrap();
    assert_eq!(set.execution, Some(ExecutionTier::Cluster));
    // 幂等：同值重入返回原行，updated_at 不动。
    let again = store
        .set_issue_execution(i.id, Some(ExecutionTier::Cluster), &admin())
        .unwrap();
    assert_eq!(again.updated_at, set.updated_at, "幂等重入不写库");
    // 清除回继承：None = 未表态。
    let cleared = store.set_issue_execution(i.id, None, &admin()).unwrap();
    assert_eq!(cleared.execution, None);

    // project 改档：Local → Cluster 即时生效。
    let pc = store
        .set_project_execution(p.id, ExecutionTier::Cluster)
        .unwrap();
    assert_eq!(pc.execution, ExecutionTier::Cluster);
    let pc_again = store
        .set_project_execution(p.id, ExecutionTier::Cluster)
        .unwrap();
    assert_eq!(pc_again.execution, ExecutionTier::Cluster);

    // 落库重开保真（列形态跨连接可读）。
    let db_path = dir.join("board.db");
    drop(store);
    let store2 = BoardStore::open(&db_path, "NB").unwrap();
    let i3 = store2.get_issue(i.id).unwrap();
    assert_eq!(i3.execution, None, "清除态落库保真");
    let p3 = store2.get_project(p.id).unwrap();
    assert_eq!(p3.execution, ExecutionTier::Cluster, "项目档落库保真");
    cleanup(&dir);
}

/// 改档窗口闸（拍板 #2）：backlog/todo 可改；in_progress/in_review/blocked
/// 在途必拦；done/cancelled 终态不可改（reopen 回 backlog 解锁）。
#[test]
fn execution_window_gate_blocks_inflight_and_terminal() {
    let (store, dir) = temp_store("exec-gate");
    // backlog 与 todo 两态放行。
    let backlog = store.create_issue(new_issue("backlog 单")).unwrap();
    assert_eq!(backlog.status, IssueStatus::Backlog);
    store
        .set_issue_execution(backlog.id, Some(ExecutionTier::Local), &admin())
        .unwrap();
    let todo = store
        .create_issue(NewIssue {
            title: "todo 单".into(),
            ..new_issue("todo 单")
        })
        .unwrap();
    store
        .transition_issue(todo.id, IssueStatus::Todo, &admin())
        .unwrap();
    store
        .set_issue_execution(todo.id, Some(ExecutionTier::Cluster), &admin())
        .unwrap();

    // 在途：in_progress 拒绝。
    let inflight = store.create_issue(new_issue("在途单")).unwrap();
    store
        .transition_issue(inflight.id, IssueStatus::InProgress, &admin())
        .unwrap();
    let e = store
        .set_issue_execution(inflight.id, Some(ExecutionTier::Cluster), &admin())
        .unwrap_err();
    assert!(e.contains("backlog/todo"), "拒绝文案应指明合法窗口: {e}");
    // 终态：done 拒绝。
    let done = store.create_issue(new_issue("完成单")).unwrap();
    store
        .transition_issue(done.id, IssueStatus::Done, &admin())
        .unwrap();
    assert!(store.set_issue_execution(done.id, None, &admin()).is_err());
    // cancelled 拒绝；reopen 回 backlog 解锁。
    let cxl = store.create_issue(new_issue("取消单")).unwrap();
    store
        .transition_issue(cxl.id, IssueStatus::Cancelled, &admin())
        .unwrap();
    assert!(
        store
            .set_issue_execution(cxl.id, Some(ExecutionTier::Cluster), &admin())
            .is_err()
    );
    let reopened = store.reopen_issue(cxl.id, &admin()).unwrap();
    assert_eq!(reopened.status, IssueStatus::Backlog);
    store
        .set_issue_execution(cxl.id, Some(ExecutionTier::Cluster), &admin())
        .unwrap();
    // blocked 同拒（从严）。
    let blocked = store.create_issue(new_issue("阻塞单")).unwrap();
    store
        .transition_issue(blocked.id, IssueStatus::Blocked, &admin())
        .unwrap();
    assert!(
        store
            .set_issue_execution(blocked.id, Some(ExecutionTier::Cluster), &admin())
            .is_err()
    );
    // 不存在的单。
    assert!(store.set_issue_execution(99999, None, &admin()).is_err());
    cleanup(&dir);
}

/// 活动留痕：execution_changed 带「旧 → 新」值（审计可见性；inherit =
/// 未表态）；普通状态转移不产生该 activity。
#[test]
fn execution_change_leaves_activity_trail() {
    let (store, dir) = temp_store("exec-activity");
    let i = store.create_issue(new_issue("留痕单")).unwrap();
    store
        .set_issue_execution(i.id, Some(ExecutionTier::Cluster), &admin())
        .unwrap();
    store.set_issue_execution(i.id, None, &admin()).unwrap();
    let acts = store.list_activity(i.id).unwrap();
    let exec_acts: Vec<_> = acts
        .iter()
        .filter(|a| a.action == "execution_changed")
        .collect();
    assert_eq!(exec_acts.len(), 2, "两次改档两条留痕");
    assert_eq!(exec_acts[0].details.as_deref(), Some("inherit → cluster"));
    assert_eq!(exec_acts[1].details.as_deref(), Some("cluster → inherit"));
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 项目删除（归档硬删）：守卫 / 级联完整性 / 同名同目录复用 / 盘上文件不动
// ---------------------------------------------------------------------------

#[test]
fn delete_project_rejects_active_and_missing() {
    let (store, dir) = temp_store("del-guard");
    let p = store
        .create_project(
            "活项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    // 活项目 loud 拒绝，报错带当前状态。
    let err = store.delete_project(p.id).unwrap_err();
    assert!(
        err.contains("仅已归档") && err.contains("active"),
        "报错应说明守卫与现场状态：{err}"
    );
    // 不存在的项目。
    let err = store.delete_project(99_999).unwrap_err();
    assert!(err.contains("not found"), "{err}");
    // 归档后放行。
    store
        .update_project(
            p.id,
            &ProjectPatch {
                status: Some("archived".into()),
                ..Default::default()
            },
        )
        .unwrap();
    store.delete_project(p.id).unwrap();
    assert!(
        store.get_project(p.id).is_err(),
        "删除后 get_project 应 404"
    );
    cleanup(&dir);
}

#[test]
fn delete_project_cascades_all_dependents() {
    let (store, dir) = temp_store("del-cascade");
    let proj = store
        .create_project(
            "待删项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    // 同库另一个项目（对照组——其数据必须完好）。
    let other = store
        .create_project(
            "对照项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    let mut a = new_issue("甲单");
    a.project_id = Some(proj.id);
    let a = store.create_issue(a).unwrap();
    let mut b = new_issue("乙单");
    b.project_id = Some(proj.id);
    let b = store.create_issue(b).unwrap();
    let mut survivor = new_issue("对照单");
    survivor.project_id = Some(other.id);
    let survivor = store.create_issue(survivor).unwrap();

    // 从属数据挂满：评论 / 附件 / 订阅 / 项目内依赖边 / 跨项目依赖边
    // （对照单 → 甲单，删待删项目时这条边必须双向清）/ 触点 / autopilot。
    // 先给甲单挂一个 agent 订阅者——admin 作者自评豁免通知，通知发给
    // 非作者订阅者，这样 notification 表删除路径有真实载荷可断言。
    let watcher = Actor::agent("watcher-1");
    store.subscribe(a.id, &watcher, "关注").unwrap();
    store
        .add_comment(NewComment {
            issue_id: a.id,
            author: admin(),
            content: "评论一条".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    store
        .add_attachment(a.id, "log.txt", "logs/log.txt", 12)
        .unwrap();
    store.set_issue_dependencies(b.id, &[a.id]).unwrap();
    store.set_issue_dependencies(survivor.id, &[a.id]).unwrap();
    store
        .create_touchpoint(&crate::models::NewTouchpoint {
            issue_id: a.id,
            project_id: Some(proj.id),
            kind: crate::models::TouchpointKind::Spec,
            deadline_ms: store_now_ms_for_test() + 60_000,
            payload: "{}".into(),
        })
        .unwrap();
    store
        .create_autopilot(&crate::models::NewAutopilot {
            name: "日检".into(),
            cron: "0 9 * * *".into(),
            title: "每日检查 {date}".into(),
            description: String::new(),
            priority: 1,
            project_id: Some(proj.id),
            target: String::new(),
            enabled: true,
            auto_plan: false,
            acceptance_criteria: None,
            session_key: None,
            mode: String::new(),
        })
        .unwrap();

    // 归档 → 删除。
    store
        .update_project(
            proj.id,
            &ProjectPatch {
                status: Some("archived".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let st = store.delete_project(proj.id).unwrap();
    assert_eq!(st.project_name, "待删项目");
    assert_eq!(st.issues, 2);
    assert_eq!(st.comments, 1);
    assert_eq!(st.attachments, 1);
    // 订阅行：a 单 = creator 自动(1) + watcher 显式(1)（评论自动订阅 admin
    // 与 creator 去重）= 2；b 单 = creator 自动(1)。合计 3。
    assert_eq!(st.subscribers, 3);
    // 依赖边 = 项目内 1 条（乙→甲）+ 跨项目 1 条（对照→甲）= 2。
    assert_eq!(st.dependencies, 2);
    assert_eq!(st.touchpoints, 1);
    assert_eq!(st.autopilots, 1);
    // 评论多写序列还落活动 + 通知（作者订阅通知），各 ≥1。
    assert!(st.activities >= 1);
    assert!(st.notifications >= 1);
    assert!(st.total_rows() >= 8);

    // 逐表零残留。
    assert!(store.list_comments(a.id).unwrap().is_empty());
    assert!(store.list_attachments(a.id).unwrap().is_empty());
    assert!(store.dependencies_of(b.id).unwrap().is_empty());
    assert!(store.dependents_of(a.id).unwrap().is_empty());
    assert!(store.all_dependency_edges().unwrap().is_empty());
    let touchpoints = store.list_pending_touchpoints().unwrap();
    assert!(touchpoints.is_empty(), "触点应清空：{touchpoints:?}");
    let autopilots = store.list_autopilots().unwrap();
    assert!(
        autopilots.iter().all(|ap| ap.project_id != Some(proj.id)),
        "autopilot 应清空：{autopilots:?}"
    );
    let projects = store.list_projects().unwrap();
    assert_eq!(projects.len(), 1, "只剩对照项目");
    assert_eq!(projects[0].id, other.id);

    // 对照组完好：对照单还在，但其依赖边（指向已删甲单）已清。
    assert!(store.get_issue(survivor.id).is_ok());
    assert!(store.dependencies_of(survivor.id).unwrap().is_empty());
    cleanup(&dir);
}

#[test]
fn delete_project_releases_name_and_directory() {
    let (store, dir) = temp_store("del-release");
    // 绑定目录 = temp 内独立子目录（与 board.db 分离），放一个用户文件。
    let proj_dir = dir.join("binding");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let user_file = proj_dir.join("用户文件.txt");
    std::fs::write(&user_file, "内容").unwrap();

    let proj = store
        .create_project(
            "同名项目",
            "",
            None,
            "",
            "",
            Some(&proj_dir.to_string_lossy()),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    // 删除前：同名再建撞 UNIQUE；目录重叠预检拒绝（双向 contains）。
    assert!(
        store
            .create_project(
                "同名项目",
                "",
                None,
                "",
                "",
                None,
                None,
                crate::PROJECT_TYPE_PROJECT_DEV,
            )
            .is_err()
    );
    let existing: Vec<std::path::PathBuf> = store
        .list_projects()
        .unwrap()
        .iter()
        .filter_map(|p| p.directory.clone())
        .map(std::path::PathBuf::from)
        .collect();
    let err = crate::archive::resolve_project_directory(
        Some(&proj_dir.to_string_lossy()),
        &dir.join("ws"),
        "同名项目",
        &existing,
    )
    .unwrap_err();
    assert!(err.contains("重叠"), "{err}");

    // 归档 → 删除。
    store
        .update_project(
            proj.id,
            &ProjectPatch {
                status: Some("archived".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let st = store.delete_project(proj.id).unwrap();
    assert_eq!(
        st.directory.as_deref(),
        Some(proj_dir.to_string_lossy().as_ref())
    );

    // 盘上文件零触碰。
    assert!(user_file.exists(), "删除项目不得碰盘上文件");

    // 同名 + 同目录复用放行（目录占用已释放：重叠预检不再看到旧绑定）。
    let rebuilt = store
        .create_project(
            "同名项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(rebuilt.name, "同名项目");
    let existing: Vec<std::path::PathBuf> = store
        .list_projects()
        .unwrap()
        .iter()
        .filter_map(|p| p.directory.clone())
        .map(std::path::PathBuf::from)
        .collect();
    let canonical = crate::archive::resolve_project_directory(
        Some(&proj_dir.to_string_lossy()),
        &dir.join("ws"),
        "同名项目",
        &existing,
    )
    .unwrap();
    assert_eq!(
        std::path::Path::new(&canonical),
        nemesis_path::canonicalize_for_compare(&proj_dir),
        "同目录应可复用"
    );
    assert!(user_file.exists(), "复用后用户文件仍原样");
    cleanup(&dir);
}

/// 测试辅助：store 的 now_ms（epoch ms），触点 deadline 用。
fn store_now_ms_for_test() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

// ---------------------------------------------------------------------------
// BUG-20261227-054：R-9 touch 互斥 claim 内核硬闸 + 延后池查询闸
// ---------------------------------------------------------------------------

/// 同父 + 指定 [TOUCH] 路径的子单（R-9 冲突对面成员；缺省共享路径）。
fn r9_touch_child(
    store: &BoardStore,
    parent_id: i64,
    tag: &str,
    touch: &str,
) -> crate::models::Issue {
    store
        .create_issue(crate::models::NewIssue {
            title: format!("R9硬闸子单{tag}"),
            parent_issue_id: Some(parent_id),
            acceptance_criteria: Some(format!("[TOUCH] {touch}")),
            ..new_issue("x")
        })
        .expect("create child")
}

fn r9_touch_parent(store: &BoardStore) -> crate::models::Issue {
    store
        .create_issue(new_issue("R9硬闸父单"))
        .expect("create parent")
}

#[test]
fn r9_claim硬闸_同父在途兄弟写路径相交拒绝() {
    let (store, dir) = temp_store("r9-claim-refuse");
    let parent = r9_touch_parent(&store);
    let c1 = r9_touch_child(&store, parent.id, "A", "shared/conflict.txt");
    let c2 = r9_touch_child(&store, parent.id, "B", "shared/conflict.txt");

    // c1 先 claim（真实入口 = try_claim_dispatch，行 state=dispatched）。
    let claimed_gen = store
        .try_claim_dispatch("r9-task-1", c1.id, "node-a", &admin())
        .expect("claim c1");
    assert!(claimed_gen.is_some(), "无冲突首派必须占用成功");

    // c2 claim → 硬闸拒绝：带前缀 Err + 不落派发行。
    let err = store
        .try_claim_dispatch("r9-task-2", c2.id, "node-b", &admin())
        .expect_err("同父在途兄弟写路径相交必须拒绝");
    assert!(
        err.starts_with(TOUCH_MUTEX_REFUSAL_PREFIX),
        "拒绝必须带 TOUCH_MUTEX_REFUSAL_PREFIX 前缀：{err}"
    );
    assert!(
        err.contains(&format!("#{}", c1.id)),
        "拒绝理由必须携带冲突兄弟单 id：{err}"
    );
    assert!(
        store.list_dispatches(c2.id).expect("list").is_empty(),
        "拒绝路径不得落派发行（幽灵行会永久占 inflight）"
    );
    assert!(
        store.has_touch_mutex_conflict(c2.id).expect("predicate"),
        "谓词镜像为真"
    );
    cleanup(&dir);
}

#[test]
fn r9_claim硬闸_放行形态四变体() {
    let (store, dir) = temp_store("r9-claim-allow");
    let parent = r9_touch_parent(&store);

    // 变体 1：路径不相交。
    let d1 = r9_touch_child(&store, parent.id, "D1", "a/one.txt");
    let d2 = r9_touch_child(&store, parent.id, "D2", "b/two.txt");
    let g1 = store
        .try_claim_dispatch("r9-d1", d1.id, "node-a", &admin())
        .expect("claim d1");
    assert!(g1.is_some());
    let g2 = store
        .try_claim_dispatch("r9-d2", d2.id, "node-b", &admin())
        .expect("claim d2 路径不相交必须放行");
    assert!(g2.is_some(), "路径不相交放行");

    // 变体 2：无父单（顶层单不受 R-9 约束）。
    let top = store
        .create_issue(crate::models::NewIssue {
            title: "R9顶层单".into(),
            acceptance_criteria: Some("[TOUCH] shared/conflict.txt".into()),
            ..new_issue("x")
        })
        .expect("create top");
    assert!(
        store
            .try_claim_dispatch("r9-top", top.id, "node-c", &admin())
            .expect("claim top")
            .is_some(),
        "无父单放行"
    );

    // 变体 3：兄弟存在但不在途（c1 已终结）。
    let e1 = r9_touch_child(&store, parent.id, "E1", "shared/conflict.txt");
    let e2 = r9_touch_child(&store, parent.id, "E2", "shared/conflict.txt");
    store
        .try_claim_dispatch("r9-e1", e1.id, "node-a", &admin())
        .expect("claim e1");
    store
        .finish_dispatch("r9-e1", crate::models::dispatch_state::FAILED)
        .expect("finish e1 failed");
    assert!(
        store
            .try_claim_dispatch("r9-e2", e2.id, "node-b", &admin())
            .expect("claim e2")
            .is_some(),
        "兄弟不在途放行"
    );

    // 变体 4：空 [TOUCH] 不拦。
    let f1 = store
        .create_issue(crate::models::NewIssue {
            title: "R9无声明".into(),
            parent_issue_id: Some(parent.id),
            ..new_issue("x")
        })
        .expect("create f1");
    assert!(
        store
            .try_claim_dispatch("r9-f1", f1.id, "node-a", &admin())
            .expect("claim f1")
            .is_some(),
        "空 [TOUCH] 放行"
    );
    cleanup(&dir);
}

/// BUG-20270102-010：拼写变体经 parse_touch_paths 归一后判交。
/// Windows：大小写 + 反斜杠变体必须拒绝（NTFS 大小写不敏感，变体同文件
/// ——精确等值假阴性 = R-9 旁路）。
#[cfg(windows)]
#[test]
fn r9_claim硬闸_拼写变体windows判交拒绝() {
    let (store, dir) = temp_store("r9-claim-variant-win");
    let parent = r9_touch_parent(&store);
    let c1 = r9_touch_child(&store, parent.id, "V1", "Shared/Conflict.TXT");
    let c2 = r9_touch_child(&store, parent.id, "V2", "shared\\conflict.txt");
    store
        .try_claim_dispatch("r9-v1", c1.id, "node-a", &admin())
        .expect("claim c1");
    let err = store
        .try_claim_dispatch("r9-v2", c2.id, "node-b", &admin())
        .expect_err("Windows 拼写变体归一后必须判交拒绝");
    assert!(
        err.starts_with(TOUCH_MUTEX_REFUSAL_PREFIX),
        "拒绝必须带前缀：{err}"
    );
    cleanup(&dir);
}

/// BUG-20270102-010：Linux 上大小写变体是真实不同文件——必须放行
/// （折叠会制造假冲突延后风暴；平台分叉语义钉死）。
#[cfg(not(windows))]
#[test]
fn r9_claim硬闸_大小写变体linux真实不同文件放行() {
    let (store, dir) = temp_store("r9-claim-variant-linux");
    let parent = r9_touch_parent(&store);
    let c1 = r9_touch_child(&store, parent.id, "V1", "Shared/Conflict.TXT");
    let c2 = r9_touch_child(&store, parent.id, "V2", "shared/conflict.txt");
    store
        .try_claim_dispatch("r9-v1", c1.id, "node-a", &admin())
        .expect("claim c1");
    assert!(
        store
            .try_claim_dispatch("r9-v2", c2.id, "node-b", &admin())
            .expect("claim c2")
            .is_some(),
        "Linux 大小写变体是不同文件必须放行"
    );
    cleanup(&dir);
}

/// BUG-20270102-010：分隔符/`./`前缀变体归一判交（两平台恒拦）。
#[test]
fn r9_claim硬闸_分隔符与前缀变体归一拒绝() {
    let (store, dir) = temp_store("r9-claim-variant-sep");
    let parent = r9_touch_parent(&store);
    let c1 = r9_touch_child(&store, parent.id, "S1", "shared/conflict.txt");
    let c2 = r9_touch_child(&store, parent.id, "S2", "./shared\\conflict.txt/");
    store
        .try_claim_dispatch("r9-s1", c1.id, "node-a", &admin())
        .expect("claim c1");
    let err = store
        .try_claim_dispatch("r9-s2", c2.id, "node-b", &admin())
        .expect_err("分隔符与 ./ 前缀变体归一后必须判交拒绝");
    assert!(
        err.starts_with(TOUCH_MUTEX_REFUSAL_PREFIX),
        "拒绝必须带前缀：{err}"
    );
    cleanup(&dir);
}

/// in_review 子单 + 指定内容（缺省合法 TOUCH_DEFER 标记形态）的系统评论。
fn r9_in_review_with_comment(store: &BoardStore, content: &str) -> crate::models::Issue {
    let parent = r9_touch_parent(store);
    let child = r9_touch_child(store, parent.id, "IR", "shared/x.txt");
    store
        .transition_issue(child.id, crate::models::IssueStatus::InProgress, &admin())
        .expect("to in_progress");
    store
        .transition_issue(child.id, crate::models::IssueStatus::InReview, &admin())
        .expect("to in_review");
    store
        .add_comment(crate::models::NewComment {
            issue_id: child.id,
            author: admin(),
            content: content.to_string(),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .expect("add marker");
    child
}

#[test]
fn r9延后池_正例与四排除闸() {
    let (store, dir) = temp_store("r9-deferred");

    // 正例：in_review + 新鲜 TOUCH_DEFER 标记 + 无在途派发。
    let good = r9_in_review_with_comment(
        &store,
        "ℹ R-9 触路径延后：同父兄弟单在途且写路径相交，本单派发延后；冲突落定后由 sweep 自动重派 → node-race",
    );
    let rows = store
        .list_touch_deferred_candidates(TOUCH_DEFER_MARK, "送达失败自动重试暂停")
        .expect("query");
    assert_eq!(rows.len(), 1, "正例入池：{rows:?}");
    assert_eq!(rows[0].0, good.id);
    assert!(
        rows[0].1.ends_with("→ node-race"),
        "标记原文回传：{}",
        rows[0].1
    );

    // 排除 1：状态非 in_review（Backlog）。
    let backlog = {
        let parent = r9_touch_parent(&store);
        r9_touch_child(&store, parent.id, "BL", "shared/x.txt")
    };
    store
        .add_comment(crate::models::NewComment {
            issue_id: backlog.id,
            author: admin(),
            content: "ℹ R-9 触路径延后：… → node-race".into(),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .expect("add marker backlog");
    let rows = store
        .list_touch_deferred_candidates(TOUCH_DEFER_MARK, "送达失败自动重试暂停")
        .expect("query");
    assert!(
        rows.iter().all(|(id, _)| *id != backlog.id),
        "Backlog 不入延后池：{rows:?}"
    );
    assert!(
        rows.iter().any(|(id, _)| *id == good.id),
        "正例仍在池：{rows:?}"
    );

    // 排除 2：有在途派发（已被接管）。
    let claimed = r9_in_review_with_comment(&store, "ℹ R-9 触路径延后：… → node-race");
    store
        .try_claim_dispatch("r9-deferred-claim", claimed.id, "node-race", &admin())
        .expect("claim")
        .expect("占用成功");
    let rows = store
        .list_touch_deferred_candidates(TOUCH_DEFER_MARK, "送达失败自动重试暂停")
        .expect("query");
    assert!(
        rows.iter().all(|(id, _)| *id != claimed.id),
        "在途派发接管后不入池：{rows:?}"
    );
    assert!(
        rows.iter().any(|(id, _)| *id == good.id),
        "正例仍在池：{rows:?}"
    );

    // 排除 3：标记陈旧（标记之后有派发完结 → completed_at 更新）。
    let stale = r9_in_review_with_comment(&store, "ℹ R-9 触路径延后：… → node-race");
    // created_at/completed_at 均为秒口径（BoardStore::now）——睡眠必须
    // 跨秒界才能保证 completed_at > 标记 created_at（3ms 级不可靠）。
    std::thread::sleep(std::time::Duration::from_millis(1100));
    store
        .try_claim_dispatch("r9-stale-claim", stale.id, "node-race", &admin())
        .expect("claim")
        .expect("占用");
    store
        .finish_dispatch("r9-stale-claim", crate::models::dispatch_state::FAILED)
        .expect("finish");
    let rows = store
        .list_touch_deferred_candidates(TOUCH_DEFER_MARK, "送达失败自动重试暂停")
        .expect("query");
    assert!(
        rows.iter().all(|(id, _)| *id != stale.id),
        "标记陈旧（完结派发更新于标记）不入池：{rows:?}"
    );
    assert!(
        rows.iter().any(|(id, _)| *id == good.id),
        "正例仍在池：{rows:?}"
    );

    // 排除 4：标记之后落了 ⏸ 暂停评论（拓扑死锁停车 = 人工域）。
    let paused = r9_in_review_with_comment(&store, "ℹ R-9 触路径延后：… → node-race");
    store
        .add_comment(crate::models::NewComment {
            issue_id: paused.id,
            author: admin(),
            content: "⏸ 送达失败自动重试暂停：拓扑死锁，转人工。".into(),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .expect("add pause");
    let rows = store
        .list_touch_deferred_candidates(TOUCH_DEFER_MARK, "送达失败自动重试暂停")
        .expect("query");
    assert!(
        rows.iter().all(|(id, _)| *id != paused.id),
        "⏸ 暂停评论新于标记不入池：{rows:?}"
    );
    assert!(
        rows.iter().any(|(id, _)| *id == good.id),
        "正例仍在池：{rows:?}"
    );
    cleanup(&dir);
}
